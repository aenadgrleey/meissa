use dialog_segment::ProviderError::{self, *};
use serde_json::Value;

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
        | "subscription_sharing_workplace_individual_usage_limit_exceeded"
        | "usage_limit_reached"
        | "insufficient_quota" => UsageLimitReached { resets_at: reset },
        "rate_limit_exceeded" | "rate_limit_error" => RateLimited { retry_after: delay },
        "context_length_exceeded" | "context_window_exceeded" | "prompt_too_long" => {
            ContextOverflow
        }
        "previous_response_not_found" => {
            Other("Responses error: previous_response_not_found".into())
        }
        "server_error" | "overloaded_error" | "service_unavailable" => Unavailable,
        _ => return None,
    })
}

/// Classify a rejected WebSocket handshake or a Responses error event.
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
