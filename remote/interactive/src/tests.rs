use super::*;
use meissa_client::{Body, Key, Notice, Segment, Status, WAITING};
use uuid::Uuid;

const DIALOG: Uuid = Uuid::from_u128(1);

fn row(id: u128, place: i64, status: Status, body: Body) -> MessageRow {
    MessageRow {
        key: Key { place, seq: place },
        id: Uuid::from_u128(id),
        status,
        body,
    }
}

fn done(place: i64, body: Body) -> MessageRow {
    row(place as u128, place, Status::Done, body)
}

fn answer(attempt: u128, place: i64, text: &str) -> MessageRow {
    row(attempt, place, Status::Done, Body::Answer(text.into()))
}

fn draft(attempt: u128, text: &str) -> MessageRow {
    let body = Body::Answer(text.into());
    row(attempt, WAITING - 1, Status::Working, body)
}

fn show(rows: &[&MessageRow]) -> Vec<MessageRow> {
    rows.iter().map(|row| (*row).clone()).collect()
}

fn printed(shown: &[MessageRow], next: &[MessageRow]) -> Vec<String> {
    let changes = news(DIALOG, shown, next).into_iter();
    changes
        .map(|change| match change {
            Change::Draft { text, .. } => format!("+{text}"),
            Change::Answer { text, previous, .. } => format!("{text} after '{previous}'"),
            Change::Row { row, .. } => format!("{:?}", row.status),
            other => format!("{other:?}"),
        })
        .collect()
}

#[test]
fn an_answer_is_printed_once_however_its_pieces_arrive() {
    let question = done(3, Body::Message("q".into()));
    let start = show(&[&question]);
    let part = show(&[&question, &draft(10, "при")]);
    let more = show(&[&question, &draft(10, "приве")]);
    let end = show(&[&question, &answer(10, 7, "привет")]);
    assert_eq!(printed(&start, &part), ["+при"]);
    assert_eq!(printed(&part, &more), ["+ве"]);
    assert_eq!(printed(&more, &end), ["привет after 'приве'"]);
    // Nobody saw a draft.
    assert_eq!(printed(&start, &end), ["привет after ''"]);
    assert!(printed(&end, &end).is_empty());
    // One look skipped the end of an answer and the start of the next.
    let next = show(&[&question, &answer(10, 7, "привет"), &draft(20, "да")]);
    assert_eq!(printed(&more, &next), ["привет after 'приве'", "+да"]);
    // The text of a failed attempt does not count for its successor.
    let failed = done(8, Body::Notice(Notice::Cancelled));
    let after = show(&[&question, &failed, &answer(20, 9, "привет")]);
    assert_eq!(printed(&part, &after), ["Done", "привет after ''"]);
}

#[test]
fn rows_loaded_above_and_waiting_commands_are_not_news() {
    let agent = |status| {
        let segment = Segment {
            id: Uuid::nil(),
            agent: "next".into(),
        };
        let place = match status {
            Status::Waiting => WAITING + 9,
            _ => 12,
        };
        row(9, place, status, Body::Agent(segment))
    };
    let new = answer(1, 8, "new");
    let shown = show(&[&new]);
    let older = show(&[&answer(2, 4, "old"), &new, &agent(Status::Waiting)]);
    assert!(printed(&shown, &older).is_empty());
    assert!(!happened(&agent(Status::Waiting)));
    let switched = show(&[&answer(2, 4, "old"), &new, &agent(Status::Done)]);
    assert_eq!(printed(&older, &switched), ["Done"]);
    assert!(happened(&agent(Status::Done)));
}
