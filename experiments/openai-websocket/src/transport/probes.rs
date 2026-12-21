//! Raw frames bypass the driver's own serialization and full-history fallback.
use super::*;
use anyhow::ensure;
use std::collections::HashSet;

fn create(text: &str) -> Value {
    json!({"type":"response.create","model":"gpt-6.3-astra","store":false,
        "include":["reasoning.encrypted_content"],"input":[{"role":"user","content":text}]})
}

async fn send(ws: &mut Socket, body: &Value) -> Result<()> {
    timeout(CONNECT, ws.send(Message::text(body.to_string())))
        .await?
        .map_err(|_| anyhow!("write failed"))
}

async fn read_event(ws: &mut Socket) -> Result<Value> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str(&text).context("invalid JSON");
            }
            Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(|_| anyhow!("pong failed"))?,
            Some(Ok(Message::Pong(_))) => (),
            _ => bail!("socket closed before terminal event"),
        }
    }
}

// Keep only diagnostic words, never raw server strings, response IDs or content.
fn diagnostic(e: &Value) -> String {
    let err = if e["error"].is_object() {
        &e["error"]
    } else {
        &e["response"]["error"]
    };
    let field = |key: &str| {
        err[key]
            .as_str()
            .filter(|v| v.len() < 60 && v.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .unwrap_or("-")
    };
    let msg = err["message"].as_str().unwrap_or("");
    let words = if msg.contains("Unsupported parameter") && msg.contains("stream_id") {
        "unsupported stream_id"
    } else {
        "redacted"
    };
    format!(
        "status={:?} type={} code={} param={} message={words}",
        e["status"].as_u64(),
        field("type"),
        field("code"),
        field("param")
    )
}

struct Reply {
    id: String,
    text: String,
    tagged: bool,
}
async fn once(ws: &mut Socket, body: Value) -> Result<Reply> {
    send(ws, &body).await?;
    let mut text = String::new();
    loop {
        let e = read_event(ws).await?;
        match e["type"].as_str() {
            Some("error" | "response.failed" | "response.incomplete") => {
                bail!("{}", diagnostic(&e))
            }
            Some("response.output_text.delta") => {
                text.push_str(e["delta"].as_str().context("delta missing")?)
            }
            Some("response.completed") => {
                return Ok(Reply {
                    id: e["response"]["id"]
                        .as_str()
                        .context("missing response ID")?
                        .into(),
                    text,
                    tagged: body.get("stream_id").is_some() && e["stream_id"] == body["stream_id"],
                });
            }
            _ => {}
        }
    }
}

async fn socket() -> Result<Socket> {
    Endpoint::ChatGpt { named: false }.connect().await
}

async fn alternate() -> Result<()> {
    let mut ws = socket().await?;
    let mut roots = vec![];
    for name in ["A", "B"] {
        let nonce = Uuid::new_v4();
        let answer = once(
            &mut ws,
            create(&format!("Remember this UUID: {nonce}. Reply only READY.")),
        )
        .await?;
        ensure!(answer.text.trim() == "READY", "unexpected acknowledgement");
        roots.push((name, nonce.to_string(), answer.id));
        eprintln!("sequential {name}: READY");
    }
    for (name, nonce, parent) in roots {
        let mut body = create("Repeat the previous UUID exactly. No other text.");
        body["previous_response_id"] = json!(parent);
        match once(&mut ws, body).await {
            Ok(r) => eprintln!("sequential {name} recall: exact={}", r.text.trim() == nonce),
            Err(e) => eprintln!("sequential {name} recall: {e}"),
        }
    }
    Ok(())
}

async fn simultaneous() -> Result<()> {
    let mut ws = socket().await?;
    let start = Instant::now();
    send(&mut ws,&create("Reply with the integers from 1 to 60 in ascending order separated by spaces. No other text.")).await?;
    send(&mut ws, &create("Reply only SECOND.")).await?;
    let mut active = HashSet::new();
    let mut peak = 0;
    let mut terminals = 0;
    let mut deltas = 0;
    let mut first_delta = true;
    let mut counts = [0, 0];
    while terminals < 2 {
        let e = read_event(&mut ws).await?;
        let ms = start.elapsed().as_millis();
        match e["type"].as_str() {
            Some("response.created") => {
                active.insert(
                    e["response"]["id"]
                        .as_str()
                        .context("missing response ID")?
                        .to_string(),
                );
                peak = peak.max(active.len());
                eprintln!("parallel +{ms}ms created, active={}", active.len());
            }
            Some("response.output_text.delta") => {
                if first_delta {
                    eprintln!("parallel +{ms}ms first delta");
                    first_delta = false;
                }
                deltas += 1;
            }
            Some("response.completed") => {
                let text = e["response"]["output"]
                    .as_array()
                    .context("missing output")?
                    .iter()
                    .filter_map(|x| x["content"].as_array())
                    .flatten()
                    .filter_map(|x| x["text"].as_str())
                    .collect::<String>();
                if text.trim() == "SECOND" {
                    counts[1] += 1;
                }
                if text.trim().starts_with("1 ") && text.trim().ends_with("60") {
                    counts[0] += 1;
                }
                active.remove(e["response"]["id"].as_str().context("missing id")?);
                eprintln!(
                    "parallel +{ms}ms completed, active={}, total deltas={deltas}",
                    active.len()
                );
                terminals += 1;
            }
            Some("error" | "response.failed" | "response.incomplete") => {
                eprintln!("parallel +{ms}ms {}", diagnostic(&e));
                terminals += 1;
            }
            _ => {}
        }
    }
    eprintln!("parallel: peak={peak}, matching answers={counts:?}");
    Ok(())
}

async fn named() -> Result<()> {
    let control = create("Reply only READY.");
    for name in [
        None,
        Some("main".to_string()),
        Some(Uuid::new_v4().to_string()),
    ] {
        let mut ws = socket().await?;
        let mut body = control.clone();
        let label = match name {
            None => "omitted",
            Some(ref s) if s == "main" => "main",
            _ => "UUID",
        };
        if let Some(id) = name {
            body["stream_id"] = json!(id);
        }
        match once(&mut ws, body).await {
            Ok(r) => eprintln!(
                "stream_id={label}: READY={} echoed_tag={}",
                r.text.trim() == "READY",
                r.tagged
            ),
            Err(e) => eprintln!("stream_id={label}: {e}"),
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "diagnostic only: uses ChatGPT plan on explicit opt-in"]
async fn live_socket_probes() -> Result<()> {
    ensure!(
        std::env::var("MEISSA_ALLOW_KEYCHAIN_PROMPT").as_deref() == Ok("1"),
        "explicit Keychain opt-in required"
    );
    let mut failed = false;
    for (name, probe) in [("named", 0), ("alternate", 1), ("parallel", 2)] {
        eprintln!("Starting {name}");
        let result = timeout(Duration::from_secs(120), async {
            match probe {
                0 => named().await,
                1 => alternate().await,
                _ => simultaneous().await,
            }
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                failed = true;
                eprintln!("{name}: {e}");
            }
            Err(_) => {
                failed = true;
                eprintln!("{name}: timeout");
            }
        }
    }
    ensure!(!failed, "At least one probe did not finish");
    Ok(())
}

async fn probe_header(ws: &mut Socket, beta: bool) -> Result<()> {
    let mut body = create("Reply only READY.");
    let control = once(ws, body.clone()).await?;
    ensure!(
        control.text.trim() == "READY",
        "unexpected control response"
    );
    eprintln!("beta={beta}: default stream READY");
    body["stream_id"] = json!("main");
    match once(ws, body).await {
        Ok(reply) => {
            ensure!(
                reply.tagged && reply.text.trim() == "READY",
                "invalid named reply"
            );
            eprintln!("beta={beta}: named stream READY and tag echoed");
        }
        Err(err) if err.to_string().contains("unsupported stream_id") => {
            eprintln!("beta={beta}: {err}");
        }
        Err(err) => return Err(err),
    }
    Ok(())
}

#[tokio::test]
#[ignore = "explicit ChatGPT plan handshake comparison"]
async fn live_beta_comparison() -> Result<()> {
    ensure!(
        std::env::var("MEISSA_ALLOW_KEYCHAIN_PROMPT").as_deref() == Ok("1"),
        "explicit Keychain opt-in required"
    );
    if let Ok(label) = std::env::var("MEISSA_WS_PROFILE") {
        tokio::task::spawn_blocking(move || {
            let http = reqwest::blocking::Client::builder()
                .timeout(CONNECT)
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            meissa_openai_auth::profile_access(&http, &label)?;
            eprintln!("Selected named Keychain profile");
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    let endpoint = Endpoint::ChatGpt { named: false };
    let mut beta = endpoint.connect_with_beta(true).await?;
    eprintln!("beta handshake succeeded");
    let mut plain = endpoint.connect().await?;
    eprintln!("both sockets open");
    let (a, b) = tokio::join!(
        timeout(TURN, probe_header(&mut beta, true)),
        timeout(TURN, probe_header(&mut plain, false))
    );
    if let Ok(Err(err)) = &a {
        eprintln!("beta=true: {err}");
    }
    if let Ok(Err(err)) = &b {
        eprintln!("beta=false: {err}");
    }
    a??;
    b??;
    Ok(())
}

#[tokio::test]
#[ignore = "explicit ChatGPT plan probe with named stream as first request"]
async fn live_beta_named_first() -> Result<()> {
    ensure!(
        std::env::var("MEISSA_ALLOW_KEYCHAIN_PROMPT").as_deref() == Ok("1"),
        "explicit Keychain opt-in required"
    );
    let mut ws = Endpoint::ChatGpt { named: true }
        .connect_with_beta(true)
        .await?;
    let mut body = create("Reply only READY.");
    body["stream_id"] = json!("main");
    let r = timeout(TURN, once(&mut ws, body)).await??;
    ensure!(
        r.tagged && r.text.trim() == "READY",
        "missing stream tag or unexpected reply"
    );
    Ok(())
}
