use crate::{
    intents::{self, Action},
    protocol::*,
    state::UiState,
    ui,
};
use anyhow::{Result, ensure};
use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{BaseDocument, Document};
use blitz_traits::{
    events::{BlitzMouseButtonEvent, MouseEventButtons, UiEvent},
    shell::{ColorScheme, Viewport},
};
use dioxus::prelude::{ReadableExt, ScopeId, Signal, VirtualDom, WritableExt};
use dioxus_native_dom::{DioxusDocument, DocumentConfig};
use dioxus_tui::{CellMetrics, project_document};
use std::collections::BTreeMap;
use tokio::sync::watch;

pub const W: u32 = 560;
pub const H: u32 = 496;

// Each glyph carries its originating Blitz node. Adjacent boxes can share a
// rounded cell boundary, so a bounding-box crop would misattribute text.
fn snapshot(doc: &BaseDocument) -> Result<Elements> {
    let cols = (W / 8) as u16;
    let grid = project_document(
        doc,
        cols,
        (H / 16) as u16,
        CellMetrics {
            cell_w_px: 8.,
            cell_h_px: 16.,
        },
    )?;
    let mut items = BTreeMap::<usize, (Item, usize)>::new();
    for (i, (&n, cell)) in grid
        .sources()
        .unwrap()
        .iter()
        .zip(&grid.content)
        .enumerate()
    {
        if !cell.has_glyph() {
            continue;
        }
        let row = (i / cols as usize) as u16;
        let col = (i % cols as usize) as u16;
        let (item, previous) = items.entry(n).or_insert_with(|| {
            (
                Item {
                    row,
                    col,
                    text: String::new(),
                },
                i,
            )
        });
        if *previous / cols as usize != i / cols as usize {
            item.text.push('\n');
        } else if i > *previous + 1 {
            item.text.push(' ');
        }
        item.text.push(cell.ch);
        *previous = i;
    }
    let mut elements = Elements::new();
    for (n, (item, _)) in items {
        let node = doc.get_node(n).unwrap();
        let id = node.attr(blitz_dom::local_name!("id"));
        let key = id.map(str::to_owned).unwrap_or_else(|| format!("node.{n}"));
        ensure!(
            elements.insert(key.clone(), item).is_none(),
            "duplicate UI id {key}"
        );
    }
    Ok(elements)
}

pub struct Host {
    doc: DioxusDocument,
    state: Signal<UiState>,
    renderer: VelloCpuImageRenderer,
    pub rgba: Vec<u8>,
    pub frames: watch::Sender<Frame>,
}

impl Host {
    pub fn new() -> Result<Self> {
        let config = DocumentConfig {
            viewport: Some(Viewport::new(W, H, 1., ColorScheme::Light)),
            ..Default::default()
        };
        let vdom = VirtualDom::new(ui::app);
        let state = vdom.in_scope(ScopeId::ROOT, || Signal::new(UiState::default()));
        let mut doc = DioxusDocument::new(vdom.with_root_context(state), config);
        doc.add_user_agent_stylesheet(include_str!("ui.css"));
        doc.initial_build();
        let mut host = Self {
            doc,
            state,
            renderer: VelloCpuImageRenderer::new(W, H),
            rgba: Vec::new(),
            frames: watch::Sender::new(Frame::default()),
        };
        host.render()?;
        Ok(host)
    }

    fn render(&mut self) -> Result<()> {
        while self.doc.poll(None) {}
        self.doc.resolve(0.);
        let doc = self.doc.inner.as_ref();
        let elements = snapshot(doc)?;
        let state = *self.state.peek();
        self.frames.send_if_modified(|prev| {
            if prev.screen.elements == elements && prev.state == state {
                return false;
            }
            *prev = Frame {
                screen: Screen {
                    rev: prev.screen.rev + 1,
                    elements,
                    intents: intents::catalog(state),
                },
                state,
            };
            true
        });
        self.renderer.reset();
        self.renderer.render_to_vec(
            |scene| {
                // blitz-paint 0.2.1 resets process-global layer counters at the
                // start of paint_scene. Concurrent scenes corrupt their depth.
                static PAINT: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _guard = PAINT.lock().unwrap();
                blitz_paint::paint_scene(scene, doc, 1., W, H);
            },
            &mut self.rgba,
        );
        Ok(())
    }

    // Timers and asynchronous Dioxus work can change the UI without a click.
    pub fn poll_updates(&mut self) -> Result<bool> {
        if !self.doc.poll(None) {
            return Ok(false);
        }
        self.render()?;
        Ok(true)
    }

    pub fn act(&mut self, cmd: &Action) -> Result<()> {
        ensure!(cmd.rev == self.frames.borrow().screen.rev, "stale revision");
        let next = intents::apply(*self.state.peek(), cmd)?;
        self.doc
            .vdom
            .in_scope(ScopeId::ROOT, || self.state.set(next));
        self.render()
    }

