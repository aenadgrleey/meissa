//! Temporary line-oriented view. Only this adapter knows about slash commands and stdout.
use anyhow::{Context, Result, bail};
use meissa_client::{
    Agent, AgentSettings, Connection, Dialog, Message, MessageKind, MessageStatus, Notice,
    ProviderInfo, Rows,
};
use meissa_interactive::{Change, Intent, ProfileCommand, Registration, Setting, View, happened};
use meissa_sdk::machine::{ProviderError, pauses_provider};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub const HELP: &str = "Commands
/profile NAME openai          independent ChatGPT login via Codex OAuth
/profile NAME claude [EXECUTABLE [CLAUDE_HOME [ANTHROPIC_PROFILE]]]
/profile NAME api-key KEY_NAME  read MEISSA_OPENAI_API_KEY_KEY_NAME
/sign-in NAME                 start interactive sign-in
/sign-out NAME                sign out of this profile
/refresh [NAME]               check one or all profiles
/rename-profile NAME NEW_NAME
/delete-profile NAME          leave agents unbound
/set-profile AGENT PROFILE    default profile for future segments
/model AGENT MODEL|default    default model for future segments
/instructions AGENT [TEXT]    replace or clear default instructions
/use-profile PROFILE          send this segment's history to that profile on next send
/segment-model MODEL|default  change the selected segment's model
/segment-instructions [TEXT]  replace or clear this segment's instructions
/provider NAME openai [ACCOUNT]   ChatGPT WebSocket, default or named account
/agent NAME PROFILE [instructions]
/list                         show providers, agents and dialogs
/new AGENT                    create and select a dialog
/use DIALOG_ID                select an existing dialog
/switch AGENT                 summarize with current agent and share summary
/cancel                       cancel current generation
/retry                        retry a dialog or reconcile uncertain delivery
/resume PROFILE               clear a provider pause. Stopped dialogs need /retry
/history                      show selected dialog
/quit                         disconnect this terminal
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
    profiles: Vec<ProviderInfo>,
    offline: bool,
}

