mod client;
mod terminal;

use anyhow::{Context, Result, ensure};
use client::LocalClient;
use dialog_orchestrator::{DialogOrchestrator, DialogStore};
use meissa_interactive::{Intent, InteractiveApp};
use std::path::PathBuf;
use terminal::{HELP, PlainTerminal};
use tokio_util::sync::CancellationToken;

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
    let client = LocalClient::new(store.clone());
    let view = PlainTerminal::open(client.has_agents()?);
    let mut app = InteractiveApp::new(client, view);
    let shutdown = CancellationToken::new();
    let mut machine = tokio::spawn(DialogOrchestrator::new(store).run(shutdown.clone()));

    // This experiment owns both lifetimes. A view can detach without shutting down Machine.
    loop {
        tokio::select! {
            result = &mut machine => {
                result??;
                return app.catch_up();
            }
            result = async {
                if shutdown.is_cancelled() {
                    app.follow().await
                } else {
                    app.run().await
                }
            } => result?,
            signal = tokio::signal::ctrl_c() => {
                signal?;
                if app.state().selected.is_some() {
                    app.dispatch(Intent::Cancel)?;
                }
            }
        }
        shutdown.cancel();
    }
}
