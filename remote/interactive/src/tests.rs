use super::*;
use meissa_client::{Key, MessageKind, MessageStatus, Notice, WAITING};
use uuid::Uuid;

const DIALOG: Uuid = Uuid::from_u128(1);

fn row(id: u128, place: i64, status: MessageStatus, kind: MessageKind) -> Message {
    Message {
        key: Key { place, seq: place },
        id: Uuid::from_u128(id),
        dialog: DIALOG,
        kind,
        status,
        text: None,
        segment: None,
        agent: None,
        notice: None,
    }
}

fn answer(attempt: u128, place: i64, text: &str) -> Message {
    Message {
        text: Some(text.into()),
        ..row(attempt, place, MessageStatus::Done, MessageKind::Answer)
    }
}

fn draft(attempt: u128, text: &str) -> Message {
    Message {
        status: MessageStatus::Working,
        ..answer(attempt, WAITING - 1, text)
    }
}

fn show(rows: &[&Message]) -> Vec<Message> {
    rows.iter().map(|row| (*row).clone()).collect()
}

fn printed(shown: &[Message], next: &[Message]) -> Vec<String> {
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
    let question = row(3, 3, MessageStatus::Done, MessageKind::Message);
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
    let failed = Message {
        notice: Some(Notice::Cancelled),
        ..row(8, 8, MessageStatus::Done, MessageKind::Notice)
    };
    let after = show(&[&question, &failed, &answer(20, 9, "привет")]);
    assert_eq!(printed(&part, &after), ["Done", "привет after ''"]);
}

#[test]
fn rows_loaded_above_and_waiting_commands_are_not_news() {
    let agent = |status| {
        let place = match status {
            MessageStatus::Waiting => WAITING + 9,
            _ => 12,
        };
        row(9, place, status, MessageKind::Switch)
    };
    let new = answer(1, 8, "new");
    let shown = show(&[&new]);
    let older = show(&[&answer(2, 4, "old"), &new, &agent(MessageStatus::Waiting)]);
    assert!(printed(&shown, &older).is_empty());
    assert!(!happened(&agent(MessageStatus::Waiting)));
    let switched = show(&[&answer(2, 4, "old"), &new, &agent(MessageStatus::Done)]);
    assert_eq!(printed(&older, &switched), ["Done"]);
    assert!(happened(&agent(MessageStatus::Done)));
}
