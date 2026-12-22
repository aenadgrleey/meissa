use anyhow::{Context, Result, bail};
use remote_control_spike::{
    CallError, machine,
    sdk::{Incoming, Meissa},
    socket_path,
    window::Window,
};
use serde_json::{Value, json};
use std::path::Path;
use tokio::io::{AsyncBufReadExt, BufReader};

const HELP: &str = "Usage:
  meissa-spike serve                          Start the stand-in Machine
  meissa-spike window NAME                    Open a window, for example phone or laptop
  meissa-spike remotes                        List open windows
  meissa-spike machine describe
  meissa-spike machine call METHOD [JSON]
  meissa-spike remote NAME describe
  meissa-spike remote NAME call METHOD [JSON]

NAME is a window name (phone) or one exact window (phone#1).";

const WINDOW_HELP: &str = "Type text to replace the draft. Commands:
  /off METHOD | /on METHOD   remove or restore an action
  /hold | /release           keep incoming calls waiting, then run them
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
        ["machine", "describe"] => machine::describe(),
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
        [] | ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            return Ok(());
        }
        _ => bail!("{HELP}"),
    };
    println!("{output:#}");
    Ok(())
}

fn json_args(args: &[&str]) -> Result<Value> {
    match args {
        [] => Ok(json!({})),
        [text] => serde_json::from_str(text).context("Arguments must be one JSON object"),
        _ => bail!("Quote the JSON arguments as one value"),
    }
}

async fn window(path: &Path, name: &str) -> Result<()> {
    let mut window = Window::new(name);
    let (meissa, id, mut calls) = Meissa::open_window(path, name, window.catalog()).await?;
    let machine = meissa.machine();
    println!("{WINDOW_HELP}\n");
    show(&id, &window);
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
                    None => answer(&id, &mut window, call),
                }
            }
            line = input.next_line() => {
                let Some(line) = line? else { return Ok(()) };
                machine.call("remotes.focus", json!({})).await?;
                let words: Vec<&str> = line.trim().splitn(3, ' ').collect();
                match words.as_slice() {
                    [""] => {}
                    [op @ ("/on" | "/off"), method] => {
                        if window.set_available(method, *op == "/on") {
                            let args = json!({ "actions": window.catalog() });
                            machine.call("remotes.set_actions", args).await?;
                        } else {
                            println!("  this window never had '{method}'");
                        }
                    }
                    ["/hold"] => {
                        held.get_or_insert_default();
                        println!("  holding incoming calls");
                    }
                    ["/release"] => for call in held.take().unwrap_or_default() {
                        answer(&id, &mut window, call);
                    },
                    ["/machine", method, rest @ ..] => {
                        let result = match json_args(rest) {
                            Ok(args) => machine.call(method, args).await.map_err(Into::into),
                            Err(err) => Err(err),
                        };
                        match result {
                            Ok(value) => println!("{value:#}"),
                            Err(err) => println!("  {err}"),
                        }
                    }
                    [command, ..] if command.starts_with('/') => println!("{WINDOW_HELP}"),
                    _ => window.type_text(&line),
                }
                show(&id, &window);
            }
        }
    }
}

fn answer(id: &str, window: &mut Window, call: Incoming) {
    let result = window.call(&call.method, call.args.clone());
    match &result {
        Ok(_) => println!("  ran {}", call.method),
        Err(err) => println!("  refused {}: {err}", call.method),
    }
    call.reply(result);
    show(id, window);
}

fn show(id: &str, window: &Window) {
    let actions: Vec<_> = window.catalog().into_iter().map(|a| a.method).collect();
    let draft = &window.state.draft;
    println!(
        "[{id}] draft {:?} rev {} | {}",
        draft.text,
        draft.rev,
        actions.join(", ")
    );
}
