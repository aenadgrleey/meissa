use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::{Url, blocking::Client};
use security_framework::passwords::{get_generic_password, set_generic_password};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
mod local;
#[doc(hidden)]
pub use local::serve_local_auth;

const SERVICE: &str = "meissa.openai.direct";
const API: &str = "https://api.openai.com/v1";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const DIRECT: &str = "chatgpt.tokens.use.direct";
fn read(key: &str) -> Result<Option<Value>> {
    match get_generic_password(SERVICE, key) {
        Ok(v) => Ok(Some(serde_json::from_slice(&v)?)),
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn save(key: &str, v: &Value) -> Result<()> {
    set_generic_password(SERVICE, key, &serde_json::to_vec(v)?)?;
    ensure!(
        read(key)?.as_ref() == Some(v),
        "Keychain verification failed"
    );
    Ok(())
}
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

fn callback(target: &str, state: &str) -> Result<(String, String)> {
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
    let id = get("client_id")?;
    ensure!(id != "dynamic_agent_client", "Missing issued ID");
    Ok((get("code")?, id))
}
fn sign_in(http: &Client) -> Result<Value> {
    let host = match read("host")? {
        Some(v) => v,
        None => {
            let v = json!(uuid::Uuid::new_v4().urn().to_string());
            save("host", &v)?;
            v
        }
    };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://{}/auth/callback", listener.local_addr()?);
    let (state, nonce, verifier) = (random(), random(), random());
    let mut url = Url::parse("https://auth.openai.com/api/accounts/authorize")?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", "dynamic_agent_client"),
        ("ext_agent_host_id", host.as_str().context("Missing host")?),
        ("agent_name_hint", "Meissa"),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        (
            "scope",
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        ),
        ("resource", API),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &B64.encode(Sha256::digest(&verifier))),
    ]);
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
    let (code, id) = loop {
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
            ("client_id", &id),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", API),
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
    checks.set_audience(&[&id]);
    checks.set_issuer(&["https://auth.openai.com"]);
    let claims = decode::<Value>(token, &DecodingKey::from_jwk(key)?, &checks)?.claims;
    ensure!(claims["nonce"] == nonce, "Nonce mismatch");
    data["subject"] = json!(field(&claims, "sub")?);
    data["client_id"] = json!(id);
    Ok(data)
}
// Keep only the short-lived access token in process memory between requests.
// Serialize reads and refreshes across sessions in this process.
#[derive(Default)]
struct AccessCache(Option<(String, u64)>);

impl AccessCache {
    fn get(&mut self, now: u64, load: impl FnOnce() -> Result<(String, u64)>) -> Result<String> {
        if let Some((token, expiry)) = &self.0
            && *expiry > now + 90
        {
            return Ok(token.clone());
        }
        self.0 = None;
        let (token, expiry) = load()?;
        self.0 = Some((token.clone(), expiry));
        Ok(token)
    }
}

/// Blocking OAuth entry point for the Responses WebSocket driver.
pub fn account_access(account: Option<&str>) -> Result<String> {
    let client = oauth_client()?;
    match account {
        Some(label) => profile_access(&client, label),
        None => access(&client),
    }
}

fn oauth_client() -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

pub fn access(http: &Client) -> Result<String> {
    static CACHE: std::sync::Mutex<AccessCache> = std::sync::Mutex::new(AccessCache(None));
    CACHE
        .lock()
        .map_err(|_| anyhow::anyhow!("Access cache unavailable"))?
        .get(now(), || load_access(http, "account"))
}

fn refresh(http: &Client, endpoint: &str, old: &Value) -> Result<Value> {
    let res = http
        .post(endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", field(old, "client_id")?),
            ("refresh_token", field(old, "refresh_token")?),
            ("resource", API),
        ])
        .send()?;
    if !res.status().is_success() {
        bail!("Refresh failed: {}", res.status())
    }
    let mut next: Value = res.json()?;
    for k in ["scope", "id_token", "refresh_token"] {
        if next[k].is_null() {
            next[k] = old[k].clone()
        }
    }
    for k in ["client_id", "subject"] {
        next[k] = old[k].clone()
    }
    Ok(next)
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

/// An explicit local registration. The original account remains under its legacy key.
pub fn profile_access(http: &Client, label: &str) -> Result<String> {
    use std::{
        collections::HashMap,
        sync::{Arc, LazyLock, Mutex},
    };
    static PROFILES: LazyLock<Mutex<HashMap<String, Arc<Mutex<AccessCache>>>>> =
        LazyLock::new(Default::default);
    let key = profile_key(label)?;
    let cache = PROFILES
        .lock()
        .map_err(|_| anyhow::anyhow!("Profile cache unavailable"))?
        .entry(key.clone())
        .or_default()
        .clone();
    cache
        .lock()
        .map_err(|_| anyhow::anyhow!("Access cache unavailable"))?
        .get(now(), || load_access(http, &key))
}

fn load_access(http: &Client, key: &str) -> Result<(String, u64)> {
    if let Some(helper) = option_env!("MEISSA_AUTH_HELPER") {
        return local::request(helper, key);
    }
    keychain_access(http, key)
}

fn keychain_access(http: &Client, key: &str) -> Result<(String, u64)> {
    let mut data = match read(key)? {
        None => {
            let new = sign_in(http)?;
            if key != "account" {
                if let Some(primary) = read("account")? {
                    ensure!(
                        field(&new, "subject")? != field(&primary, "subject")?,
                        "The original account was selected. No additional profile saved."
                    );
                }
                ensure!(
                    read(key)?.is_none(),
                    "Profile was registered by another process"
                );
            }
            new
        }
        Some(old) => {
            if old["expires_at"].as_u64().unwrap_or(0) > now() + 90 {
                return Ok((
                    field(&old, "access_token")?.to_owned(),
                    old["expires_at"].as_u64().context("No expiry")?,
                ));
            }
            refresh(http, TOKEN, &old)?
        }
    };
    ensure!(
        field(&data, "scope")?
            .split_whitespace()
            .any(|s| s == DIRECT),
        "ChatGPT plan access not granted"
    );
    field(&data, "refresh_token")?;
    data["expires_at"] = json!(now() + data["expires_in"].as_u64().context("No token lifetime")?);
    let token = field(&data, "access_token")?.to_owned();
    save(key, &data)?;
    eprintln!("Verified saved Meissa registration in Keychain.");
    Ok((token, data["expires_at"].as_u64().context("No expiry")?))
}

#[test]
fn repeated_requests_use_memory_until_refresh_window() -> Result<()> {
    let mut cache = AccessCache::default();
    cache.get(0, || Ok(("first".into(), 200)))?;
    for t in [1, 2, 109] {
        assert_eq!(
            cache.get(t, || panic!("unexpected Keychain read"))?,
            "first"
        );
    }
    assert!(cache.get(110, || bail!("refresh failed")).is_err());
    assert_eq!(cache.get(111, || Ok(("second".into(), 400)))?, "second");
    Ok(())
}

#[test]
fn callback_binding() {
    let path = "/auth/callback?state=s&code=c&client_id=id";
    assert_eq!(callback(path, "s").unwrap(), ("c".into(), "id".into()));
    assert!(callback(path, "other").is_err());
    for suffix in ["&state=s", "&error=access_denied", "&code=d"] {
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
