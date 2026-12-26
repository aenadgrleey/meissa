//! A Remote must hold exactly what Machine has in every loaded part, whatever
//! happened to the connection in between.
use super::*;
use dialog_events::rows::{Batch, Key, Message, MessageKind, MessageStatus, Notice, Stretch};
use meissa_remote_store::Store;

/// The whole dialog, read by a Remote that never had a copy.
fn everything(store: &MachineStore, dialog: Uuid) -> Result<Vec<Message>> {
    let mut reader = RowReader::new(None);
    reader.newest = 1000;
    reader.follow(dialog, None);
    let batch = store.projections().changes(&mut reader)?.unwrap();
    let mut rows = batch.feeds.into_iter().next().unwrap().rows;
    rows.sort_by_key(|r| r.key);
    Ok(rows)
}

struct Remote {
    store: Store,
    reader: RowReader,
}

impl Remote {
    fn connect(mut store: Store, newest: u32) -> Result<Self> {
        let mut reader = RowReader::new(store.known()?);
        reader.newest = newest;
        Ok(Self { store, reader })
    }
    fn follow(&mut self, dialog: Uuid) -> Result<()> {
        self.reader.follow(dialog, self.store.held(dialog)?);
        Ok(())
    }
    fn receive(&mut self, machine: &MachineStore) -> Result<Option<Batch>> {
        let batch = machine.projections().changes(&mut self.reader)?;
        if let Some(batch) = &batch {
            // The same form as on the wire.
            self.store
                .apply(&serde_json::from_str(&serde_json::to_string(batch)?)?)?;
            // Otherwise the next connection would send known rows again.
            for row in self.store.dialogs()? {
                if self.store.is_live(row.id) {
                    assert_eq!(self.store.held(row.id)?.unwrap().version, batch.version);
                }
            }
        }
        Ok(batch)
    }
    fn stretches(&self, dialog: Uuid) -> Result<Vec<Stretch>> {
        Ok(self.store.held(dialog)?.unwrap_or_default().stretches)
    }
    fn check(&self, machine: &MachineStore, dialogs: &[Uuid]) -> Result<()> {
        let mut reader = RowReader::new(None);
        let list = machine.projections().changes(&mut reader)?.unwrap().dialogs;
        assert_eq!(self.store.dialogs()?, list);
        for id in dialogs.iter().filter(|id| self.store.is_live(**id)) {
            let all = everything(machine, *id)?;
            let pieces = self.store.pieces(*id)?;
            assert_eq!(pieces.last().unwrap().stretch.hi, Key::END);
            for piece in pieces {
                let expected: Vec<_> = all
                    .iter()
                    .filter(|r| piece.stretch.contains(r.key))
                    .cloned()
                    .collect();
                assert_eq!(piece.rows, expected);
            }
        }
        Ok(())
    }
}

/// Any change a dialog can go through, valid or not. Refused ones change nothing.
fn change(store: &MachineStore, id: Uuid, step: usize) -> Result<()> {
    let d = store.projections().dialog(id)?;
    let cause = |event: Event, cause: Option<Uuid>| {
        let mut entry = store::Entry::from(event);
        entry.caused_by = cause;
        entry
    };
    let waiting: Vec<_> = d
        .queue
        .iter()
        .map_while(|p| match p.command {
            crate::dialog::Command::Message(id) => Some(id),
            crate::dialog::Command::Switch => None,
        })
        .collect();
    let switching = !d.queue.is_empty() && waiting.is_empty();
    let attempt = d.attempt.map(|a| a.id);
    let result = match fastrand::u8(0..20) {
        0..=5 => store
            .append(id, Event::Message(Uuid::new_v4(), format!("m{step}")))
            .map(drop),
        6 => store
            .append(
                id,
                Event::Switch(Segment {
                    id: Uuid::new_v4(),
                    agent: "test".into(),
                }),
            )
            .map(drop),
        7 => store.append(id, Event::Cancel).map(drop),
        8 => store.append(id, Event::Retry).map(drop),
        9..=12 if attempt.is_none() => {
            let event = match (switching, d.answer) {
                (true, Some(answer)) => Event::SummaryStarted {
                    segment: d.segment,
                    covers_up_to: answer.id,
                },
                (true, None) => Event::Switched,
                _ => Event::AnswerStarted {
                    segment: d.segment,
                    messages: waiting[..fastrand::usize(0..=waiting.len())].to_vec(),
                },
            };
            store.commit(id, event.into()).map(drop)
        }
        9..=15 if switching => {
            let covers_up_to = d.answer.map(|a| a.id).unwrap_or_default();
            let entry = store::Entry {
                summary: Some("private".into()),
                ..cause(Event::SummaryFinished { covers_up_to }, attempt)
            };
            store.commit(id, entry).map(drop)
        }
        9..=15 => {
            let text = format!("a{step}");
            store
                .commit(id, cause(Event::Answer { text }, attempt))
                .map(drop)
        }
        16 => {
            let error = [
                ProviderError::DeliveryUnknown,
                ProviderError::ContextOverflow,
                ProviderError::Unavailable,
            ][fastrand::usize(0..3)]
            .clone();
            let event = Event::ProviderFailed {
                provider: "local".into(),
                error,
                retry_at: None,
            };
            store.commit(id, event.into()).map(drop)
        }
        17 => store.commit(id, Event::Cancelled.into()).map(drop),
        18 => {
            let event = Event::DeliveryUncertain { segment: d.segment };
            store.commit(id, event.into()).map(drop)
        }
        _ => store.commit(id, Event::SendStopped.into()).map(drop),
    };
    drop(result);
    Ok(())
}

