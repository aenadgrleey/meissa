use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::{Url, blocking::Client};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod keychain;
use keychain::{read, save};
mod local;
#[doc(hidden)]
pub use local::serve_local_auth;

// Public native OAuth client used by Codex. No client secret is involved.
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const REDIRECT: &str = "http://localhost:1455/auth/callback";
const TOKEN: &str = "https://auth.openai.com/oauth/token";
const USAGE: &str = "https://chatgpt.com/backend-api/wham/usage";
const AUTH_CLAIM: &str = "https://api.openai.com/auth";
mod direct;
pub use direct::{access, profile_access};

fn random() -> String {
    B64.encode(rand::random::<[u8; 32]>())
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing {k}"))
}

fn callback(target: &str, state: &str) -> Result<String> {
    let u = Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|_| anyhow::anyhow!("Invalid callback"))?;
    ensure!(u.path() == "/auth/callback", "Wrong path");
    let get = |key: &str| -> Result<String> {
        let mut vals = u.query_pairs().filter(|(k, _)| k == key);
        let val = vals
            .next()
            .context("Missing OAuth parameter")?
            .1
            .into_owned();
        ensure!(
            vals.next().is_none() && !val.is_empty(),
            "Invalid OAuth parameter"
        );
        Ok(val)
    };
    ensure!(get("state")? == state, "Unrecognized callback");
    ensure!(
        !u.query_pairs().any(|(k, _)| k == "error"),
        "Authorization declined or unavailable"
    );
    if u.query_pairs().any(|(k, _)| k == "client_id") {
        ensure!(get("client_id")? == CLIENT_ID, "Wrong OAuth client");
    }
    get("code")
}

fn authorization_url(state: &str, verifier: &str) -> Result<Url> {
    let mut url = Url::parse("https://auth.openai.com/oauth/authorize")?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", CLIENT_ID),
        ("response_type", "code"),
        ("redirect_uri", REDIRECT),
        ("scope", "openid profile email offline_access"),
        ("state", state),
        ("code_challenge_method", "S256"),
        ("code_challenge", &B64.encode(Sha256::digest(verifier))),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "meissa"),
    ]);
    Ok(url)
}

fn sign_in(http: &Client) -> Result<Value> {
    let listener = TcpListener::bind("127.0.0.1:1455").context("Codex login port in use")?;
    let (state, verifier) = (random(), random());
    let url = authorization_url(&state, &verifier)?;
    eprintln!("Continue with ChatGPT in Zen. Waiting for approval for 15 minutes.");
    ensure!(
        Command::new("/usr/bin/open")
            .stdin(std::process::Stdio::null())
            .args(["-a", "Zen", url.as_str()])
            .status()?
            .success(),
        "Cannot launch Zen"
    );
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + Duration::from_secs(900);
    let code = loop {
        ensure!(Instant::now() < deadline, "Sign-in timed out");
        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(150));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut line = String::new();
        if BufReader::new((&stream).take(16384))
            .read_line(&mut line)
            .is_err()
        {
            continue;
        }
        let Some(target) = line
            .strip_prefix("GET ")
            .and_then(|s| s.split_whitespace().next())
        else {
            continue;
        };
        if !target.starts_with("/auth/callback?") {
            continue;
        }
        let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
            continue;
        };
        if !url.query_pairs().any(|(k, v)| k == "state" && v == state) {
            continue;
        }
        let result = callback(target, &state);
        let star = base64::engine::general_purpose::STANDARD
            .encode(include_bytes!("../../../assets/icon.png"));
        let page = include_str!("return.html").replace("STAR", &star);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
            page.len(),
            page
        );
        break result?;
    };
    let mut data: Value = http
        .post(TOKEN)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", REDIRECT),
        ])
        .send()?
        .error_for_status()?
        .json()?;
    let token = field(&data, "id_token")?;
    let keys: JwkSet = http
        .get("https://auth.openai.com/.well-known/jwks.json")
        .send()?
        .error_for_status()?
        .json()?;
    let header = decode_header(token)?;
    let key = keys
        .find(&header.kid.context("No key ID")?)
        .context("Unknown signing key")?;
    let mut checks = Validation::new(Algorithm::RS256);
    checks.set_audience(&[CLIENT_ID]);
    checks.set_issuer(&["https://auth.openai.com"]);
    let claims = decode::<Value>(token, &DecodingKey::from_jwk(key)?, &checks)?.claims;
    data["subject"] = json!(field(&claims, "sub")?);
    data["email"] = claims["email"].clone();
    data["name"] = claims["name"].clone();
    let workspace = workspace_id(&data)?;
    if let Some(id) = claims[AUTH_CLAIM]["chatgpt_account_id"].as_str() {
        ensure!(id == workspace, "Mismatched ChatGPT workspace");
    }
    data["workspace_id"] = json!(workspace);
    Ok(data)
}

