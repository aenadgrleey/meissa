//! Failure classification for the Machine experiment. The adapters decide
//! what happened to a request. The orchestrator owns queue and retry policy.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderError {
    AuthenticationRequired,
    /// Unix timestamp in seconds, when explicitly supplied.
    UsageLimitReached {
        resets_at: Option<i64>,
    },
    /// Delay in seconds. A missing delay does not authorize immediate retry.
    RateLimited {
        retry_after: Option<u64>,
    },
    Unavailable,
    ContextOverflow,
    DeliveryUnknown,
    Other(String),
}

use ProviderError::*;

fn fallback() -> ProviderError {
    Other("Unclassified provider failure".into())
}

fn status_error(status: Option<u16>, retry_after: Option<u64>) -> ProviderError {
    match status {
        Some(401) => AuthenticationRequired,
        Some(429) => RateLimited { retry_after },
        Some(408 | 504) => DeliveryUnknown,
        Some(500..=599) => Unavailable,
        _ => fallback(),
    }
}

fn code_error(code: &str, reset: Option<i64>, delay: Option<u64>) -> Option<ProviderError> {
    Some(match code {
        "invalid_api_key" | "authentication_error" | "token_expired" | "invalid_token" => {
            AuthenticationRequired
        }
        "subscription_sharing_usage_limit_exceeded"
        | "usage_limit_reached"
        | "insufficient_quota" => UsageLimitReached { resets_at: reset },
        "rate_limit_exceeded" | "rate_limit_error" => RateLimited { retry_after: delay },
        "context_length_exceeded" | "context_window_exceeded" | "prompt_too_long" => {
            ContextOverflow
        }
        "server_error" | "overloaded_error" | "service_unavailable" => Unavailable,
        _ => return None,
    })
}

/// Classify a failed HTTP response, decoded SSE data object or WS error event.
/// Transport status and parsed Retry-After seconds take precedence over body hints.
/// A recognized provider error code is more specific than an HTTP status.
pub fn classify_openai(
    status: Option<u16>,
    retry_after: Option<u64>,
    payload: &Value,
) -> ProviderError {
    let status = status.or_else(|| u16::try_from(payload["status"].as_u64()?).ok());
    let error = [&payload["error"], &payload["response"]["error"]]
        .into_iter()
        .find(|v| v.is_object())
        .unwrap_or(payload);
    let delay = retry_after.or_else(|| error["retry_after"].as_u64());
    let reset = error["resets_at"].as_i64().filter(|v| *v >= 0);
    for key in ["code", "type"] {
        if let Some(class) = error[key]
            .as_str()
            .and_then(|s| code_error(s, reset, delay))
        {
            return class;
        }
    }
    if payload["type"] == "response.incomplete" {
        return Other("Incomplete provider response".into());
    }
    status_error(status, delay)
}

/// Called only for errors. Never classify normal model output as a CLI error.
pub fn classify_claude(payload: &Value) -> ProviderError {
    let result = payload["type"] == "result" && payload["is_error"] == true;
    let api_error = payload["isApiErrorMessage"] == true;
    if !result && !api_error && payload["type"] != "error" {
        return fallback();
    }
    let error = &payload["error"];
    let code = error["code"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .or_else(|| error.as_str());
    if let Some(class) = code.and_then(|s| {
        code_error(
            s,
            error["resets_at"].as_i64().filter(|v| *v >= 0),
            error["retry_after"].as_u64(),
        )
    }) {
        return class;
    }
    let text = if result {
        payload["result"].as_str()
    } else {
        payload["message"]["content"][0]["text"].as_str()
    };
    let text = text.unwrap_or_default().to_ascii_lowercase();
    if text.contains("failed to authenticate") || text.contains("not logged in") {
        AuthenticationRequired
    } else if text.contains("hit your weekly limit") || text.contains("out of usage credits") {
        UsageLimitReached { resets_at: None }
    } else if text.contains("prompt is too long") || text.contains("context window exceeded") {
        ContextOverflow
    } else {
        fallback()
    }
}

/// Bridge for existing Event::Failed(String) diagnostics. Never retain the
/// original string, which may contain URLs, provider payloads or credentials.
pub fn classify_message(message: &str) -> ProviderError {
    let s = message.trim();
    if s.contains("delivery unknown")
        || s.starts_with("error sending request")
        || s.starts_with("error decoding response body")
        || s.starts_with("request or response body error")
        || s.starts_with("Claude input has no confirmed reply")
        || matches!(
            s,
            "Claude timed out"
                | "Claude Code exited unsuccessfully"
                | "Claude stream ended before result"
                | "Missing Claude input acknowledgment"
                | "Missing Claude reply ID"
                | "Invalid Claude stream JSON"
                | "OpenAI stream closed before completion"
                | "Segment exited"
                | "Missing answer"
                | "Missing response ID"
                | "Missing output items"
                | "No text answer"
                | "Unexpected Claude history, reconcile before sending"
        )
    {
        return DeliveryUnknown;
    }
    match s {
        "Claude authentication failed. Check the selected CLI profile."
        | "Saved ChatGPT authorization unavailable"
        | "ChatGPT plan access not granted" => return AuthenticationRequired,
        "Claude usage limit reached. Check the selected CLI profile." => {
            return UsageLimitReached { resets_at: None };
        }
        "Could not launch Claude Code"
        | "WebSocket connection failed"
        | "WebSocket TLS failed"
        | "WebSocket connect timeout"
        | "Transport stopped" => return Unavailable,
        _ => {}
    }
    // Probe output, e.g. status=None type=invalid_request_error code=... param=-.
    // Do not search arbitrary free text for a code.
    let mut words = s.split_whitespace();
    if let (Some(status), Some(kind), Some(code)) = (words.next(), words.next(), words.next())
        && let Some(status) = status.strip_prefix("status=")
        && kind.starts_with("type=")
        && let Some(code) = code.strip_prefix("code=")
    {
        let status = status
            .strip_prefix("Some(")
            .and_then(|v| v.strip_suffix(')'))
            .and_then(|v| v.parse().ok());
        return code_error(code, None, None).unwrap_or_else(|| status_error(status, None));
    }
    let reason = s.strip_prefix("Responses error: ").unwrap_or(s);
    let (code, suffix) = reason.split_once(" (HTTP ").unwrap_or((reason, ""));
    if let Some(class) = code_error(code, None, None) {
        return class;
    }
    let status = [
        "HTTP status client error (",
        "HTTP status server error (",
        "WebSocket handshake HTTP ",
        "Refresh failed: ",
        "HTTP ",
    ]
    .iter()
    .find_map(|p| s.strip_prefix(p))
    .unwrap_or(suffix);
    let status = status
        .split([' ', ')'])
        .next()
        .and_then(|n| n.parse::<u16>().ok());
    status_error(status, None)
}
