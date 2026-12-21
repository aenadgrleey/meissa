//! Decoded wire fixtures only. No network, subprocesses, API clients or credentials.
use provider_failures::{
    ProviderError::{self, *},
    classify_claude, classify_message, classify_openai,
};
use serde_json::{Value, json};

#[test]
fn http_429_does_not_identify_subscription_exhaustion() {
    let body = json!({"error":{"message":"private detail","type":"invalid_request_error"}});
    assert_eq!(
        classify_openai(Some(429), None, &body),
        RateLimited { retry_after: None }
    );
    let body = json!({"error":{"code":"rate_limit_exceeded","retry_after":40}});
    assert_eq!(
        classify_openai(Some(429), Some(7), &body),
        RateLimited {
            retry_after: Some(7)
        }
    );
    let body = json!({"error":{"code":"insufficient_quota","resets_at":1820000000}});
    assert_eq!(
        classify_openai(Some(429), Some(7), &body),
        UsageLimitReached {
            resets_at: Some(1820000000)
        }
    );
    assert_eq!(
        classify_message(
            "HTTP status client error (429 Too Many Requests) for url (https://example.invalid/private)"
        ),
        RateLimited { retry_after: None }
    );
}

#[test]
fn ws_plan_limit_without_status_survives_only_before_message_reduction() {
    let ws = json!({"type":"error","error":{
        "type":"invalid_request_error",
        "code":"subscription_sharing_usage_limit_exceeded",
        "message":"private detail"
    }});
    assert_eq!(
        classify_openai(None, None, &ws),
        UsageLimitReached { resets_at: None }
    );
    assert_eq!(
        classify_message("Responses error: subscription_sharing_usage_limit_exceeded"),
        UsageLimitReached { resets_at: None }
    );
    assert_eq!(
        classify_message(
            "status=None type=invalid_request_error code=subscription_sharing_usage_limit_exceeded param=- message=redacted"
        ),
        UsageLimitReached { resets_at: None }
    );
    // Current WS driver replaces any unlisted code with the event type.
    assert!(matches!(
        classify_message("Responses error: error"),
        Other(_)
    ));
}

#[test]
fn sse_nested_response_failures_and_incomplete_replies() {
    let data = r#"data: {"type":"response.failed","response":{"error":{"code":"context_length_exceeded","message":"private input"}}}"#;
    let payload: Value = serde_json::from_str(data.strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(classify_openai(None, None, &payload), ContextOverflow);
    assert!(matches!(
        classify_message("OpenAI stream failed: \"response.failed\""),
        Other(_)
    ));
    let payload = json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}});
    assert!(matches!(classify_openai(None, None, &payload), Other(_)));
    let payload = json!({"type":"error","code":"invalid_api_key"});
    assert_eq!(
        classify_openai(None, None, &payload),
        AuthenticationRequired
    );
}

#[test]
fn ws_error_codes_win_over_status_and_type() {
    let ws = json!({"type":"error","status":429,
        "error":{"type":"invalid_request_error","code":"subscription_sharing_usage_limit_exceeded","resets_at":-1}});
    assert_eq!(
        classify_openai(None, None, &ws),
        UsageLimitReached { resets_at: None }
    );
    let ws = json!({"type":"error","status":503,"error":{"code":"overloaded_error"}});
    assert_eq!(classify_openai(None, None, &ws), Unavailable);
    assert_eq!(
        classify_message("Responses error: rate_limit_exceeded (HTTP 429)"),
        RateLimited { retry_after: None }
    );
    assert_eq!(
        classify_message("WebSocket handshake HTTP 401 Unauthorized"),
        AuthenticationRequired
    );
    assert_eq!(classify_message("WebSocket connection failed"), Unavailable);
}

#[test]
fn claude_interprets_only_failure_records() {
    let mut result = json!({"type":"result","is_error":false,"result":"Not logged in"});
    assert!(matches!(classify_claude(&result), Other(_)));
    result["is_error"] = json!(true);
    assert_eq!(classify_claude(&result), AuthenticationRequired);
    result["result"] = json!("You've hit your weekly limit");
    assert_eq!(
        classify_claude(&result),
        UsageLimitReached { resets_at: None }
    );
    let assistant = json!({"type":"assistant","isApiErrorMessage":true,"message":{"content":[{"type":"text","text":"Prompt is too long"}]}});
    assert_eq!(classify_claude(&assistant), ContextOverflow);
    let api = json!({"type":"error","error":{"type":"rate_limit_error","retry_after":20}});
    assert_eq!(
        classify_claude(&api),
        RateLimited {
            retry_after: Some(20)
        }
    );
    assert_eq!(
        classify_message("Claude authentication failed. Check the selected CLI profile."),
        AuthenticationRequired
    );
    assert_eq!(
        classify_message("Claude usage limit reached. Check the selected CLI profile."),
        UsageLimitReached { resets_at: None }
    );
}

#[test]
fn ambiguous_delivery_precedes_nested_diagnostics() {
    for message in [
        "WebSocket interrupted, delivery unknown (Unscoped Responses error, HTTP Some(429))",
        "Timed out, delivery unknown",
        "Claude timed out",
        "Claude stream ended before result",
        "OpenAI stream closed before completion",
        "error sending request for url (https://example.invalid)",
        "error decoding response body",
    ] {
        assert_eq!(classify_message(message), DeliveryUnknown, "{message}");
    }
    assert_eq!(
        classify_openai(Some(504), None, &Value::Null),
        DeliveryUnknown
    );
    assert_eq!(classify_openai(Some(503), None, &Value::Null), Unavailable);
}

#[test]
fn serialized_unknown_error_does_not_copy_private_content() {
    let data = json!({"type":"error","error":{"code":"private_kind","message":"private context"}});
    for item in [
        classify_openai(None, None, &data),
        classify_claude(&data),
        classify_message("unknown: private text, URI /429"),
    ] {
        assert!(matches!(item, Other(_)));
        let wire = serde_json::to_string(&item).unwrap();
        assert!(!wire.contains("private"));
        assert_eq!(serde_json::from_str::<ProviderError>(&wire).unwrap(), item);
    }
}
