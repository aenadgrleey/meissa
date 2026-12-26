use super::*;
use dialog_events::{
    Segment,
    rows::{Batch, Body, DialogRow, Draft, Feed, MessageRow, Notice, Status, Stretch, WAITING},
};
use meissa_core::{Frame, ServerConnection, local_pair};
use std::{cell::RefCell, rc::Rc};
use uuid::Uuid;

fn dialog(id: Uuid, attempt: Option<Uuid>) -> DialogRow {
    DialogRow {
        id,
        created: 1,
        segment: Segment {
            id: Uuid::nil(),
            agent: "writer".into(),
        },
        attempt,
        blocked: false,
    }
}

fn row(place: i64, body: Body) -> MessageRow {
    MessageRow {
        key: Key {
            place,
            seq: place % WAITING,
        },
        id: Uuid::new_v4(),
        status: Status::Done,
        body,
    }
}

fn feed(id: Uuid, lo: Key, rows: Vec<MessageRow>) -> Vec<Feed> {
    vec![Feed {
        dialog: id,
        rows,
        stretches: vec![Stretch { lo, hi: Key::END }],
        gone: vec![],
    }]
}

fn opened(id: Uuid) -> Result<State> {
    let mut state = State::new(Store::memory()?);
    let quiet = state.apply(Batch {
        epoch: Some("a".into()),
        reset: true,
        version: 5,
        dialogs: vec![dialog(id, None)],
        feeds: feed(id, Key::START, vec![row(3, Body::Answer("old".into()))]),
    })?;
    assert!(quiet.is_empty());
    Ok(state)
}

#[test]
fn late_fragments_cannot_reopen_or_overwrite_another_answer() -> Result<()> {
    let [id, a, b] = [1, 2, 3].map(Uuid::from_u128);
    let mut state = opened(id)?;
    let start = |version, attempt| Batch {
        version,
        dialogs: vec![dialog(id, attempt)],
        ..Default::default()
    };
    let draft = |attempt, at, text: &str| Draft {
        dialog: id,
        attempt,
        at,
        text: text.into(),
    };
    assert!(state.extend(draft(a, 0, "early"))?.is_none());
    state.apply(start(6, Some(a)))?;
    assert!(state.extend(draft(a, 0, "при"))?.is_some());
    // A gap is never shown.
    assert!(state.extend(draft(a, 100, "ет"))?.is_none());
    let done = state.apply(Batch {
        feeds: feed(
            id,
            Key::START,
            vec![
                row(3, Body::Answer("old".into())),
                row(7, Body::Answer("привет".into())),
            ],
        ),
        ..start(7, None)
    })?;
    assert!(matches!(&done[..],
        [Change::Answer { text, previous, .. }] if text == "привет" && previous == "при"));
    assert!(state.extend(draft(a, 6, "вет"))?.is_none());
    state.apply(start(8, Some(b)))?;
    assert!(state.extend(draft(a, 6, "вет"))?.is_none());
    assert!(state.draft(id).is_none());
    assert!(state.extend(draft(b, 0, "x"))?.is_some());
    // The provider went quiet. The text on the screen is no longer an answer.
    let blocked = DialogRow {
        blocked: true,
        ..dialog(id, Some(b))
    };
    let notice = state.apply(Batch {
        version: 9,
        dialogs: vec![blocked],
        feeds: feed(
            id,
            Key::START,
            vec![row(9, Body::Notice(Notice::DeliveryUncertain))],
        ),
        ..Default::default()
    })?;
    assert!(matches!(&notice[..], [Change::Row { .. }]));
    assert!(state.draft(id).is_none());
    Ok(())
}

#[test]
fn a_waiting_command_is_not_news_and_not_history() -> Result<()> {
    let id = Uuid::from_u128(1);
    let mut state = opened(id)?;
    let agent = Body::Agent(Segment {
        id: Uuid::nil(),
        agent: "next".into(),
    });
    let waiting = MessageRow {
        status: Status::Waiting,
        ..row(WAITING + 6, agent.clone())
    };
    assert!(!happened(&waiting));
    let changes = state.apply(Batch {
        version: 6,
        feeds: feed(id, Key::START, vec![waiting]),
        ..Default::default()
    })?;
    assert!(changes.is_empty());
    assert!(happened(&row(7, agent)));
    Ok(())
}

#[test]
fn an_intent_targets_the_selection_at_dispatch_time() -> Result<()> {
    let mut state = State::new(Store::memory()?);
    assert!(state.decide(Intent::Cancel).is_err());
    let [first, second] = [1, 2].map(Uuid::from_u128);
    state.selected = Some(first);
    let effect = state.decide(Intent::SwitchAgent("reviewer".into()))?;
    state.selected = Some(second);
    assert!(
        matches!(effect, Effect::Machine(Interaction::SwitchAgent(id, name)) if id == first && name == "reviewer")
    );
    assert!(
        matches!(state.decide(Intent::Cancel)?, Effect::Machine(Interaction::Cancel(id)) if id == second)
    );
    Ok(())
}

#[derive(Clone, Default)]
struct Log(Rc<RefCell<Vec<Change>>>);
impl View for Log {
    fn render(&mut self, _: &State, change: Change) -> Result<()> {
        self.0.borrow_mut().push(change);
        Ok(())
    }
    async fn next_intent(&mut self) -> Result<Option<Intent>> {
        Ok(None)
    }
}

#[tokio::test]
async fn history_fills_every_hole_before_it_is_shown() -> Result<()> {
    let id = Uuid::from_u128(1);
    let (client, mut peer) = local_pair();
    peer.write(Frame::Ready { has_agents: true }).await?;
    let log = Log::default();
    let mut app = InteractiveApp::new(client.await?, Store::memory()?, log.clone());
    app.state = opened(id)?;
    async fn answer(peer: &mut ServerConnection, batch: Batch) -> Result<Interaction> {
        let request = peer.read().await?.context("No request")?;
        peer.write(Frame::Rows(batch)).await?;
        peer.write(Frame::Result(Ok(Reply::Submitted))).await?;
        Ok(request)
    }
    let lo = Key { place: 9, seq: 9 };
    let respond = async {
        let newest = Batch {
            version: 9,
            feeds: feed(id, lo, vec![row(9, Body::Message("new".into()))]),
            ..Default::default()
        };
        let request = answer(&mut peer, newest).await?;
        assert!(
            matches!(request, Interaction::FollowDialog(d, Some(held)) if d == id && held.version == 5)
        );
        let older = Batch {
            version: 9,
            feeds: feed(id, Key::START, vec![row(4, Body::Message("mid".into()))]),
            ..Default::default()
        };
        let request = answer(&mut peer, older).await?;
        assert!(matches!(request, Interaction::LoadOlder(d, below, _) if d == id && below == lo));
        Ok::<_, anyhow::Error>(())
    };
    app.state.selected = Some(id);
    let (done, answered) = tokio::join!(app.dispatch(Intent::History), respond);
    done?;
    answered?;
    let log = log.0.borrow();
    let [Change::History(pieces)] = &log[..] else {
        anyhow::bail!("Unexpected changes {log:?}")
    };
    assert_eq!(pieces.len(), 1);
    let places: Vec<_> = pieces[0].rows.iter().map(|r| r.key.place).collect();
    assert_eq!(places, [3, 4, 9]);
    Ok(())
}