#[test]
fn a_remote_matches_machine_through_random_breaks_and_scrolling() -> Result<()> {
    let seeds = std::env::var("SEEDS").ok().and_then(|s| s.parse().ok());
    let (mut holes, mut moved, mut closed) = (0, 0, 0);
    for seed in 0..seeds.unwrap_or(40) {
        fastrand::seed(seed);
        let Bench {
            dir,
            store: mut machine,
            id,
        } = Bench::new()?;
        let ids = [id, create(&machine)?];
        let file = dir.path().join("remote");
        let mut remote: Option<Remote> = None;
        for step in 0..150 {
            match fastrand::u8(0..20) {
                0..=13 => change(&machine, ids[fastrand::usize(0..2)], step)?,
                14 => remote = None,
                15 if fastrand::u8(0..4) == 0 => {
                    drop(machine);
                    machine = MachineStore::open(&dir.path().join("db"))?;
                    remote = None;
                }
                16 | 17 => {
                    if let Some(remote) = &mut remote {
                        remote.follow(ids[fastrand::usize(0..2)])?;
                    }
                }
                _ => {
                    let id = ids[fastrand::usize(0..2)];
                    if let Some(remote) = &mut remote
                        && let Some(part) = fastrand::choice(remote.stretches(id)?)
                    {
                        // The part may belong to a dialog not followed yet.
                        let before = remote.stretches(id)?.len();
                        let _ = remote.reader.older(id, part.lo, fastrand::u32(1..5));
                        remote.receive(&machine)?;
                        closed += usize::from(remote.stretches(id)?.len() < before);
                    }
                }
            }
            // Often enough nobody reads for a while and several changes add up.
            if remote.is_none() && fastrand::u8(0..8) == 0 {
                remote = Some(Remote::connect(Store::open(&file)?, 4)?);
            }
            if let Some(remote) = &mut remote
                && fastrand::bool()
            {
                if let Some(batch) = remote.receive(&machine)? {
                    moved += batch.feeds.iter().map(|f| f.gone.len()).sum::<usize>();
                }
                eprintln!("seed {seed}, step {step}");
                remote.check(&machine, &ids)?;
                for id in ids {
                    holes += remote.stretches(id)?.len().saturating_sub(1);
                }
            }
        }
        // Scroll to the start. Every hole closes and nothing is missing.
        drop(remote);
        let mut remote = Remote::connect(Store::open(&file)?, 4)?;
        for id in ids {
            remote.follow(id)?;
            remote.receive(&machine)?;
            while let Some(part) = remote.stretches(id)?.iter().find(|s| s.lo > Key::START) {
                remote.reader.older(id, part.lo, 3)?;
                remote.receive(&machine)?;
            }
            assert_eq!(remote.store.pieces(id)?.len(), 1);
            assert_eq!(remote.store.pieces(id)?[0].rows, everything(&machine, id)?);
        }
        assert!(remote.receive(&machine)?.is_none());
    }
    // The stories are of no use if they never reach the interesting cases.
    assert!(
        holes > 0 && moved > 0 && closed > 0,
        "{holes} {moved} {closed}"
    );
    Ok(())
}

