mod headless;
mod host;
mod terminal;

use anyhow::{Context, Result, bail};
use meissa_client::{Channel, MeissaClient};
use meissa_interactive::InteractiveApp;
use meissa_sdk::machine::{self, Client as MachineClient, Machine, Projection};
use std::{io::IsTerminal, path::PathBuf};

const HELP: &str = "Usage: meissa [--local] [--tui]
       meissa machine serve
       meissa machine describe | meissa machine <group> describe
       meissa machine [--local] <get VIEW | watch VIEW | --oneshot | --keep-alive>

Machine clients use ~/.meissa/default.sock unless --local is set.
  describe       Print the SDK catalog offline, optionally for one group
  serve          Start the local Machine (also meissa --machine)
  get <view>     Print one JSON snapshot of a projection
  watch <view>   Stream the initial snapshot and changes as JSON Lines
  --local        Embed Machine in this process without opening a socket
  --tui          Connect an interactive terminal (default)
  --oneshot      Stream one JSON request's result and handle optional exec approvals
  --keep-alive   Read JSON lines until EOF and finish outstanding requests

JSON: {\"id\":\"1\",\"agent\":\"writer\",\"text\":\"Hello\"}
Control: {\"id\":\"2\",\"call\":\"directory.get\"}
Use dialog instead of agent for an existing dialog. Type /help in the terminal.";

enum Mode {
    Terminal,
    Headless { once: bool },
    Projection { view: Projection, watch: bool },
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let (scoped, args) = match args.as_slice() {
        [scope, rest @ ..] if scope == "machine" => (true, rest),
        args => (false, args),
    };
    let local = args.first().is_some_and(|s| s == "--local");
    let mode = match &args[usize::from(local)..] {
        [arg] if arg == "describe" => {
            println!("{}", machine::describe());
            return Ok(());
        }
        [group, arg] if arg == "describe" || group == "describe" => {
            let group = if group == "describe" { arg } else { group };
            let catalog = machine::describe_group(group)?;
            if std::io::stdout().is_terminal() {
                println!("{catalog:#}");
            } else {
                println!("{catalog}");
            }
            return Ok(());
        }
        [op, view] if matches!(op.as_str(), "get" | "watch") => Mode::Projection {
            view: serde_json::from_value(serde_json::Value::String(view.clone()))?,
            watch: op == "watch",
        },
        [] if !scoped => Mode::Terminal,
        [] => {
            println!("{HELP}");
            return Ok(());
        }
        [arg] if matches!(arg.as_str(), "-h" | "--help") => {
            println!("{HELP}");
            return Ok(());
        }
        [arg] if !local && ((!scoped && arg == "--machine") || (scoped && arg == "serve")) => {
            let root = data_root()?;
            return host::run(&root, &root.join("default.sock")).await;
        }
        [arg] if !scoped && arg == "--tui" => Mode::Terminal,
        [arg] if matches!(arg.as_str(), "--oneshot" | "--keep-alive") => Mode::Headless {
            once: arg == "--oneshot",
        },
        _ => bail!("Expected one mode. {HELP}"),
    };
    let root = data_root()?;
    if local {
        let _lock = host::lock(&root)?;
        let mut machine = Machine::open(&root.join("meissa.db"))?;
        let client = machine.client().await?;
        let result = tokio::select! {
            result = run(Channel::Embedded(client), mode) => result,
            done = machine.wait() => return done,
        };
        machine.shutdown().await?;
        return result;
    }
    run(Channel::Socket(root.join("default.sock")), mode).await
}

fn data_root() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").context("HOME missing")?).join(".meissa"))
}

async fn run(channel: Channel, mode: Mode) -> Result<()> {
    match mode {
        Mode::Projection { view, watch } => {
            headless::projection(connect(channel).await?, view, watch).await
        }
        Mode::Headless { once } => headless::run(connect(channel).await?, once).await,
        Mode::Terminal => {
            let client = MeissaClient::open(channel).await?;
            let agents = client.storage.agents().get().await?;
            let view = terminal::PlainTerminal::open(!agents.rows.is_empty());
            let mut app = InteractiveApp::new(client, view);
            tokio::select! {
                result = app.run() => result,
                signal = tokio::signal::ctrl_c() => Ok(signal?),
            }
        }
    }
}

/// Programs follow events over a raw connection.
async fn connect(channel: Channel) -> Result<MachineClient> {
    match channel {
        Channel::Socket(path) => MachineClient::connect(&path).await,
        Channel::Embedded(client) => Ok(client),
    }
}
