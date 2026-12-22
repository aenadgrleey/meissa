use anyhow::{Context, Result, bail, ensure};
use dialog_orchestrator::{
    AgentRegistry, DialogOrchestrator, DialogStore, Event, ProviderAvailability, ProviderConfig,
    ProviderError, ProviderRegistry, Segment, pauses_provider,
};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    path::PathBuf,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const HELP: &str = "Commands
/provider NAME claude [EXECUTABLE [CLAUDE_HOME]]
/provider NAME openai [ACCOUNT]   ChatGPT WebSocket, default or named account
/agent NAME PROVIDER [instructions]
/list                         show providers, agents and dialogs
/new AGENT                    create and select a dialog
/use DIALOG_ID                select an existing dialog
/switch AGENT                 summarize with current agent and share summary
/cancel                       cancel current generation
/retry                        retry a dialog or reconcile uncertain delivery
/resume PROVIDER              resume all queues paused on this provider
/history                      show selected dialog
/quit                         drain work and exit
Plain text queues a message. Live requests consume provider usage.";

struct Cli {
    store: DialogStore,
    agents: AgentRegistry,
    providers: ProviderRegistry,
    current: Option<Uuid>,
}

fn safe(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}
impl Cli {
    fn selected(&self) -> Result<Uuid> {
        self.current.context("Select a dialog with /new or /use")
    }
    fn command(&mut self, line: &str) -> Result<bool> {
        let line = line.trim();
        let args = line.split_whitespace().collect::<Vec<_>>();
        match args.as_slice() {
            [] => {}
            ["/help"] => println!("{HELP}"),
            ["/quit" | "/exit"] => return Ok(false),
            ["/provider", name, "claude", rest @ ..] if rest.len() <= 2 => {
                let binary = rest.first().copied().unwrap_or("claude").into();
                let home = match rest.get(1) {
                    Some(dir) => PathBuf::from(dir),
                    None => std::env::var_os("CLAUDE_CONFIG_DIR")
                        .map(PathBuf::from)
                        .unwrap_or(
                            PathBuf::from(std::env::var_os("HOME").context("HOME missing")?)
                                .join(".claude"),
                        ),
                };
                self.providers
                    .add(name, ProviderConfig::Claude { binary, home })?;
                println!("Provider {name} added");
            }
            ["/provider", name, "openai" | "ws", labels @ ..] if labels.len() <= 1 => {
                let account = labels.first().map(|s| s.to_string());
                self.providers
                    .add(name, ProviderConfig::OpenAi { account })?;
                println!("Provider {name} added");
            }
            ["/agent", name, provider, instructions @ ..] => {
                self.providers.get(provider)?;
                self.agents.add(name, provider, &instructions.join(" "))?;
                println!("Agent {name} added");
            }
            ["/list"] => {
                let mut availability = ProviderAvailability::default();
                for record in self.store.since(0)? {
                    availability.apply(&record.envelope.event);
                }
                for p in self.providers.list()? {
                    match availability.get(&p) {
                        Some((error, until)) => println!(
                            "Provider {p} paused: {error:?}, resume at {until:?} or /resume {p}"
                        ),
                        None => {
                            if let ProviderConfig::OpenAi { account } = self.providers.get(&p)? {
                                println!(
                                    "Provider {p} (OpenAI WebSocket, account {})",
                                    account.as_deref().unwrap_or("[original]")
                                )
                            } else {
                                println!("Provider {p}")
                            }
                        }
                    }
                }
                for (a, p) in self.agents.list()? {
                    println!("Agent {a} ({p})")
                }
                for record in self.store.since(0)? {
                    if let Event::Created(s) = record.envelope.event {
                        println!(
                            "Dialog {} (started with {})",
                            record.envelope.dialog, s.agent
                        )
                    }
                }
            }
            [cmd @ ("/new" | "/switch"), agent] => {
                self.agents.get(agent)?;
                let segment = Segment {
                    id: Uuid::new_v4(),
                    agent: agent.to_string(),
                };
                if *cmd == "/new" {
                    let id = Uuid::new_v4();
                    self.store.append(id, Event::Created(segment))?;
                    self.current = Some(id);
                    println!("Dialog {id}");
                } else {
                    self.store
                        .append(self.selected()?, Event::Switch(segment))?;
                    println!("Switch queued");
                }
            }
            ["/use", id] => {
                let id = id.parse()?;
                ensure!(
                    self.store.since(0)?.iter().any(|r| r.envelope.dialog == id),
                    "Unknown dialog"
                );
                self.current = Some(id);
                println!("Dialog {id}");
            }
            ["/history"] => {
                let id = self.selected()?;
                for record in self
                    .store
                    .since(0)?
                    .into_iter()
                    .filter(|r| r.envelope.dialog == id)
                {
                    match record.envelope.event {
                        Event::Created(s) | Event::Switch(s) => {
                            println!("Agent {} (segment {})", s.agent, s.id)
                        }
                        Event::Message(_, t) => println!("You: {}", safe(&t)),
                        Event::Answer { text, .. } => println!("Answer: {}", safe(&text)),
                        Event::CommandRejected { reason } => println!("Rejected {reason:?}"),
                        Event::CommandFailed { reason } => println!("Failed {reason:?}"),
                        Event::DeliveryUncertain { .. } => println!("Delivery uncertain"),
                        Event::Failed(e) | Event::Uncertain(e) => println!("Error: {}", safe(&e)),
                        Event::ProviderFailed {
                            provider, error, ..
                        } => println!("Provider {provider}: {error:?}"),
                        Event::Cancelled => println!("Cancelled"),
                        _ => {}
                    }
                }
            }
            ["/cancel"] => {
                self.store.append(self.selected()?, Event::Cancel)?;
            }
            ["/resume", provider] => {
                self.providers.get(provider)?;
                self.store
                    .append(Uuid::nil(), Event::ResumeProvider(provider.to_string()))?;
            }
            ["/retry"] => {
                self.store.append(self.selected()?, Event::Retry)?;
            }
            _ if line.starts_with('/') => bail!("Unknown command or arguments. Try /help"),
            _ => {
                let n = self.store.append(
                    self.selected()?,
                    Event::Message(Uuid::new_v4(), line.into()),
                )?;
                println!("Queued {n}");
            }
        }
        Ok(true)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().context("Usage: meissa-lab DATABASE | --help")?;
    if path == "--help" {
        println!("{HELP}");
        return Ok(());
    }
    ensure!(args.next().is_none(), "Expected one database path");
    let store = DialogStore::open(&PathBuf::from(path))?;
    let agents = AgentRegistry::open(store.clone());
    let providers = ProviderRegistry::open(store.clone());
    if agents.list()?.is_empty() {
        println!(
            "No agents. Try /provider personal claude then /agent assistant personal then /new assistant"
        );
    }
    println!("Meissa lab. /help for commands.");
    let mut changes = store.subscribe();
    let mut seen = *changes.borrow_and_update();
    let mut live = store.live();
    let mut streamed = HashMap::<Uuid, String>::new();
    let mut cli = Cli {
        store: store.clone(),
        agents,
        providers,
        current: None,
    };
    let orchestrator = DialogOrchestrator::new(store.clone());
    let shutdown = CancellationToken::new();
    let mut task = tokio::spawn(orchestrator.run(shutdown.clone()));
    let (tx, mut input) = tokio::sync::mpsc::channel(64);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let mut finished = false;
    let mut printing = None;
    let mut answering = HashMap::<Uuid, Uuid>::new();
    loop {
        for r in store.since(seen)? {
            seen = r.seq;
            let r = r.envelope;
            let id = r.dialog;
            let short = &id.to_string()[..8];
            if matches!(
                r.event,
                Event::Answer { .. }
                    | Event::Cancelled
                    | Event::Failed(_)
                    | Event::ProviderFailed { .. }
            ) {
                answering.remove(&id);
            }
            match r.event {
                Event::AnswerStarted { .. } => {
                    answering.insert(id, r.id);
                }
                Event::SummaryStarted { .. } => println!("[{short}] Summarizing"),
                Event::SummaryFinished { .. } | Event::Switched => println!("[{short}] Switched"),
                Event::Answer { text, .. } => {
                    let shown = streamed.remove(&id).unwrap_or_default();
                    let tail = text.strip_prefix(&shown).unwrap_or(&text);
                    if printing == Some(id) {
                        println!("{}", safe(tail));
                    } else if !tail.is_empty() {
                        println!("[{short}] {}", safe(tail));
                    }
                    printing = None;
                }
                Event::CommandRejected { reason } => println!("[{short}] Rejected {reason:?}"),
                Event::CommandFailed { reason } => println!("[{short}] Failed {reason:?}"),
                Event::DeliveryUncertain { .. } => {
                    streamed.remove(&id);
                    println!("[{short}] Delivery uncertain. /retry checks history only");
                }
                Event::Failed(e) | Event::Uncertain(e) => {
                    streamed.remove(&id);
                    println!("\n[{short}] {}", safe(&e));
                }
                Event::ProviderFailed {
                    provider,
                    error,
                    retry_at,
                } => {
                    streamed.remove(&id);
                    printing = None;
                    let action = if pauses_provider(&error) {
                        format!("Provider paused. /resume {provider} resumes all its queues")
                    } else if matches!(error, ProviderError::DeliveryUnknown) {
                        "Delivery uncertain. /retry checks history only".into()
                    } else {
                        "Dialog paused. /retry retries pending messages".into()
                    };
                    println!("\n[{short}] {provider}: {error:?}. {action}");
                    if let Some(at) = retry_at {
                        println!("Automatic resume at Unix time {at}");
                    }
                }
                Event::ResumeProvider(name) => println!("Provider {name} resumed"),
                Event::Cancelled => {
                    streamed.remove(&id);
                    println!("\n[{short}] Cancelled");
                }
                _ => {}
            }
        }
        if finished {
            break;
        }
        tokio::select! {
            result=&mut task=>{result??;finished=true;}
            result=changes.changed()=>result?,
            update = live.recv() => if let Ok(update) = update {
                let id = update.dialog;
                let Event::AnswerDelta {text} = update.event else {continue};
                // Never print a late fragment after its generation has finished.
                if !answering.get(&id).is_some_and(|start| Some(*start) == update.caused_by) {continue}
                if printing != Some(id) {
                    print!("\n[{}] ", &id.to_string()[..8]);
                    printing = Some(id);
                }
                print!("{}",safe(&text));
                io::stdout().flush()?;
                streamed.entry(id).or_default().push_str(&text);
            },
            line=input.recv(),if !shutdown.is_cancelled()=>match line.transpose()?{
                Some(line)=>match cli.command(&line){
                    Ok(true)=>{},Ok(false)=>shutdown.cancel(),Err(e)=>eprintln!("{}",safe(&e.to_string()))
                }
                None=>shutdown.cancel()
            },
            _=tokio::signal::ctrl_c()=>{if let Some(id)=cli.current{store.append(id,Event::Cancel)?;}shutdown.cancel();}
        }
    }
    Ok(())
}
