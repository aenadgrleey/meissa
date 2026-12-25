use anyhow::{Context, Result, bail};
use remote_control_spike::{
    CallError,
    exec::{Decision, Exec, Report, Saved, Status},
    machine,
    schedule::{Agent, Scheduler},
    sdk::{Incoming, Meissa},
    socket_path,
    window::{Action, Event, State, reduce},
};
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::{AsyncBufReadExt, BufReader};

const HELP: &str = "Usage:
  meissa-spike serve                          Start the stand-in Machine
  meissa-spike window NAME                    Open a window, for example phone or laptop
  meissa-spike remotes                        List open windows
  meissa-spike machine describe
  meissa-spike machine call METHOD [JSON]
  meissa-spike remote NAME describe
  meissa-spike remote NAME call METHOD [JSON]
  meissa-spike mcp NAME on|off|login|changed|lost
                                              Set a stand-in MCP server: calendar, mail or odd
  meissa-spike types NAME                     Print the TypeScript API for a request from a window
  meissa-spike exec NAME FILE [TIMEOUT_MS]    Check and run a program. FILE can be -
  meissa-spike resume STATE approve|deny      Continue a program paused for approval
  meissa-spike job approve NAME FILE EVERY_SECONDS ACCESS...
  meissa-spike job run NAME                   Run an approved job now
  meissa-spike job accept NAME                Approve the fix an agent proposed
  meissa-spike job list
  meissa-spike cron                           Run approved jobs when they are due

NAME is a window name (phone) or one exact window (phone#1).";

const WINDOW_HELP: &str = "Type text to replace the draft. Commands:
  /off METHOD | /on METHOD   remove or restore an action
  /hold | /release           keep incoming calls waiting, then run them
  /press METHOD [JSON]       press a button of this window
  /machine METHOD [JSON]     call Machine from this window
  Ctrl+C                     close the window";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = match run(&args).await {
        Ok(()) => 0,
        Err(err) => {
            match err.downcast_ref::<CallError>() {
                Some(err) => eprintln!("{}", json!({ "error": err })),
                None => eprintln!("{err:#}"),
            }
            1
        }
    };
    // A blocked stdin read would otherwise keep a disconnected window alive.
    std::process::exit(code);
}

