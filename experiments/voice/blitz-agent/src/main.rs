mod audio;
mod keys;
mod live;
use std::sync::{Arc, atomic::Ordering};
mod agent;
mod intents;
mod protocol;
mod state;
use intents::Action;
use protocol::Session;
mod host;
mod ui;
use anyhow::{Context, Result, bail, ensure};
use host::*;
use minifb::{Key, MouseButton, MouseMode, Window, WindowOptions};
use std::{
    fs::{self, File},
    io::Write,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

fn save(host: &Host, name: &str) -> Result<()> {
    let mut encoder = png::Encoder::new(File::create(format!("demo/{name}.png"))?, W, H);
    encoder.set_color(png::ColorType::Rgba);
    encoder.write_header()?.write_image_data(&host.rgba)?;
    Ok(())
}

fn start(host: &mut Host) -> Result<()> {
    let rev = host.frames.borrow().screen.rev;
    host.act(&Action::simple(rev, "start_auto"))
}

async fn demo(mut host: Host) -> Result<()> {
    fs::create_dir_all("demo")?;
    let mut log = File::create("demo/frames.jsonl")?;
    let mut monitor = Session::new(host.frames.subscribe());
    let mut record = |monitor: &mut Session| -> Result<()> {
        serde_json::to_writer(&mut log, &monitor.update())?;
        writeln!(log)?;
        Ok(())
    };
    record(&mut monitor)?;
    save(&host, "before")?;
    let (tx, mut rx) = mpsc::channel(1);
    let task = tokio::spawn(agent::local(
        Session::new(host.frames.subscribe()),
        tx,
        Duration::ZERO,
    ));
    start(&mut host)?;
    record(&mut monitor)?;
    for expected in 19..=22 {
        let cmd = tokio::time::timeout(Duration::from_secs(3), rx.recv())
            .await?
            .context("agent stopped")?;
        host.act(&cmd.action)?;
        ensure!(
            host.frames.borrow().screen.elements["living.temperature"].text
                == format!("{expected} °C")
        );
        record(&mut monitor)?;
    }
    ensure!(host.frames.borrow().screen.elements["living.status"].text == "Цель достигнута");
    let mut tools = File::create("demo/tools.jsonl")?;
    for reply in [monitor.get_screen(), monitor.get_ui_state()] {
        serde_json::to_writer(&mut tools, &reply)?;
        writeln!(tools)?;
    }
    save(&host, "after")?;
    task.abort();
    Ok(())
}

fn window(
    host: &mut Host,
    mut actions: mpsc::Receiver<agent::Command>,
    smoke: bool,
    voice: Option<Arc<audio::Status>>,
) -> Result<()> {
    let mut win = Window::new(
        "Blitz   /   Климат",
        W as usize,
        H as usize,
        WindowOptions::default(),
    )?;
    win.set_target_fps(60);
    let mut pixels = Vec::<u32>::with_capacity((W * H) as usize);
    let mut pressed = false;
    let mut title = "";
    let mut dirty = true;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut presented = 0;
    while win.is_open() && !win.is_key_down(Key::Escape) {
        if let Some(status) = &voice {
            if win.is_key_pressed(Key::M, minifb::KeyRepeat::No) {
                status.muted.fetch_xor(true, Ordering::Relaxed);
            }
            let next = status.title();
            if title != next {
                win.set_title(next);
                title = next;
            }
        }
        if smoke {
            ensure!(Instant::now() < deadline, "GUI smoke test timed out");
            if presented == 1 {
                start(host)?;
                dirty = true;
            }
        }
        dirty |= host.poll_updates()?;
        let down = win.get_mouse_down(MouseButton::Left);
        if down
            && !pressed
            && let Some((x, y)) = win.get_mouse_pos(MouseMode::Discard)
        {
            host.pointer(x, y)?;
            dirty = true;
        }
        pressed = down;
        match actions.try_recv() {
            Ok(cmd) => {
                let result = host.act(&cmd.action);
                dirty |= result.is_ok();
                if let Some(reply) = cmd.reply {
                    let _ = reply.send(result);
                }
            }
            Err(mpsc::error::TryRecvError::Disconnected) => break,
            Err(mpsc::error::TryRecvError::Empty) => {}
        }
        if dirty {
            pixels.clear();
            pixels.extend(
                host.rgba
                    .chunks_exact(4)
                    .map(|p| u32::from_be_bytes([0, p[0], p[1], p[2]])),
            );
            dirty = false;
        }
        win.update_with_buffer(&pixels, W as usize, H as usize)?;
        presented += 1;
        if smoke && host.frames.borrow().screen.elements["living.status"].text == "Цель достигнута"
        {
            ensure!(host.frames.borrow().screen.rev == 6);
            return Ok(());
        }
    }
    ensure!(!smoke, "window closed before reaching goal");
    Ok(())
}

#[tokio::main(worker_threads = 1)]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--save-key"] {
        return keys::save();
    }
    if args == ["--echo-check"] {
        return audio::echo_check().await;
    }
    let mut host = Host::new()?;
    let (tx, rx) = mpsc::channel(1);
    let frames = Session::new(host.frames.subscribe());
    let mut voice = None;
    let is_live = args == ["--live"];
    let task = match args.as_slice() {
        [flag] if flag == "--live-check" => {
            let mut actions: mpsc::Receiver<agent::Command> = rx;
            let key = keys::load()?;
            return tokio::time::timeout(Duration::from_secs(50), async {
                let check = live::run(key, frames, tx, Arc::default(), true);
                tokio::pin!(check);
                loop {
                    tokio::select! {
                        result=&mut check=>{result?;break;}
                        Some(cmd)=actions.recv()=>{
                            let result=host.act(&cmd.action);
                            if let Some(reply)=cmd.reply {let _=reply.send(result);}
                        }
                    }
                }
                ensure!(
                    host.frames.borrow().state.target_c == 24,
                    "expected target of 24 °C"
                );
                println!("Live check passed: 24 °C");
                Ok(())
            })
            .await
            .context("Live check timed out")?;
        }
        [flag] if flag == "--live" => {
            let status = Arc::new(audio::Status::default());
            voice = Some(status.clone());
            let key = keys::load()?;
            // CoreAudio streams stay on the thread which created them.
            tokio::task::spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(async move {
                    let shutdown = tx.clone();
                    tokio::select! {
                        result=live::run(key,frames,tx,status,false)=>result,
                        _=shutdown.closed()=>Ok(()),
                    }
                })
            })
        }
        [arg] if arg == "--demo" => return demo(host).await,
        [opt, path] if opt == "--connect" => {
            let stream = tokio::net::UnixStream::connect(path).await?;
            tokio::spawn(agent::external(stream, frames, tx))
        }
        _ if args.is_empty() || args == ["--smoke"] => {
            tokio::spawn(agent::local(frames, tx, Duration::from_millis(400)))
        }
        _ => bail!(
            "Usage: blitz-agent [--demo | --smoke | --connect SOCKET | --live | --live-check | --echo-check | --save-key]"
        ),
    };
    window(&mut host, rx, args == ["--smoke"], voice)?;
    if is_live || task.is_finished() {
        task.await??
    } else {
        task.abort()
    }
    Ok(())
}
