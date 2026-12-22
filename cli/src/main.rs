mod headless;
mod host;
mod session;
mod terminal;

use anyhow::{Context, Result, bail};
use meissa_core::MeissaClient;
use meissa_interactive::InteractiveApp;
use std::path::PathBuf;

const HELP: &str = "Usage: meissa [--machine | --tui | --oneshot | --keep-alive]
  --machine      Start the local Machine on ~/.meissa/default.sock
  --tui          Connect an interactive terminal (default)
  --oneshot      Stream one JSON request's result and handle optional exec approvals
  --keep-alive   Read JSON lines until EOF and finish outstanding requests

JSON: {\"id\":\"1\",\"agent\":\"writer\",\"text\":\"Hello\"}
Use dialog instead of agent for an existing dialog. Type /help in the terminal.";

#[tokio::main]
async fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let mode = match args.as_slice() {
        [] => "--tui",
        [arg] if matches!(arg.as_str(), "-h" | "--help") => {
            println!("{HELP}");
            return Ok(());
        }
        [arg]
            if matches!(
                arg.as_str(),
                "--machine" | "--tui" | "--oneshot" | "--keep-alive"
            ) =>
        {
            arg
        }
        _ => bail!("Expected one mode. {HELP}"),
    };
    let root = PathBuf::from(std::env::var_os("HOME").context("HOME missing")?).join(".meissa");
    let path = root.join("default.sock");
    if mode == "--machine" {
        return host::run(&root, &path).await;
    }
    let client = MeissaClient::connect(&path).await?;
    if mode == "--tui" {
        let view = terminal::PlainTerminal::open(client.has_agents);
        let mut app = InteractiveApp::new(client, view);
        tokio::select! {
            result = app.run() => result,
            signal = tokio::signal::ctrl_c() => Ok(signal?),
        }
    } else {
        headless::run(client, mode == "--oneshot").await
    }
}
