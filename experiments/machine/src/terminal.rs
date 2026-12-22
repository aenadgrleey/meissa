//! Temporary line-oriented view. Only this adapter knows about slash commands and stdout.
use anyhow::{Context, Result, bail};
use dialog_orchestrator::{Event, ProviderError, pauses_provider};
use meissa_interactive::{Change, Directory, Intent, Registration, State, View};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub const HELP: &str = "Commands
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

fn safe(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

pub struct PlainTerminal<W> {
    lines: mpsc::Receiver<io::Result<String>>,
    out: W,
    printing: Option<Uuid>,
}

impl PlainTerminal<io::Stdout> {
    pub fn open(has_agents: bool) -> Self {
        if !has_agents {
            println!(
                "No agents. Try /provider personal claude then /agent assistant personal then /new assistant"
            );
        }
        println!("Meissa lab. /help for commands.");
        let (tx, lines) = mpsc::channel(64);
        std::thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                if tx.blocking_send(line).is_err() {
                    break;
                }
            }
        });
        Self::new(lines, io::stdout())
    }
}

fn parse(line: &str) -> Result<Intent> {
    let args = line.split_whitespace().collect::<Vec<_>>();
    Ok(match args.as_slice() {
        ["/provider", name, "claude", rest @ ..] if rest.len() <= 2 => {
            let binary = rest.first().copied().unwrap_or("claude").into();
            let home = rest
                .get(1)
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
                .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".claude")))
                .context("HOME missing")?;
            Intent::Register(Registration::Claude {
                name: name.to_string(),
                binary,
                home,
            })
        }
        ["/provider", name, "openai" | "ws", labels @ ..] if labels.len() <= 1 => {
            Intent::Register(Registration::OpenAi {
                name: name.to_string(),
                account: labels.first().map(|s| s.to_string()),
            })
        }
        ["/agent", name, provider, instructions @ ..] => Intent::Register(Registration::Agent {
            name: name.to_string(),
            provider: provider.to_string(),
            instructions: instructions.join(" "),
        }),
        ["/list"] => Intent::List,
        ["/new", agent] => Intent::NewDialog(agent.to_string()),
        ["/switch", agent] => Intent::SwitchAgent(agent.to_string()),
        ["/use", id] => Intent::SelectDialog(id.parse()?),
        ["/history"] => Intent::History,
        ["/cancel"] => Intent::Cancel,
        ["/resume", provider] => Intent::ResumeProvider(provider.to_string()),
        ["/retry"] => Intent::Retry,
        _ if line.starts_with('/') => bail!("Unknown command or arguments. Try /help"),
        _ => Intent::Send(line.to_string()),
    })
}

impl<W: Write> PlainTerminal<W> {
    fn new(lines: mpsc::Receiver<io::Result<String>>, out: W) -> Self {
        Self {
            lines,
            out,
            printing: None,
        }
    }

    fn newline(&mut self) -> io::Result<()> {
        if self.printing.take().is_some() {
            writeln!(self.out)?;
        }
        Ok(())
    }

    fn directory(&mut self, list: Directory) -> io::Result<()> {
        for p in list.providers {
            let name = p.name;
            if let Some((error, until)) = p.paused {
                writeln!(
                    self.out,
                    "Provider {name} paused: {error:?}, resume at {until:?} or /resume {name}"
                )?;
            } else if p.openai {
                writeln!(
                    self.out,
                    "Provider {name} (OpenAI WebSocket, account {})",
                    safe(p.account.as_deref().unwrap_or("[original]"))
                )?;
            } else {
                writeln!(self.out, "Provider {name}")?;
            }
        }
        for (a, p) in list.agents {
            writeln!(self.out, "Agent {a} ({p})")?;
        }
        for (id, s) in list.dialogs {
            writeln!(self.out, "Dialog {id} (started with {})", s.agent)?;
        }
        Ok(())
    }