// Read routing metadata from the access token received directly from the
// token endpoint. Identity is established separately by the verified ID token.
fn workspace_id(data: &Value) -> Result<String> {
    let token = field(data, "access_token")?;
    let payload = token.split('.').nth(1).context("Missing ChatGPT claims")?;
    let claims: Value = serde_json::from_slice(&B64.decode(payload)?)?;
    Ok(field(&claims[AUTH_CLAIM], "chatgpt_account_id")?.to_owned())
}

// Keep only the short-lived access token in process memory between requests.
// Serialize reads and refreshes across sessions in this process.
#[derive(Default)]
struct AccessCache(Option<Credentials>);

impl AccessCache {
    fn get(
        &mut self,
        now: u64,
        action: Action,
        load: impl FnOnce() -> Result<Option<Credentials>>,
    ) -> Result<Option<Credentials>> {
        if action == Action::Read
            && let Some(v) = &self.0
            && v.expires > now + 90
        {
            return Ok(Some(v.clone()));
        }
        self.0 = None;
        self.0 = load()?;
        Ok(self.0.clone())
    }
}

pub fn usage(value: &Credentials) -> Result<Value> {
    let http = oauth_client()?;
    request_usage(&http, USAGE, value)
}

fn request_usage(http: &Client, endpoint: &str, value: &Credentials) -> Result<Value> {
    let result: Value = http
        .get(endpoint)
        .bearer_auth(&value.token)
        .header("ChatGPT-Account-Id", &value.workspace_id)
        .header("originator", "meissa")
        .send()?
        .error_for_status()?
        .json()?;
    if let Some(id) = result["account_id"].as_str() {
        ensure!(id == value.workspace_id, "Mismatched usage workspace");
    }
    Ok(result)
}

fn oauth_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("meissa/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn refresh(http: &Client, endpoint: &str, old: &Value) -> Result<Value> {
    let res = http
        .post(endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("refresh_token", field(old, "refresh_token")?),
        ])
        .send()?;
    if !res.status().is_success() {
        bail!("Refresh failed: {}", res.status())
    }
    let mut next: Value = res.json()?;
    ensure!(
        workspace_id(&next)? == field(old, "workspace_id")?,
        "Refreshed workspace changed"
    );
    if next["refresh_token"].is_null() {
        next["refresh_token"] = old["refresh_token"].clone();
    }
    for k in ["workspace_id", "subject", "email", "name"] {
        next[k] = old[k].clone()
    }
    Ok(next)
}

pub fn validate_label(label: &str) -> Result<()> {
    profile_key(label).map(drop)
}

