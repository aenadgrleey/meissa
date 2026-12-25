use anyhow::Result;
use state_sync_spike::{
    app::{App, Event, id, table},
    sync::{Concept, Session},
};

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

fn event(random: &mut Random) -> Event {
    match random.below(7) {
        0 => Event::OpenDialog(id(1, random.below(4))),
        1 => Event::Scroll(random.below(90)),
        2 => Event::Select(id(2, random.below(50))),
        3 => Event::Panel(format!("panel-{}", random.below(3))),
        4 => Event::Type('ж'),
        5 => Event::SetDraft("x".repeat(random.below(40))),
        _ => Event::EditCell {
            row: id(3, random.below(20)),
            qty: random.below(5) as u32,
        },
    }
}

/// Users, agents, broken connections and agents that leave, in any order.
#[test]
fn a_read_never_differs_from_the_window() -> Result<()> {
    let paths = ["", "/dialog", "/draft", "/table", "/selected", "/messages"];
    for (seed, concept) in (0..12).flat_map(|seed| Concept::ALL.map(|c| (seed, c))) {
        let (content, deflate) = (seed % 2 == 0, seed % 3 == 0);
        let mut random = Random(seed + 1);
        let app = App {
            dialog: id(1, 0),
            table: table(20),
            ..App::default()
        };
        let mut session = Session::new(concept, content, deflate, app)?;
        for step in 0..300 {
            match random.below(20) {
                0 => session.reconnect(deflate)?,
                1 => session.release()?,
                2..6 => session.act(event(&mut random))?,
                6..12 => session.user(event(&mut random))?,
                _ => {
                    let row = format!("/table/{}", id(3, random.below(20)));
                    let mut wanted = vec![paths[random.below(paths.len())].to_owned()];
                    wanted.push(row);
                    let seen = session.read(&wanted)?;
                    assert_eq!(seen, session.shown(&wanted), "{concept:?} {seed} {step}");
                }
            }
        }
    }
    Ok(())
}

/// A newer window shows something this Machine was not built for.
#[test]
fn only_replaying_events_needs_a_matching_version() -> Result<()> {
    for concept in Concept::ALL {
        let mut session = Session::new(concept, false, false, App::default())?;
        session.machine.outdated = true;
        let theme = ["/theme".to_owned()];
        session.read(&theme)?;
        session.user(Event::Theme("dark".into()))?;
        let right = session.read(&theme)? == session.shown(&theme);
        let replays = matches!(concept, Concept::Events | Concept::LeaseEvents);
        assert_eq!(right, !replays, "{concept:?}");
    }
    Ok(())
}
