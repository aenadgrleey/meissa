//! Only the standalone Platform experiments still use these existing grants.
//! Never return a ChatGPT Codex credential to a Platform API caller.
use super::*;
const SERVICE: &str = "meissa.openai.direct";

pub fn access(http: &Client) -> Result<String> {
    existing(http, "account")
}

pub fn profile_access(http: &Client, label: &str) -> Result<String> {
    existing(http, &profile_key(label)?)
}

fn existing(http: &Client, key: &str) -> Result<String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("Registration unavailable"))?;
    let old = keychain::read_from(SERVICE, key)?.context("No direct registration")?;
    if old["expires_at"].as_u64().unwrap_or(0) > now() + 90 {
        return Ok(field(&old, "access_token")?.into());
    }
    let mut next: Value = http
        .post("https://auth.openai.com/api/accounts/oauth/token")
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", field(&old, "client_id")?),
            ("refresh_token", field(&old, "refresh_token")?),
            ("resource", "https://api.openai.com/v1"),
        ])
        .send()?
        .error_for_status()?
        .json()?;
    for k in [
        "client_id",
        "subject",
        "name",
        "email",
        "refresh_token",
        "scope",
        "id_token",
    ] {
        if next[k].is_null() {
            next[k] = old[k].clone()
        }
    }
    ensure!(
        field(&next, "scope")?
            .split_whitespace()
            .any(|s| s == "chatgpt.tokens.use.direct"),
        "Missing direct grant"
    );
    next["expires_at"] = json!(now() + next["expires_in"].as_u64().context("Missing expiry")?);
    let token = field(&next, "access_token")?.to_owned();
    keychain::save_to(SERVICE, key, &next)?;
    Ok(token)
}
