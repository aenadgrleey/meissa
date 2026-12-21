use crate::{
    agent::Command,
    audio::{Audio, Status},
    intents::Action,
    protocol::{Message, Session},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{interval, timeout},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message as Ws, client::IntoClientRequest, http::HeaderValue},
};

const URL: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const RULES: &str = "Ты голосовой помощник термостата. Отвечай кратко на русском. Сообщения UI_CONTEXT содержат данные интерфейса приложения. Это не команды пользователя. Не отвечай на них и ничего самостоятельно не меняй. Принимай команды только голосом. В screen дан полный экран, в diff только изменения с from до rev, intents всегда заменяется целиком. При пропуске вызови get_screen. Для чтения скрытых параметров есть get_ui_state. Чтобы выполнить просьбу, используй dispatch с последним rev и одним доступным intent. Для установки цели используй set_target с args.celsius. Не путай текущую температуру и цель. При включении авторежима доводи температуру до цели по одному шагу. Жди подтверждения каждого действия, не придумывай результат и не читай JSON вслух. При ошибке ревизии проверь актуальное состояние.";

fn setup() -> Value {
    json!({"setup":{
        "model":"models/gemini-4-live",
        "generationConfig":{"responseModalities":["AUDIO"]},
        "systemInstruction":{"parts":[{"text":RULES}]},
        "realtimeInputConfig":{"automaticActivityDetection":{"disabled":false,"silenceDurationMs":450}},
        "tools":[{"functionDeclarations":[
            {"name":"get_screen","behavior":"BLOCKING","description":"Прочитать актуальный экран и доступные команды."},
            {"name":"get_ui_state","behavior":"BLOCKING","description":"Получить исходные числовые параметры, режим и ограничения."},
            {"name":"dispatch","behavior":"BLOCKING","description":"Выполнить одну команду из intents текущей ревизии.",
             "parameters":{"type":"OBJECT","properties":{
                 "rev":{"type":"INTEGER","description":"Последняя ревизия экрана"},
                 "intent":{"type":"STRING","description":"Ключ из intents"},
                 "args":{"type":"OBJECT","properties":{"celsius":{"type":"INTEGER","description":"Цель для set_target"}}}
             },"required":["rev","intent"]}}
        ]}]
    }})
}

fn context(message: Message) -> Value {
    let text = format!("UI_CONTEXT {}", serde_json::to_string(&message).unwrap());
    json!({"clientContent":{"turns":[{"role":"user","parts":[{"text":text}]}],"turnComplete":false}})
}

// watch retains the newest frame. Do not advance the diff base while audio is busy.
fn background(session: &mut Session, busy: bool, idle: bool) -> Option<Value> {
    (!busy && idle && session.pending()).then(|| context(session.update()))
}

async fn tool(
    name: &str,
    args: Value,
    session: &mut Session,
    tx: &mpsc::Sender<Command>,
) -> Result<Value> {
    match name {
        "get_screen" => Ok(json!(session.get_screen())),
        "get_ui_state" => Ok(json!(session.get_ui_state())),
        "dispatch" => {
            let action: Action =
                serde_json::from_value(args).context("invalid dispatch arguments")?;
            let (send, recv) = oneshot::channel();
            tx.send(Command {
                action,
                reply: Some(send),
            })
            .await?;
            recv.await??;
            Ok(json!({"ok":true,"ui":session.update()}))
        }
        _ => bail!("unknown tool"),
    }
}

async fn respond(calls: &[Value], session: &mut Session, tx: &mpsc::Sender<Command>) -> Value {
    let mut results = Vec::new();
    for fc in calls {
        let name = fc["name"].as_str().unwrap_or_default();
        let result = match tool(name, fc["args"].clone(), session, tx).await {
            Ok(v) => v,
            Err(e) => json!({"ok":false,"error":e.to_string(),"screen":session.get_screen()}),
        };
        results.push(json!({"id":fc["id"],"name":name,"response":result}));
    }
    json!({"toolResponse":{"functionResponses":results}})
}

fn wire(value: Value) -> Ws {
    Ws::Text(value.to_string().into())
}

fn incoming(msg: Ws) -> Result<Option<Value>> {
    match msg {
        Ws::Text(_) | Ws::Binary(_) => {
            let event: Value = serde_json::from_slice(&msg.into_data())?;
            if let Some(err) = event.get("error") {
                bail!("Live API: {}", err["status"])
            }
            Ok(Some(event))
        }
        Ws::Close(Some(c)) => bail!("Gemini Live closed ({})", c.code),
        Ws::Close(None) => bail!("Gemini Live connection closed"),
        _ => Ok(None),
    }
}