    pub fn pointer(&mut self, x: f32, y: f32) -> Result<()> {
        let p = BlitzMouseButtonEvent {
            x,
            y,
            mods: Default::default(),
            button: Default::default(),
            buttons: MouseEventButtons::None,
        };
        self.doc.handle_ui_event(UiEvent::MouseMove(p.clone()));
        self.doc
            .handle_ui_event(UiEvent::MouseDown(BlitzMouseButtonEvent {
                buttons: MouseEventButtons::Primary,
                ..p.clone()
            }));
        self.doc.handle_ui_event(UiEvent::MouseUp(p));
        self.render()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent;
    use std::time::{Duration, Instant};
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixStream,
        sync::mpsc,
        time::timeout,
    };

    fn dispatch(h: &mut Host, name: &str) -> Result<()> {
        let rev = h.frames.borrow().screen.rev;
        h.act(&Action::simple(rev, name))
    }

    #[test]
    fn pointer_and_intents_use_the_same_state() -> Result<()> {
        let mut h = Host::new()?;
        let before = h.rgba.clone();
        let mut session = Session::new(h.frames.subscribe());
        let Message::Screen(initial) = session.update() else {
            unreachable!()
        };
        assert_eq!(initial.elements["living.room"].text, "Гостиная");
        assert_eq!(initial.elements["living.goal_label"].text, "ЦЕЛЬ");
        assert!(initial.intents.contains_key("increase"));
        assert!(!serde_json::to_string(&initial.elements)?.contains("intent"));
        h.pointer(405., 295.)?;
        ensure!(h.rgba != before);
        let Message::UiState { rev, state, .. } = session.get_ui_state() else {
            unreachable!()
        };
        assert_eq!((rev, state.temperature_c), (2, 19));
        let Message::Diff {
            from, rev, changes, ..
        } = session.update()
        else {
            unreachable!()
        };
        assert_eq!((from, rev, changes.len()), (1, 2, 1));
        assert_eq!(
            changes["living.temperature"].after.as_ref().unwrap().text,
            "19 °C"
        );
        dispatch(&mut h, "decrease")?;
        assert_eq!(h.frames.borrow().screen.elements, initial.elements);
        ensure!(h.rgba == before);
        Ok(())
    }

