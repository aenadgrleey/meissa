use dialog_segment::ProviderError::{self, *};
use serde_json::Value;

/// Called only for errors. Never classify normal model output as a CLI error.
pub(crate) fn classify_claude(payload: &Value) -> ProviderError {
    let result = payload["type"] == "result" && payload["is_error"] == true;
    let api_error = payload["isApiErrorMessage"] == true;
    if !result && !api_error && payload["type"] != "error" {
        return Other("Claude reported a failed turn".into());
    }
    let error = &payload["error"];
    let code = error["code"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .or_else(|| error.as_str());
    match code {
        Some("authentication_error" | "invalid_api_key" | "invalid_token" | "token_expired") => {
            return AuthenticationRequired;
        }
        Some("usage_limit_reached" | "insufficient_quota") => {
            return UsageLimitReached {
                resets_at: error["resets_at"].as_i64().filter(|v| *v >= 0),
            };
        }
        Some("rate_limit_error" | "rate_limit_exceeded") => {
            return RateLimited {
                retry_after: error["retry_after"].as_u64(),
            };
        }
        Some("context_length_exceeded" | "context_window_exceeded" | "prompt_too_long") => {
            return ContextOverflow;
        }
        Some("server_error" | "overloaded_error" | "service_unavailable") => return Unavailable,
        _ => {}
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
        Other("Claude reported a failed turn".into())
    }
}
