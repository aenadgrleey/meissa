use super::*;
use axum::{
    Form, Json, Router,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use std::collections::HashMap;

fn fixture(id: &str) -> String {
    let payload = json!({(AUTH_CLAIM): {"chatgpt_account_id": id}});
    format!("test.{}.fixture", B64.encode(payload.to_string()))
}

async fn endpoint(Form(fields): Form<HashMap<String, String>>) -> (StatusCode, Json<Value>) {
    assert_eq!(fields["grant_type"], "refresh_token");
    assert_eq!(fields["client_id"], CLIENT_ID);
    assert!(!fields.contains_key("resource"));
    let reply = match fields["refresh_token"].as_str() {
        "keep" => json!({"access_token":fixture("work")}),
        "rotate" => json!({"access_token":fixture("work"),"refresh_token":"replacement"}),
        "swap" => json!({"access_token":fixture("other")}),
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":"private failure detail"})),
            );
        }
    };
    (StatusCode::OK, Json(reply))
}

async fn usage_endpoint(headers: HeaderMap) -> Json<Value> {
    assert!(headers["authorization"] == "Bearer fixture");
    assert_eq!(headers["chatgpt-account-id"], "work");
    assert_eq!(headers["originator"], "meissa");
    Json(json!({"account_id":"work","rate_limit":{"allowed":true}}))
}

#[test]
fn authorization_binds_callback_and_pkce_to_meissa() -> Result<()> {
    let url = authorization_url("state", "verifier")?;
    assert_eq!(url.host_str(), Some("auth.openai.com"));
    assert_eq!(url.path(), "/oauth/authorize");
    let fields = url.query_pairs().collect::<HashMap<_, _>>();
    assert_eq!(fields["client_id"], CLIENT_ID);
    assert_eq!(fields["redirect_uri"], REDIRECT);
    assert_eq!(fields["originator"], "meissa");
    assert_eq!(
        fields["code_challenge"],
        B64.encode(Sha256::digest("verifier"))
    );
    assert_eq!(fields["code_challenge_method"], "S256");
    assert!(!fields.contains_key("resource"));
    Ok(())
}

#[tokio::test]
async fn refresh_and_usage_stay_in_one_workspace() -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route("/token", post(endpoint))
        .route("/usage", get(usage_endpoint))
        .route(
            "/other",
            get(|| async { Json(json!({"account_id":"other"})) }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result = tokio::task::spawn_blocking(move || check_http(&url)).await?;
    task.abort();
    result
}

fn check_http(url: &str) -> Result<()> {
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let old = |token: &str| json!({"workspace_id":"work","subject":"test","refresh_token":token});
    let endpoint = format!("{url}/token");
    for (input, expected) in [("keep", "keep"), ("rotate", "replacement")] {
        let next = refresh(&http, &endpoint, &old(input))?;
        assert!(next["refresh_token"] == expected);
        assert_eq!(next["subject"], "test");
        assert_eq!(next["workspace_id"], "work");
    }
    assert!(refresh(&http, &endpoint, &old("swap")).is_err());
    let error = refresh(&http, &endpoint, &old("expired"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("401") && !error.contains("private failure detail"));
    let value = saved(&json!({
        "workspace_id":"work","subject":"test","access_token":"fixture","expires_at":123
    }))?;
    let quota = request_usage(&http, &format!("{url}/usage"), &value)?;
    assert_eq!(quota["rate_limit"]["allowed"], true);
    assert!(request_usage(&http, &format!("{url}/other"), &value).is_err());
    Ok(())
}