    fn history(&mut self, items: Vec<Event>) -> io::Result<()> {
        for event in items {
            match event {
                Event::Created(s) | Event::Switch(s) => {
                    writeln!(self.out, "Agent {} (segment {})", s.agent, s.id)?
                }
                Event::Message(_, t) => writeln!(self.out, "You: {}", safe(&t))?,
                Event::Answer { text } => writeln!(self.out, "Answer: {}", safe(&text))?,
                Event::CommandRejected { reason } => writeln!(self.out, "Rejected {reason:?}")?,
                Event::CommandFailed { reason } => writeln!(self.out, "Failed {reason:?}")?,
                Event::DeliveryUncertain { .. } => writeln!(self.out, "Delivery uncertain")?,
                Event::Failed(e) | Event::Uncertain(e) => {
                    writeln!(self.out, "Error: {}", safe(&e))?
                }
                Event::ProviderFailed {
                    provider, error, ..
                } => writeln!(self.out, "Provider {provider}: {error:?}")?,
                Event::Cancelled => writeln!(self.out, "Cancelled")?,
                _ => {}
            }
        }
        Ok(())
    }

    fn event(&mut self, id: Uuid, event: Event) -> io::Result<()> {
        let short = &id.to_string()[..8];
        match event {
            Event::AnswerStarted { .. } => {}
            Event::AnswerDelta { text } => {
                if self.printing != Some(id) {
                    self.newline()?;
                    write!(self.out, "[{short}] ")?;
                    self.printing = Some(id);
                }
                write!(self.out, "{}", safe(&text))?;
                self.out.flush()?;
            }
            event => {
                self.newline()?;
                match event {
                    Event::SummaryStarted { .. } => writeln!(self.out, "[{short}] Summarizing")?,
                    Event::SummaryFinished { .. } | Event::Switched => {
                        writeln!(self.out, "[{short}] Switched")?
                    }
                    Event::CommandRejected { reason } => {
                        writeln!(self.out, "[{short}] Rejected {reason:?}")?
                    }
                    Event::CommandFailed { reason } => {
                        writeln!(self.out, "[{short}] Failed {reason:?}")?
                    }
                    Event::DeliveryUncertain { .. } => writeln!(
                        self.out,
                        "[{short}] Delivery uncertain. /retry checks history only"
                    )?,
                    Event::Failed(e) | Event::Uncertain(e) => {
                        writeln!(self.out, "[{short}] {}", safe(&e))?
                    }
                    Event::ProviderFailed {
                        provider,
                        error,
                        retry_at,
                    } => {
                        let action = if pauses_provider(&error) {
                            format!("Provider paused. /resume {provider} resumes all its queues")
                        } else if matches!(error, ProviderError::DeliveryUnknown) {
                            "Delivery uncertain. /retry checks history only".into()
                        } else {
                            "Dialog paused. /retry retries pending messages".into()
                        };
                        writeln!(self.out, "[{short}] {provider}: {error:?}. {action}")?;
                        if let Some(at) = retry_at {
                            writeln!(self.out, "Automatic resume at Unix time {at}")?;
                        }
                    }
                    Event::ResumeProvider(name) => writeln!(self.out, "Provider {name} resumed")?,
                    Event::Cancelled => writeln!(self.out, "[{short}] Cancelled")?,
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

impl<W: Write> View for PlainTerminal<W> {
    fn render(&mut self, _state: &State, change: Change) -> Result<()> {
        if let Change::Event(e) = change {
            return Ok(self.event(e.dialog, e.event)?);
        }
        if let Change::Answer {
            dialog,
            text,
            previous,
        } = change
        {
            let suffix = text.strip_prefix(&previous).unwrap_or(&text);
            if self.printing == Some(dialog) {
                writeln!(self.out, "{}", safe(suffix))?;
                self.printing = None;
            } else if !suffix.is_empty() {
                self.newline()?;
                writeln!(self.out, "[{}] {}", &dialog.to_string()[..8], safe(suffix))?;
            }
            return Ok(());
        }
        self.newline()?;
        match change {
            Change::Selected(id) => writeln!(self.out, "Dialog {id}")?,
            Change::ProviderAdded(name) => writeln!(self.out, "Provider {name} added")?,
            Change::AgentAdded(name) => writeln!(self.out, "Agent {name} added")?,
            Change::Directory(list) => self.directory(list)?,
            Change::History(items) => self.history(items)?,
            Change::Queued(n) => writeln!(self.out, "Queued {n}")?,
            Change::SwitchQueued => writeln!(self.out, "Switch queued")?,
            Change::Error(err) => eprintln!("{}", safe(&err)),
            Change::Submitted | Change::Event(_) | Change::Answer { .. } => {}
        }
        Ok(())
    }

    async fn next_intent(&mut self) -> Result<Option<Intent>> {
        while let Some(line) = self.lines.recv().await {
            match line?.trim() {
                "" => continue,
                "/quit" | "/exit" => return Ok(None),
                "/help" => {
                    self.newline()?;
                    writeln!(self.out, "{HELP}")?;
                }
                line => match parse(line) {
                    Ok(intent) => return Ok(Some(intent)),
                    Err(error) => {
                        self.newline()?;
                        eprintln!("{}", safe(&error.to_string()));
                    }
                },
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::LocalClient;
    use dialog_orchestrator::{DialogOrchestrator, DialogStore};
    use meissa_interactive::InteractiveApp;
    use provider_tests::ClaudeServer;
    use std::time::Duration;
    use tokio::time::timeout;
    use tokio_util::sync::CancellationToken;

    struct Capture(mpsc::UnboundedSender<Vec<u8>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .send(buf.to_vec())
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct Window {
        input: mpsc::Sender<io::Result<String>>,
        output: mpsc::UnboundedReceiver<Vec<u8>>,
        transcript: Vec<u8>,
    }

    impl Window {
        fn connect(
            store: &DialogStore,
        ) -> (Self, InteractiveApp<LocalClient, PlainTerminal<Capture>>) {
            let (input, lines) = mpsc::channel(16);
            let (tx, output) = mpsc::unbounded_channel();
            let terminal = PlainTerminal::new(lines, Capture(tx));
            (
                Self {
                    input,
                    output,
                    transcript: vec![],
                },
                InteractiveApp::new(LocalClient::new(store.clone()), terminal),
            )
        }
        async fn send(&self, text: &str) -> Result<()> {
            self.input.send(Ok(text.into())).await?;
            Ok(())
        }
        async fn until(&mut self, text: &str) -> Result<()> {
            while !self.transcript.ends_with(text.as_bytes()) {
                self.transcript
                    .extend(self.output.recv().await.context("Terminal closed")?);
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn two_terminals_share_work_but_disconnect_independently() -> Result<()> {
        let server = ClaudeServer::start().await?;
        let store = DialogStore::open(&server.path().join("lab.db"))?;
        let (mut a, mut first) = Window::connect(&store);
        let (mut b, mut second) = Window::connect(&store);
        first.dispatch(parse(&format!(
            "/provider local claude {} {}/profile",
            PathBuf::from(server.launcher()).display(),
            server.path().display()
        ))?)?;
        first.dispatch(parse("/agent writer local")?)?;
        first.dispatch(parse("/new writer")?)?;
        let dialog = first.state().selected.unwrap();
        assert_eq!(second.state().selected, None);
        second.dispatch(parse(&format!("/use {dialog}"))?)?;

        let stop = CancellationToken::new();
        let host = tokio::spawn(DialogOrchestrator::new(store.clone()).run(stop.clone()));
        let first_task = tokio::spawn(async move { first.run().await });
        let second_task = tokio::spawn(async move { second.run().await });
        timeout(Duration::from_secs(20), async {
            a.send("survive").await?;
            a.until("пр").await?;
            b.until("пр").await?;
            a.send("/quit").await?;
            first_task.await??;
            assert!(!host.is_finished());
            server.release();
            b.until("привет\n").await?;
            b.send("/quit").await?;
            second_task.await??;
            assert_eq!(
                String::from_utf8(b.transcript)?.matches("привет").count(),
                1
            );
            stop.cancel();
            host.await??;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        let (mut c, mut fresh) = Window::connect(&store);
        c.send(&format!("/use {dialog}")).await?;
        c.send("/history").await?;
        c.send("/quit").await?;
        fresh.run().await?;
        c.until("Answer: привет\n").await?;
        assert_eq!(server.prompts(), ["survive"]);
        assert_eq!(
            store
                .since(0)?
                .iter()
                .filter(|r| matches!(r.envelope.event, Event::Answer { .. }))
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn notices_never_interrupt_a_streamed_line() -> Result<()> {
        let mut view = PlainTerminal::new(mpsc::channel(1).1, Vec::new());
        let id = Uuid::from_u128(5);
        let state = State::default();
        view.event(
            id,
            Event::AnswerDelta {
                text: "пр".into()
            },
        )?;
        view.render(&state, Change::Queued(7))?;
        view.render(
            &state,
            Change::Answer {
                dialog: id,
                text: "привет".into(),
                previous: "пр".into(),
            },
        )?;
        assert_eq!(
            String::from_utf8(view.out)?,
            "[00000000] пр\nQueued 7\n[00000000] ивет\n"
        );
        Ok(())
    }
}