async fn run(args: &[&str]) -> Result<()> {
    let path = socket_path();
    let output = match args {
        ["serve"] => {
            let listener = machine::bind(&path).await?;
            println!("Spike Machine is listening at {}", path.display());
            return machine::serve(listener).await;
        }
        ["window", name] => return window(&path, name).await,
        ["remotes"] => {
            let meissa = Meissa::connect(&path).await?;
            meissa.machine().call("remotes.list", json!({})).await?
        }
        ["machine", "describe"] => Meissa::connect(&path).await?.machine().describe().await?,
        ["machine", "call", method, rest @ ..] => {
            let args = json_args(rest)?;
            let meissa = Meissa::connect(&path).await?;
            meissa.machine().call(method, args).await?
        }
        ["remote", name, "describe"] => {
            let meissa = Meissa::connect(&path).await?;
            meissa.remote(name).await?.describe().await?
        }
        ["remote", name, "call", method, rest @ ..] => {
            let args = json_args(rest)?;
            let meissa = Meissa::connect(&path).await?;
            meissa.remote(name).await?.call(method, args).await?
        }
        ["mcp", server, state] => {
            let args = json!({ "server": server, "state": state });
            Meissa::connect(&path)
                .await?
                .machine()
                .call("mcp.connect", args)
                .await?
        }
        ["types", name] => {
            print!("{}", exec(&path, name).await?.declarations()?);
            return Ok(());
        }
        ["exec", name, file, rest @ ..] => {
            let timeout = match rest {
                [] => 10_000,
                [ms] => ms
                    .parse()
                    .ok()
                    .filter(|ms| *ms > 0)
                    .context("Invalid timeout")?,
                _ => bail!("{HELP}"),
            };
            let source = match *file {
                "-" => std::io::read_to_string(std::io::stdin())?,
                file => std::fs::read_to_string(file).with_context(|| file.to_owned())?,
            };
            return finish(exec(&path, name).await?.run(&source, timeout).await?);
        }
        ["resume", file, answer @ ("approve" | "deny")] => {
            let saved: (String, Saved) = serde_json::from_slice(&std::fs::read(file)?)?;
            let decision = match *answer {
                "approve" => Decision::Approved,
                _ => Decision::Denied {
                    reason: "The user said no".into(),
                },
            };
            let meissa = Meissa::connect(&path).await?;
            // Claim the file first. A crash later must not run the rest twice.
            let taken = Path::new(file).with_extension("taken");
            std::fs::rename(file, &taken)?;
            let report = match Exec::resume(&meissa, saved.1, &saved.0, decision).await {
                Ok(report) => report,
                Err(err) => {
                    // Nothing ran, so the decision can be given again.
                    std::fs::rename(&taken, file)?;
                    return Err(err);
                }
            };
            std::fs::remove_file(taken)?;
            return finish(report);
        }
        ["job", "approve", name, file, every, access @ ..] => {
            let source = std::fs::read_to_string(file).with_context(|| file.to_string())?;
            let access = access.iter().map(ToString::to_string).collect();
            let jobs = scheduler()?;
            jobs.approve(name, &source, access, every.parse()?, now())?;
            json!({ "approved": name, "file": jobs.file(name) })
        }
        ["job", "accept", name] => {
            scheduler()?.accept(name, now())?;
            json!({ "approved": name })
        }
        ["job", "run", name] => {
            let meissa = Meissa::connect(&path).await?;
            json!(scheduler()?.run(&meissa, name, now()).await?)
        }
        ["job", "list"] => scheduler()?.list(),
        ["cron"] => return cron(&path).await,
        [] | ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            return Ok(());
        }
        _ => bail!("{HELP}"),
    };
    println!("{output:#}");
    Ok(())
}

fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |time| time.as_secs())
}