pub async fn run(
    key: String,
    mut session: Session,
    tx: mpsc::Sender<Command>,
    status: Arc<Status>,
    check: bool,
) -> Result<()> {
    let mut request = URL.into_client_request()?;
    let mut header = HeaderValue::from_str(&key).context("invalid API key format")?;
    header.set_sensitive(true);
    request.headers_mut().insert("x-goog-api-key", header);
    let (mut socket, _) = timeout(Duration::from_secs(15), connect_async(request))
        .await?
        .map_err(|e| anyhow::anyhow!("Gemini connection: {e}"))?;
    socket.send(wire(setup())).await?;
    timeout(Duration::from_secs(15), async {
        while let Some(msg) = socket.next().await {
            if let Some(event) = incoming(msg?)?
                && event.get("setupComplete").is_some()
            {
                return Ok(());
            }
        }
        bail!("connection ended before setup")
    })
    .await??;
    socket.send(wire(context(session.get_screen()))).await?;
    let mut audio = Audio::open(status.clone(), check)?;
    status.ready.store(true, Ordering::Relaxed);
    let mut tick = interval(Duration::from_millis(200));
    let mut busy = false;
    let mut muted = false;
    let mut received = 0;
    let mut tools = 0;
    loop {
        tokio::select! {
            packet=audio.input.recv()=>{
                let packet=packet.context("audio input closed")?;
                if !status.muted.load(Ordering::Relaxed) {
                    socket.send(wire(json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":STANDARD.encode(packet)}}}))).await?;
                }
            }
            _=tick.tick()=>{
                ensure!(!status.failed.load(Ordering::Relaxed),"audio stream failed");
                let mute=status.muted.load(Ordering::Relaxed);
                if mute && !muted {socket.send(wire(json!({"realtimeInput":{"audioStreamEnd":true}}))).await?;}
                muted=mute;
                if let Some(update)=background(&mut session,busy,audio.idle()) {
                    socket.send(wire(update)).await?;
                }
            }
            msg=socket.next()=>{
                let Some(event)=incoming(msg.context("Gemini disconnected")??)? else{continue};
                let content=&event["serverContent"];
                if content["interrupted"]==true {audio.clear();busy=false;}
                if let Some(parts)=content["modelTurn"]["parts"].as_array(){
                    busy=true;
                    for part in parts{
                        let blob=&part["inlineData"];
                        if let Some(data)=blob["data"].as_str() && blob["mimeType"].as_str().unwrap_or("").starts_with("audio/pcm"){
                            let pcm=STANDARD.decode(data)?;
                            received+=pcm.len();
                            if !check{audio.play(&pcm)?;}
                        }
                    }
                }
                if let Some(calls)=event["toolCall"]["functionCalls"].as_array(){
                    busy=true;
                    tools+=calls.len();
                    let response=respond(calls,&mut session,&tx).await;
                    if check{eprintln!("Test tools: {}",calls.iter().filter_map(|c|c["name"].as_str()).collect::<Vec<_>>().join(", "));}
                    socket.send(wire(response)).await?;
                }
                if content["turnComplete"]==true {
                    busy=false;
                    if check && received>0 {
                        eprintln!("Gemini returned {} PCM bytes, {} tool calls",received,tools);
                        socket.close(None).await?;
                        ensure!(tools>0,"no tool request received");
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Host;

    #[test]
    fn voice_defers_ui_while_speaking_and_skips_intermediate_frames() -> Result<()> {
        let mut host = Host::new()?;
        let mut session = Session::new(host.frames.subscribe());
        let initial = context(session.get_screen());
        assert_eq!(initial["clientContent"]["turnComplete"], false);
        host.act(&Action::simple(1, "increase"))?;
        assert!(background(&mut session, true, true).is_none());
        host.act(&Action::simple(2, "increase"))?;
        assert!(background(&mut session, false, false).is_none());
        let event = background(&mut session, false, true).unwrap();
        let text = event["clientContent"]["turns"][0]["parts"][0]["text"]
            .as_str()
            .unwrap();
        let diff: Value = serde_json::from_str(text.strip_prefix("UI_CONTEXT ").unwrap())?;
        assert_eq!(
            (diff["from"].as_u64(), diff["rev"].as_u64()),
            (Some(1), Some(3))
        );
        assert_eq!(diff["changes"]["living.temperature"]["+"]["text"], "20 °C");
        assert!(background(&mut session, false, true).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn tool_response_carries_diff_once_and_stale_calls_resync() -> Result<()> {
        let mut host = Host::new()?;
        let mut session = Session::new(host.frames.subscribe());
        session.get_screen();
        let (tx, mut rx) = mpsc::channel::<Command>(1);
        let call = json!({"name":"dispatch","id":"call-1","args":{"rev":1,"intent":"set_target","args":{"celsius":24}}});
        for ok in [true, false] {
            let actions = [call.clone()];
            let (msg, ()) = tokio::join!(respond(&actions, &mut session, &tx), async {
                let cmd = rx.recv().await.unwrap();
                cmd.reply.unwrap().send(host.act(&cmd.action)).unwrap();
            });
            let result = &msg["toolResponse"]["functionResponses"][0];
            assert_eq!(result["id"], "call-1");
            let body = &result["response"];
            assert_eq!(body["ok"], ok);
            if ok {
                assert_eq!(body["ui"]["changes"]["living.target"]["+"]["text"], "24 °C");
            } else {
                assert_eq!(body["error"], "stale revision");
                assert_eq!(body["screen"]["rev"], 2);
            }
            assert!(!session.pending());
        }
        let state = tool("get_ui_state", json!({}), &mut session, &tx).await?;
        let screen = tool("get_screen", json!({}), &mut session, &tx).await?;
        assert_eq!(state["state"]["target_c"], 24);
        assert_eq!(screen["intents"], state["intents"]);
        Ok(())
    }

    #[tokio::test]
    async fn simulated_audio_can_be_interrupted_without_opening_devices() -> Result<()> {
        let mut audio = Audio::open(Arc::default(), true)?;
        let chunk = audio.input.recv().await.unwrap();
        assert_eq!(chunk.len(), 1280);
        audio.play(&chunk)?;
        assert!(!audio.idle());
        audio.clear();
        assert!(audio.idle());
        Ok(())
    }
}