    #[test]
    fn duplicate_text_is_disambiguated_and_skipped_frames_are_coalesced() -> Result<()> {
        let mut h = Host::new()?;
        let mut s = Session::new(h.frames.subscribe());
        let mut cache = Screen::default();
        assert!(cache.apply(s.update()));
        let rx = h.frames.subscribe();
        h.render()?;
        assert!(!rx.has_changed()?);
        for _ in 0..4 {
            dispatch(&mut h, "increase")?;
        }
        let delta = s.update();
        let Message::Diff {
            from: 1,
            rev: 5,
            ref changes,
            ..
        } = delta
        else {
            panic!("{delta:?}")
        };
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes["living.temperature"].before.as_ref().unwrap().text,
            "18 °C"
        );
        assert!(cache.apply(delta));
        assert_eq!(
            cache.elements["living.temperature"].text,
            cache.elements["living.target"].text
        );
        dispatch(&mut h, "decrease")?;
        let delta = s.update();
        let Message::Diff { ref changes, .. } = delta else {
            unreachable!()
        };
        assert_eq!(changes.len(), 1);
        assert!(changes.contains_key("living.temperature"));
        assert!(cache.apply(delta));
        assert_eq!(cache, h.frames.borrow().screen);
        Ok(())
    }

    #[test]
    fn missing_or_corrupt_base_requires_a_snapshot() -> Result<()> {
        let mut h = Host::new()?;
        let mut session = Session::new(h.frames.subscribe());
        let mut cache = Screen::default();
        assert!(cache.apply(session.get_screen()));
        dispatch(&mut h, "increase")?;
        let lost = session.update();
        dispatch(&mut h, "start_auto")?;
        let next = session.update();
        assert!(!cache.apply(next.clone()));
        assert!(cache.apply(lost));
        cache.elements.remove("living.status");
        let unchanged = cache.clone();
        assert!(!cache.apply(next));
        assert_eq!(cache, unchanged);
        assert!(cache.apply(session.get_screen()));
        dispatch(&mut h, "stop_auto")?;
        assert!(cache.apply(session.update()));
        assert_eq!(cache, h.frames.borrow().screen);
        Ok(())
    }

    #[test]
    fn catalog_tracks_state_and_rejects_unavailable_commands() -> Result<()> {
        let mut h = Host::new()?;
        assert!(dispatch(&mut h, "invalid").is_err());
        assert!(dispatch(&mut h, "stop_auto").is_err());
        for _ in 0..4 {
            dispatch(&mut h, "decrease")?;
        }
        assert!(!h.frames.borrow().screen.intents.contains_key("decrease"));
        assert!(dispatch(&mut h, "decrease").is_err());
        assert!(h.act(&Action::simple(1, "increase")).is_err());
        assert_eq!(h.frames.borrow().screen.rev, 5);
        dispatch(&mut h, "increase")?;
        assert!(h.frames.borrow().screen.intents.contains_key("decrease"));
        Ok(())
    }

    #[test]
    fn agent_can_change_target_without_a_control() -> Result<()> {
        let mut h = Host::new()?;
        let mut session = Session::new(h.frames.subscribe());
        let mut cache = Screen::default();
        assert!(cache.apply(session.update()));
        assert!(cache.intents.contains_key("set_target"));
        let mut cmd = Action::simple(1, "set_target");
        assert!(h.act(&cmd).is_err());
        cmd.args.insert("celsius".into(), 31);
        assert!(h.act(&cmd).is_err());
        cmd.args.insert("celsius".into(), 24);
        h.act(&cmd)?;
        assert!(cache.apply(session.update()));
        assert_eq!(cache.elements["living.target"].text, "24 °C");
        assert_eq!(cache.elements["living.temperature"].text, "18 °C");
        assert_eq!(h.frames.borrow().state.target_c, 24);
        dispatch(&mut h, "start_auto")?;
        assert!(cache.apply(session.update()));
        assert!(!cache.intents.contains_key("start_auto"));
        assert!(cache.intents.contains_key("stop_auto"));
        assert_eq!(cache, h.frames.borrow().screen);
        Ok(())
    }

    #[tokio::test]
    async fn external_tools_and_actions_on_one_socket() -> Result<()> {
        timeout(Duration::from_secs(5), async {
            let mut h = Host::new()?;
            let (stream, peer) = UnixStream::pair()?;
            let (tx, mut rx) = mpsc::channel(1);
            let task = tokio::spawn(agent::external(
                stream,
                Session::new(h.frames.subscribe()),
                tx,
            ));
            let (read, mut write) = peer.into_split();
            let mut lines = BufReader::new(read).lines();
            macro_rules! read {
                () => {
                    serde_json::from_str::<serde_json::Value>(&lines.next_line().await?.unwrap())?
                };
            }
            let first = read!();
            assert_eq!(first["type"], "screen");
            assert!(first.get("buttons").is_none() && first.get("state").is_none());
            assert!(first["intents"].get("decrease").is_some());
            write
                .write_all(b"{\"tool\":\"dispatch\",\"rev\":1,\"intent\":\"decrease\"}\n")
                .await?;
            let command = rx.recv().await.unwrap();
            command.reply.unwrap().send(h.act(&command.action)).unwrap();
            let diff = read!();
            assert_eq!(diff["type"], "diff");
            assert_eq!(diff["intents"], first["intents"]);
            assert_eq!(diff["changes"]["living.temperature"]["-"]["text"], "18 °C");
            assert_eq!(diff["changes"]["living.temperature"]["+"]["text"], "17 °C");
            write
                .write_all(b"{\"tool\":\"get_ui_state\"}\n{\"tool\":\"get_screen\"}\n")
                .await?;
            let state = read!();
            let snapshot = read!();
            assert_eq!(state["state"]["temperature_c"], 17);
            assert_eq!(state["state"]["min_c"], 14);
            assert_eq!(state["rev"], snapshot["rev"]);
            assert_eq!(state["intents"], snapshot["intents"]);
            assert_eq!(snapshot["elements"]["living.temperature"]["text"], "17 °C");
            write
                .write_all(b"{\"tool\":\"dispatch\",\"rev\":1,\"intent\":\"decrease\"}\n")
                .await?;
            let stale = rx.recv().await.unwrap();
            stale.reply.unwrap().send(h.act(&stale.action)).unwrap();
            assert_eq!(read!()["reason"], "stale revision");
            write
                .write_all(b"{\"tool\":\"unknown\"}\n{\"tool\":\"get_screen\"}\n")
                .await?;
            assert_eq!(read!()["type"], "error");
            assert_eq!(read!(), snapshot);
            drop(write);
            task.await??;
            Ok(())
        })
        .await?
    }

    #[tokio::test]
    async fn local_agent_corrects_overshoot_and_respects_stop() -> Result<()> {
        let mut h = Host::new()?;
        for _ in 0..5 {
            dispatch(&mut h, "increase")?;
        }
        dispatch(&mut h, "start_auto")?;
        let (tx, mut rx) = mpsc::channel(1);
        let task = tokio::spawn(agent::local(
            Session::new(h.frames.subscribe()),
            tx,
            Duration::from_millis(5),
        ));
        let cmd = timeout(Duration::from_secs(2), rx.recv()).await?.unwrap();
        assert_eq!(cmd.action.intent, "decrease");
        h.act(&cmd.action)?;
        assert_eq!(h.frames.borrow().state.temperature_c, 22);
        dispatch(&mut h, "stop_auto")?;
        dispatch(&mut h, "decrease")?;
        assert!(timeout(Duration::from_millis(40), rx.recv()).await.is_err());
        task.abort();
        Ok(())
    }
    #[test]
    #[ignore = "local timing, excludes layout, rasterization and model latency"]
    fn projection_cost() -> Result<()> {
        let h = Host::new()?;
        let mut samples = Vec::new();
        for _ in 0..1000 {
            let t = Instant::now();
            std::hint::black_box(snapshot(&h.doc)?);
            samples.push(t.elapsed());
        }
        samples.sort_unstable();
        println!(
            "text + actions, 1000 samples: p50 {:?}, p95 {:?}",
            samples[499], samples[949]
        );
        Ok(())
    }
}
