use super::*;
use axum::{Form, Json, Router, http::StatusCode, routing::post};
use std::collections::HashMap;

async fn endpoint(Form(fields): Form<HashMap<String, String>>) -> (StatusCode, Json<Value>) {
    assert_eq!(fields["grant_type"], "refresh_token");
    assert_eq!(fields["client_id"], "client");
    assert_eq!(fields["resource"], API);
    let reply = match fields["refresh_token"].as_str() {
        "keep" => json!({"access_token":"new"}),
        "rotate" => json!({"access_token":"new","refresh_token":"replacement"}),
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":"private failure detail"})),
            );
        }
    };
    (StatusCode::OK, Json(reply))
}

// Exercise the real blocking HTTP and form code without reading the Keychain.
#[tokio::test]
async fn refresh_handles_rotation_and_redacts_errors() -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/token", listener.local_addr()?);
    let app = Router::new().route("/token", post(endpoint));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let result=tokio::task::spawn_blocking(move||->Result<()>{
        let http=Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
        let old=|token:&str|json!({"client_id":"client","subject":"test","refresh_token":token,"scope":DIRECT});
        for (input,expected) in [("keep","keep"),("rotate","replacement")] {
            let next=refresh(&http,&url,&old(input))?;
            assert_eq!(next["access_token"],"new");
            assert_eq!(next["refresh_token"],expected);
            assert_eq!(next["subject"],"test");
            assert_eq!(next["scope"],DIRECT);
        }
        let error=refresh(&http,&url,&old("expired")).unwrap_err().to_string();
        assert!(error.contains("401") && !error.contains("private failure detail"));
        Ok(())
    }).await?;
    task.abort();
    result
}