#[test]
fn after_a_long_break_only_the_newest_page_is_sent() -> Result<()> {
    let b = Bench::new()?;
    let turn =
        |text: &str| -> Result<()> { b.answer(b.start(&[b.message(text)?])?, text).map(drop) };
    for n in 0..5 {
        turn(&format!("old {n}"))?;
    }
    let file = b.dir.path().join("remote");
    let mut remote = Remote::connect(Store::open(&file)?, 50)?;
    remote.follow(b.id)?;
    remote.receive(&b.store)?;
    assert_eq!(remote.stretches(b.id)?.len(), 1);
    drop(remote);
    for n in 0..100 {
        turn(&format!("new {n}"))?;
    }
    let mut remote = Remote::connect(Store::open(&file)?, 10)?;
    remote.follow(b.id)?;
    let batch = remote.receive(&b.store)?.unwrap();
    assert!(!batch.reset);
    assert_eq!(batch.feeds[0].rows.len(), 10);
    let held = remote.stretches(b.id)?;
    assert_eq!(held.len(), 2);
    assert_eq!(held[1].lo, Key::START);
    // One more change sends one more row, not the page again.
    b.message("later")?;
    let batch = remote.receive(&b.store)?.unwrap();
    assert_eq!(batch.feeds[0].rows.len(), 1);
    // A page can start only at a loaded part.
    let nowhere = Key {
        place: held[0].lo.place - 1,
        seq: 1,
    };
    assert!(remote.reader.older(b.id, nowhere, 10).is_err());
    assert!(remote.reader.older(b.id, held[0].lo, 0).is_err());
    Ok(())
}

#[test]
fn a_dialog_reads_as_a_conversation() -> Result<()> {
    let b = Bench::new()?;
    let first = b.message("first")?;
    let start = b.start(&[first])?;
    let second = b.message("second")?;
    b.switch()?;
    b.message("third")?;
    let show = || -> Result<Vec<String>> {
        Ok(everything(&b.store, b.id)?
            .into_iter()
            .map(|row| {
                let shown = match row.kind {
                    MessageKind::Message | MessageKind::Answer => row.text.unwrap(),
                    MessageKind::Switch => "agent".into(),
                    MessageKind::Notice => format!("{:?}", row.notice.unwrap()),
                };
                match row.status {
                    MessageStatus::Waiting => format!("waiting {shown}"),
                    _ => shown,
                }
            })
            .collect())
    };
    assert_eq!(
        show()?,
        [
            "agent",
            "first",
            "waiting second",
            "waiting agent",
            "waiting third"
        ]
    );
    let covers_up_to = b.answer(start, "one")?;
    b.start(&[second])?;
    b.commit(Event::Cancelled)?;
    let segment = b.dialog()?.segment;
    b.commit(Event::SummaryStarted {
        segment,
        covers_up_to,
    })?;
    b.commit(store::Entry {
        summary: Some("private".into()),
        ..Event::SummaryFinished { covers_up_to }.into()
    })?;
    assert_eq!(
        show()?,
        [
            "agent",
            "first",
            "one",
            "second",
            "Cancelled",
            "agent",
            "waiting third"
        ]
    );
    Ok(())
}

#[test]
fn a_copy_of_another_database_is_replaced() -> Result<()> {
    let (a, b) = (Bench::new()?, Bench::new()?);
    let mut remote = Remote::connect(Store::memory()?, 50)?;
    remote.follow(a.id)?;
    a.message("private to A")?;
    remote.receive(&a.store)?;
    let Remote { store, .. } = remote;
    let mut remote = Remote::connect(store, 50)?;
    assert!(remote.receive(&b.store)?.unwrap().reset);
    assert!(remote.store.held(a.id)?.is_none());
    assert!(remote.store.pieces(a.id)?.is_empty());
    assert_eq!(remote.store.dialogs()?[0].id, b.id);
    Ok(())
}

#[test]
fn a_failure_for_one_remote_is_not_a_line_for_everyone() -> Result<()> {
    let b = Bench::new()?;
    let failure = || Event::ProviderFailed {
        provider: "local".into(),
        error: ProviderError::Unavailable,
        retry_at: None,
    };
    b.commit(store::Entry {
        recipients: Recipients::Only(vec![Recipient::Remote(Uuid::new_v4())]),
        ..failure().into()
    })?;
    assert_eq!(everything(&b.store, b.id)?.len(), 1);
    b.commit(failure())?;
    assert!(matches!(
        &everything(&b.store, b.id)?[1].notice,
        Some(Notice::ProviderFailed { .. })
    ));
    Ok(())
}