fn scheduler() -> Result<Arc<Scheduler>> {
    let dir = std::env::var_os("MEISSA_SPIKE_PROGRAMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| socket_path().with_extension("programs"));
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::File::create(dir.join("lock"))?;
    lock.try_lock()
        .context("Another command is using these jobs. Stop cron first")?;
    // Held until this process ends.
    std::mem::forget(lock);
    let agent = std::env::var("MEISSA_SPIKE_AGENT")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/examples/agent.sh").into());
    Scheduler::open(
        &dir,
        Agent {
            argv: vec![agent],
            per_day: 5,
        },
    )
}

async fn cron(path: &Path) -> Result<()> {
    let meissa = Meissa::connect(path).await?;
    let jobs = scheduler()?;
    println!("Waiting for due jobs");
    loop {
        for name in jobs.due(now())? {
            let (jobs, meissa) = (jobs.clone(), meissa.clone());
            tokio::spawn(async move {
                match jobs.run(&meissa, &name, now()).await {
                    Ok(outcome) => println!("{name}: {}", json!(outcome)),
                    Err(err) => println!("{name}: {err:#}"),
                }
            });
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// A paused program is written next to the socket, readable only by this user.
fn finish(report: Report) -> Result<()> {
    let mut output = json!(report);
    if let (Status::Paused { approval, .. }, Some(saved)) = (&report.status, &report.saved) {
        let file = socket_path().with_extension(format!("{}.json", approval.replace(':', "-")));
        let mut options = std::fs::OpenOptions::new();
        let mut state = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?;
        state.write_all(&serde_json::to_vec(&(approval, saved))?)?;
        output["file"] = json!(file);
    }
    println!("{output:#}");
    match report.status {
        Status::Completed { .. } | Status::Paused { .. } => Ok(()),
        _ => std::process::exit(1),
    }
}

async fn exec(path: &Path, origin: &str) -> Result<Exec> {
    let exec = Exec::new(&Meissa::connect(path).await?, origin).await?;
    for reason in &exec.skipped {
        eprintln!("Skipped {reason}");
    }
    Ok(exec)
}

fn json_args(args: &[&str]) -> Result<Value> {
    match args {
        [] => Ok(json!({})),
        [text] => serde_json::from_str(text).context("Arguments must be one JSON object"),
        _ => bail!("Quote the JSON arguments as one value"),
    }
}

async fn window(path: &Path, name: &str) -> Result<()> {
    let mut state = State::new(name);
    let (meissa, id, mut calls) = Meissa::open_window(path, name, state.catalog()).await?;
    let machine = meissa.machine();
    println!("{WINDOW_HELP}\n");
    show(&id, &state);
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut held: Option<Vec<Incoming>> = None;
    loop {
        tokio::select! {
            call = calls.recv() => {
                let call = call.context("Machine disconnected")?;
                match &mut held {
                    Some(held) => {
                        println!("  holding {}", call.method);
                        held.push(call);
                    }
                    None => answer(&mut state, call),
                }
            }
            line = input.next_line() => {
                let Some(line) = line? else { return Ok(()) };
                machine.call("remotes.focus", json!({})).await?;
                let words: Vec<&str> = line.trim().splitn(3, ' ').collect();
                let event = match words.as_slice() {
                    [""] => None,
                    [op @ ("/on" | "/off"), method] => Some(Event::Available {
                        method: method.to_string(),
                        on: *op == "/on",
                    }),
                    ["/hold"] => {
                        held.get_or_insert_default();
                        println!("  holding incoming calls");
                        None
                    }
                    ["/release"] => {
                        for call in held.take().unwrap_or_default() {
                            answer(&mut state, call);
                        }
                        None
                    }
                    ["/press", method, rest @ ..] => {
                        let action = json_args(rest)
                            .and_then(|args| Ok(Action::parse(method, args)?));
                        action
                            .map_err(|err| println!("  {err:#}"))
                            .ok()
                            .map(Event::Action)
                    }
                    ["/machine", method, rest @ ..] => {
                        let result = match json_args(rest) {
                            Ok(args) => machine.call(method, args).await.map_err(Into::into),
                            Err(err) => Err(err),
                        };
                        match result {
                            Ok(value) => println!("{value:#}"),
                            Err(err) => println!("  {err}"),
                        }
                        None
                    }
                    [command, ..] if command.starts_with('/') => {
                        println!("{WINDOW_HELP}");
                        None
                    }
                    _ => Some(Event::Typed(line)),
                };
                if let Some(event) = event {
                    let before = state.catalog();
                    match reduce(&state, event) {
                        Ok(next) => state = next,
                        Err(err) => println!("  refused: {err}"),
                    }
                    let actions = state.catalog();
                    if actions != before {
                        let args = json!({ "actions": actions });
                        machine.call("remotes.set_actions", args).await?;
                    }
                }
            }
        }
        show(&id, &state);
    }
}

fn answer(state: &mut State, call: Incoming) {
    let args = call.args.clone();
    let result = match call.method.as_str() {
        // Reading changes nothing, so it does not go through `reduce`.
        "state" => Ok(json!(state.shared())),
        method => Action::parse(method, args)
            .and_then(|action| reduce(state, Event::Action(action)))
            .map(|next| {
                *state = next;
                Value::Null
            }),
    };
    match &result {
        Ok(_) => println!("  ran {}", call.method),
        Err(err) => println!("  refused {}: {err}", call.method),
    }
    call.reply(result);
}

fn show(id: &str, state: &State) {
    let actions: Vec<_> = state.catalog().into_iter().map(|a| a.method).collect();
    let draft = &state.shared().draft;
    println!(
        "[{id}] draft {:?} rev {} | {}",
        draft.text,
        draft.rev,
        actions.join(", ")
    );
}