fn profile_key(label: &str) -> Result<String> {
    ensure!(
        (1..=48).contains(&label.len())
            && label
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
        "Invalid profile label"
    );
    Ok(format!("account:{label}"))
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Credentials {
    pub token: String,
    pub subject: String,
    pub workspace_id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    expires: u64,
}

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Action {
    Read,
    SignIn,
    SignOut,
}

pub fn account(account: Option<&str>, action: Action) -> Result<Option<Credentials>> {
    credentials(&oauth_client()?, account, action)
}

fn credentials(http: &Client, label: Option<&str>, action: Action) -> Result<Option<Credentials>> {
    use std::{
        collections::HashMap,
        sync::{Arc, LazyLock, Mutex},
    };
    type Profiles = HashMap<String, Arc<Mutex<AccessCache>>>;
    static PROFILES: LazyLock<Mutex<Profiles>> = LazyLock::new(Default::default);
    let key = label
        .map(profile_key)
        .transpose()?
        .unwrap_or_else(|| "account".to_string());
    let cache = PROFILES
        .lock()
        .map_err(|_| anyhow::anyhow!("Profile cache unavailable"))?
        .entry(key.clone())
        .or_default()
        .clone();
    let mut cache = cache
        .lock()
        .map_err(|_| anyhow::anyhow!("Profile cache unavailable"))?;
    cache.get(now(), action, || {
        if let Some(helper) = option_env!("MEISSA_AUTH_HELPER") {
            return local::request(helper, &key, action);
        }
        keychain_access(http, &key, action)
    })
}

fn keychain_access(http: &Client, key: &str, action: Action) -> Result<Option<Credentials>> {
    if action == Action::SignOut {
        keychain::delete(key)?;
        return Ok(None);
    }
    let mut data = match read(key)? {
        None if action == Action::Read => return Ok(None),
        None => {
            let new = sign_in(http)?;
            ensure!(
                read(key)?.is_none(),
                "Profile was registered by another process"
            );
            new
        }
        Some(old) if action == Action::SignIn => {
            let new = sign_in(http)?;
            ensure!(
                field(&new, "subject")? == field(&old, "subject")?
                    && field(&new, "workspace_id")? == field(&old, "workspace_id")?,
                "Different account selected. Create a separate profile."
            );
            new
        }
        Some(old) => {
            if old["expires_at"].as_u64().unwrap_or(0) > now() + 90 {
                return saved(&old).map(Some);
            }
            refresh(http, TOKEN, &old)?
        }
    };
    // Retain only the identity fields needed after login.
    if let Some(fields) = data.as_object_mut() {
        fields.remove("id_token");
    }
    field(&data, "refresh_token")?;
    data["expires_at"] = json!(now() + data["expires_in"].as_u64().context("No token lifetime")?);
    let value = saved(&data)?;
    save(key, &data)?;
    Ok(Some(value))
}

fn saved(data: &Value) -> Result<Credentials> {
    Ok(Credentials {
        token: field(data, "access_token")?.into(),
        expires: data["expires_at"].as_u64().context("No expiry")?,
        subject: field(data, "subject")?.into(),
        workspace_id: field(data, "workspace_id")?.into(),
        email: data["email"].as_str().map(str::to_owned),
        name: data["name"].as_str().map(str::to_owned),
    })
}

#[test]
fn repeated_requests_use_memory_until_refresh_window() -> Result<()> {
    let mut cache = AccessCache::default();
    let load = || {
        Ok(Some(Credentials {
            token: "fixture".into(),
            subject: "id".into(),
            workspace_id: "workspace".into(),
            name: None,
            email: None,
            expires: 200,
        }))
    };
    cache.get(0, Action::Read, load)?;
    for t in [1, 2, 109] {
        assert!(
            cache
                .get(t, Action::Read, || panic!("unexpected Keychain read"))?
                .is_some()
        );
    }
    assert!(
        cache
            .get(110, Action::Read, || bail!("refresh failed"))
            .is_err()
    );
    cache.get(111, Action::Read, load)?;
    cache.get(112, Action::SignOut, || Ok(None))?;
    assert!(cache.get(113, Action::Read, || Ok(None))?.is_none());
    Ok(())
}

#[test]
fn callback_binding() {
    let path = "/auth/callback?state=s&code=c";
    assert_eq!(callback(path, "s").unwrap(), "c");
    assert!(callback(path, "other").is_err());
    for suffix in [
        "&state=s",
        "&error=access_denied",
        "&code=d",
        "&client_id=wrong",
    ] {
        assert!(callback(&format!("{path}{suffix}"), "s").is_err())
    }
}

#[cfg(test)]
mod refresh_tests;

#[cfg(test)]
#[test]
fn profile_keys_are_distinct_from_legacy_and_host() {
    assert_eq!(profile_key("second").unwrap(), "account:second");
    assert_ne!(profile_key("host").unwrap(), "host");
    assert_ne!(profile_key("account").unwrap(), "account");
    for label in ["", "a:b", "A", "two words"] {
        assert!(profile_key(label).is_err());
    }
}