impl PlainTerminal<io::Stdout> {
    pub fn open(has_agents: bool) -> Self {
        if !has_agents {
            println!(
                "No agents. Try /provider personal claude then /agent assistant personal then /new assistant"
            );
        }
        println!("Meissa. /help for commands.");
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
    let model = |name: &str| Setting::Model((name != "default").then(|| name.to_owned()));
    Ok(match args.as_slice() {
        ["/set-profile", agent, name] => {
            Intent::ConfigureAgent(agent.to_string(), Setting::Profile(name.to_string()))
        }
        ["/model", agent, name] => Intent::ConfigureAgent(agent.to_string(), model(name)),
        ["/instructions", agent, text @ ..] => {
            Intent::ConfigureAgent(agent.to_string(), Setting::Instructions(text.join(" ")))
        }
        ["/use-profile", name] => Intent::ConfigureSegment(Setting::Profile(name.to_string())),
        ["/segment-model", name] => Intent::ConfigureSegment(model(name)),
        ["/segment-instructions", text @ ..] => {
            Intent::ConfigureSegment(Setting::Instructions(text.join(" ")))
        }
        ["/profile", name, "openai" | "codex"] => Intent::Register(Registration::Codex {
            name: name.to_string(),
        }),
        ["/profile", name, "api-key", key] => Intent::Register(Registration::OpenAiApiKey {
            name: name.to_string(),
            key_name: key.to_string(),
        }),
        ["/sign-in", name] => Intent::Profile(ProfileCommand::SignIn(name.to_string())),
        ["/sign-out", name] => Intent::Profile(ProfileCommand::SignOut(name.to_string())),
        ["/refresh", names @ ..] if names.len() <= 1 => Intent::Profile(ProfileCommand::Refresh(
            names.first().map(|n| n.to_string()),
        )),
        ["/rename-profile", name, new] => {
            Intent::Profile(ProfileCommand::Rename(name.to_string(), new.to_string()))
        }
        ["/delete-profile", name] => Intent::Profile(ProfileCommand::Delete(name.to_string())),
        ["/provider" | "/profile", name, "claude", rest @ ..] if rest.len() <= 3 => {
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
                anthropic_profile_name: rest.get(2).map(|n| n.to_string()),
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
            profiles: vec![],
            offline: false,
        }
    }

    fn newline(&mut self) -> io::Result<()> {
        if self.printing.take().is_some() {
            writeln!(self.out)?;
        }
        Ok(())
    }

    /// `live` prints only the profiles that changed.
    fn profiles(&mut self, list: Vec<ProviderInfo>, live: bool) -> io::Result<()> {
        if live && self.profiles == list {
            return Ok(());
        }
        self.newline()?;
        if live {
            for old in &self.profiles {
                if !list.iter().any(|p| p.name == old.name) {
                    writeln!(self.out, "Profile {} removed or renamed", old.name)?;
                }
            }
        }
        for p in &list {
            if live && self.profiles.contains(p) {
                continue;
            }
            let state = &p.auth;
            let kind = if p.openai { "OpenAI" } else { "Claude Code" };
            let who = state
                .account
                .as_ref()
                .and_then(|a| a.email.as_deref().or(a.display_name.as_deref()))
                .unwrap_or("");
            writeln!(
                self.out,
                "Profile {} ({kind}) {:?} {} {}{}",
                p.name,
                state.status,
                safe(who),
                safe(state.plan.as_deref().unwrap_or("")),
                if p.refreshing { " checking" } else { "" }
            )?;
            if let Some(at) = state.last_checked_at {
                writeln!(
                    self.out,
                    "  Last checked at {} UTC (Unix seconds)",
                    at / 1000
                )?;
            }
            if let Some(error) = state.last_error {
                writeln!(self.out, "  {error:?}. Showing last known values")?;
            }
            if state.usage_allowed == Some(false) {
                writeln!(self.out, "  Sending stopped by usage limit")?;
            }
            if !state.limits_available {
                writeln!(self.out, "  Quota snapshot unavailable")?;
            }
            for limit in &state.limits {
                let reset = limit
                    .resets_at
                    .map_or_else(|| "unknown".into(), |t| t.to_string());
                writeln!(
                    self.out,
                    "  {} used {}%, reset {}",
                    safe(&limit.name),
                    limit.used_percent,
                    reset
                )?;
            }
            if let Some((error, _)) = &p.paused {
                writeln!(self.out, "  Paused {error:?}")?;
            }
        }
        self.profiles = list;
        self.out.flush()
    }

    fn list(
        &mut self,
        dialogs: Vec<(Dialog, AgentSettings)>,
        agents: Vec<Agent>,
    ) -> io::Result<()> {
        for Agent { name, settings } in agents {
            writeln!(
                self.out,
                "Agent {name} ({}) model {} instructions {:?}",
                settings.profile.as_deref().unwrap_or("[missing]"),
                settings.model.as_deref().unwrap_or("default"),
                settings.instructions
            )?;
        }
        for (dialog, settings) in dialogs {
            writeln!(
                self.out,
                "Dialog {} agent {} profile {} model {} instructions {:?}",
                dialog.id,
                dialog.agent,
                settings.profile.as_deref().unwrap_or("[missing]"),
                settings.model.as_deref().unwrap_or("default"),
                settings.instructions
            )?;
        }
        Ok(())
    }

    fn history(&mut self, messages: Rows<Message>) -> io::Result<()> {
        if !messages.is_complete {
            writeln!(self.out, "... older messages are not loaded ...")?;
        }
        for row in messages.rows.into_iter().filter(happened) {
            let text = safe(row.text.as_deref().unwrap_or_default());
            match (row.kind, row.notice) {
                (MessageKind::Switch, _) => writeln!(
                    self.out,
                    "Agent {} (segment {})",
                    row.agent.unwrap_or_default(),
                    row.segment.unwrap_or_default()
                )?,
                (MessageKind::Message, _) => writeln!(self.out, "You: {text}")?,
                (MessageKind::Answer, _) => writeln!(self.out, "Answer: {text}")?,
                (MessageKind::Notice, None) => {}
                (MessageKind::Notice, Some(notice)) => match notice {
                    Notice::CancelRejected(reason) => writeln!(self.out, "Rejected {reason:?}")?,
                    Notice::CancelFailed(reason) => writeln!(self.out, "Failed {reason:?}")?,
                    Notice::DeliveryUncertain => writeln!(self.out, "Delivery uncertain")?,
                    Notice::SendStopped => writeln!(self.out, "Sending stopped")?,
                    Notice::ProviderFailed {
                        provider, error, ..
                    } => writeln!(self.out, "Provider {provider}: {error:?}")?,
                    Notice::Cancelled => writeln!(self.out, "Cancelled")?,
                },
            }
        }
        Ok(())
    }

    fn draft(&mut self, id: Uuid, text: &str) -> io::Result<()> {
        if self.printing != Some(id) {
            self.newline()?;
            write!(self.out, "[{}] ", &id.to_string()[..8])?;
            self.printing = Some(id);
        }
        write!(self.out, "{}", safe(text))?;
        self.out.flush()
    }

    fn row(&mut self, id: Uuid, row: Message) -> io::Result<()> {
        let short = &id.to_string()[..8];
        self.newline()?;
        if row.kind == MessageKind::Switch {
            return match row.status {
                MessageStatus::Working => writeln!(self.out, "[{short}] Summarizing"),
                _ => writeln!(self.out, "[{short}] Switched"),
            };
        }
        let Some(notice) = row.notice else {
            return Ok(());
        };
        match notice {
            Notice::CancelRejected(reason) => writeln!(self.out, "[{short}] Rejected {reason:?}"),
            Notice::CancelFailed(reason) => writeln!(self.out, "[{short}] Failed {reason:?}"),
            Notice::DeliveryUncertain => writeln!(
                self.out,
                "[{short}] Delivery uncertain. /retry checks history only"
            ),
            Notice::ProviderFailed {
                provider,
                error,
                retry_at,
            } => {
                let action = if matches!(
                    error,
                    ProviderError::UsageLimitReached { .. } | ProviderError::AuthenticationRequired
                ) {
                    "Sending stopped. Check /list and use /retry when ready".into()
                } else if pauses_provider(&error) {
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
                Ok(())
            }
            Notice::SendStopped => writeln!(
                self.out,
                "[{short}] Sending stopped. Check /list and use /retry"
            ),
            Notice::Cancelled => writeln!(self.out, "[{short}] Cancelled"),
        }
    }
}

impl<W: Write> View for PlainTerminal<W> {
    fn render(&mut self, change: Change) -> Result<()> {
        match change {
            Change::Draft { dialog, text } => return Ok(self.draft(dialog, &text)?),
            Change::Row { dialog, row } => return Ok(self.row(dialog, row)?),
            Change::Profiles { list, first: true } => self.profiles = list,
            Change::Profiles { list, .. } => self.profiles(list, true)?,
            Change::Answer {
                dialog,
                text,
                previous,
            } => {
                let suffix = text.strip_prefix(&previous).unwrap_or(&text);
                if self.printing == Some(dialog) {
                    writeln!(self.out, "{}", safe(suffix))?;
                    self.printing = None;
                } else if !suffix.is_empty() {
                    self.newline()?;
                    writeln!(self.out, "[{}] {}", &dialog.to_string()[..8], safe(suffix))?;
                }
            }
            Change::Done => {}
            Change::Connection(now) => {
                // The reason can change while we keep trying.
                let offline = now != Connection::Online;
                if offline != self.offline {
                    self.offline = offline;
                    self.newline()?;
                    match now {
                        Connection::Online => writeln!(self.out, "Connected to Machine again")?,
                        Connection::Offline(reason) => {
                            writeln!(self.out, "{}. Reconnecting", safe(&reason))?
                        }
                    }
                }
            }
            change => {
                self.newline()?;
                match change {
                    Change::Selected(id) => writeln!(self.out, "Dialog {id}")?,
                    Change::ProfileAdded(name) => writeln!(self.out, "Provider {name} added")?,
                    Change::AgentAdded(name) => writeln!(self.out, "Agent {name} added")?,
                    Change::Queued(id) => writeln!(self.out, "Queued {id}")?,
                    Change::SwitchQueued => writeln!(self.out, "Switch queued")?,
                    Change::List {
                        dialogs,
                        agents,
                        profiles,
                    } => {
                        self.profiles(profiles, false)?;
                        self.list(dialogs, agents)?;
                    }
                    Change::History(messages) => self.history(messages)?,
                    Change::Error(err) => eprintln!("{}", safe(&err)),
                    _ => {}
                }
            }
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
    #[test]
    fn notices_never_interrupt_a_streamed_line() -> Result<()> {
        let mut view = PlainTerminal::new(mpsc::channel(1).1, Vec::new());
        let id = Uuid::from_u128(5);
        view.render(Change::Draft {
            dialog: id,
            text: "пр".into(),
        })?;
        view.render(Change::Queued(id))?;
        view.render(Change::Answer {
            dialog: id,
            text: "привет".into(),
            previous: "пр".into(),
        })?;
        assert_eq!(
            String::from_utf8(view.out)?,
            "[00000000] пр\nQueued 00000000-0000-0000-0000-000000000005\n[00000000] ивет\n"
        );
        Ok(())
    }

    #[test]
    fn a_long_outage_is_announced_once() -> Result<()> {
        let mut view = PlainTerminal::new(mpsc::channel(1).1, Vec::new());
        for state in [
            Connection::Online,
            Connection::Offline("Machine disconnected".into()),
            Connection::Offline("Cannot connect".into()),
            Connection::Online,
        ] {
            view.render(Change::Connection(state))?;
        }
        assert_eq!(
            String::from_utf8(view.out)?,
            "Machine disconnected. Reconnecting\nConnected to Machine again\n"
        );
        Ok(())
    }
}
