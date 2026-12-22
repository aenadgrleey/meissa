use super::Reply;
use dialog_events::{DialogEvent as Event, DialogId, Envelope, EventId};
use std::collections::{HashMap, HashSet, VecDeque};

pub enum Change {
    Selected(DialogId),
    Directory(super::Directory),
    Reply(Reply),
    Event(Envelope),
    Answer {
        dialog: DialogId,
        text: String,
        previous: String,
    },
    Error(String),
}

struct Answer {
    start: EventId,
    text: String,
}

#[derive(Default)]
pub struct State {
    pub selected: Option<DialogId>,
    pub(super) dialogs: HashSet<DialogId>,
    answers: HashMap<DialogId, Answer>,
}

impl State {
    pub fn draft(&self, id: DialogId) -> Option<&str> {
        self.answers.get(&id).map(|a| a.text.as_str())
    }

    /// A successful selection changes only this Remote. A late delta must never
    /// reopen an answer or attach itself to the next turn in the same dialog.
    pub fn reduce(&mut self, change: Change) -> Option<Change> {
        if let Change::Reply(Reply::History(items)) = change {
            return Some(Change::Reply(Reply::History(history(items))));
        }
        if let Change::Event(Envelope {
            dialog,
            event: Event::Answer { text },
            ..
        }) = change
        {
            let previous = self
                .answers
                .remove(&dialog)
                .map(|a| a.text)
                .unwrap_or_default();
            return Some(Change::Answer {
                dialog,
                text,
                previous,
            });
        }
        match &change {
            Change::Directory(list) | Change::Reply(Reply::Directory(list)) => {
                self.dialogs = list.dialogs.iter().map(|(id, _)| *id).collect();
            }
            Change::Reply(Reply::Selected(id)) => {
                // Creation returns the new ID before the directory update arrives.
                self.dialogs.insert(*id);
                self.selected = Some(*id);
            }
            Change::Selected(id) => self.selected = Some(*id),
            Change::Reply(Reply::Submitted) => return None,
            Change::Event(envelope) => {
                let id = envelope.dialog;
                match &envelope.event {
                    Event::Created(_) => {
                        self.dialogs.insert(id);
                        return None;
                    }
                    Event::AnswerStarted { .. } => {
                        self.answers.insert(
                            id,
                            Answer {
                                start: envelope.id,
                                text: String::new(),
                            },
                        );
                    }
                    Event::AnswerDelta { text } => {
                        let answer = self.answers.get_mut(&id)?;
                        if envelope.caused_by != Some(answer.start) {
                            return None;
                        }
                        answer.text.push_str(text);
                    }
                    Event::Cancelled
                    | Event::Failed(_)
                    | Event::Uncertain(_)
                    | Event::DeliveryUncertain { .. }
                    | Event::SendStopped
                    | Event::ProviderFailed { .. } => {
                        self.answers.remove(&id);
                    }
                    Event::SummaryStarted { .. }
                    | Event::SummaryFinished { .. }
                    | Event::Switched
                    | Event::CommandRejected { .. }
                    | Event::CommandFailed { .. }
                    | Event::ResumeProvider(_) => {}
                    _ => return None,
                }
            }
            _ => {}
        }
        Some(change)
    }
}

/// Show each agent at activation. Switch requests can be queued several turns
/// before Switched or SummaryFinished. Reading history never issues commands.
pub fn history(events: impl IntoIterator<Item = Event>) -> Vec<Event> {
    let mut switches = VecDeque::new();
    let mut items = Vec::new();
    for event in events {
        match event {
            Event::Switch(_) => switches.push_back((event, Vec::new())),
            Event::Message(..) => {
                if let Some((_, messages)) = switches.back_mut() {
                    messages.push(event);
                } else {
                    items.push(event);
                }
            }
            Event::Switched | Event::SummaryFinished { .. } => {
                if let Some((switch, messages)) = switches.pop_front() {
                    items.push(switch);
                    items.extend(messages);
                }
            }
            Event::Created(_)
            | Event::Answer { .. }
            | Event::CommandRejected { .. }
            | Event::CommandFailed { .. }
            | Event::DeliveryUncertain { .. }
            | Event::Failed(_)
            | Event::Uncertain(_)
            | Event::SendStopped
            | Event::ProviderFailed { .. }
            | Event::Cancelled => items.push(event),
            _ => {}
        }
    }
    // Keep queued messages visible even if their new agent is not active yet.
    for (_, messages) in switches {
        items.extend(messages);
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Effect, Intent, Interaction};
    use dialog_events::Segment;
    use uuid::Uuid;

    fn event(dialog: DialogId, id: EventId, caused_by: Option<EventId>, event: Event) -> Change {
        Change::Event(Envelope {
            id,
            dialog,
            event,
            caused_by,
            created_at: 1,
            owner_machine: Uuid::from_u128(8),
            recipients: Default::default(),
        })
    }

    #[test]
    fn an_intent_targets_the_selection_at_dispatch_time() {
        let mut state = State::default();
        assert!(state.decide(Intent::Cancel).is_err());
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        state.reduce(Change::Reply(Reply::Selected(first)));
        let effect = state
            .decide(Intent::SwitchAgent("reviewer".into()))
            .unwrap();
        state.reduce(Change::Reply(Reply::Selected(second)));
        assert!(
            matches!(effect, Effect::Machine(Interaction::SwitchAgent(id, name)) if id==first && name=="reviewer")
        );
        state.reduce(Change::Error("Unknown dialog".into()));
        assert!(
            matches!(state.decide(Intent::Cancel).unwrap(), Effect::Machine(Interaction::Cancel(id)) if id==second)
        );
    }

    #[test]
    fn late_fragments_cannot_reopen_or_overwrite_another_answer() {
        let mut state = State::default();
        let id = Uuid::new_v4();
        let start = |turn| {
            event(
                id,
                turn,
                None,
                Event::AnswerStarted {
                    segment: Uuid::new_v4(),
                    messages: vec![],
                },
            )
        };
        let delta = |turn| {
            event(
                id,
                Uuid::new_v4(),
                Some(turn),
                Event::AnswerDelta {
                    text: "пр".into()
                },
            )
        };
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        state.reduce(start(a));
        state.reduce(delta(a));
        assert_eq!(state.draft(id), Some("пр"));
        let done = state.reduce(event(
            id,
            Uuid::new_v4(),
            Some(a),
            Event::Answer {
                text: "привет".into(),
            },
        ));
        assert!(
            matches!(done, Some(Change::Answer{text,previous,..}) if text=="привет" && previous=="пр")
        );
        assert!(state.reduce(delta(a)).is_none());
        state.reduce(start(b));
        assert!(state.reduce(delta(a)).is_none());
        assert_eq!(state.draft(id), Some(""));
        state.reduce(event(id, Uuid::new_v4(), Some(b), Event::Cancelled));
        assert!(state.draft(id).is_none());
    }

    #[test]
    fn history_shows_agents_only_after_the_switch_takes_effect() {
        let switch = |agent: &str| {
            Event::Switch(Segment {
                id: Uuid::new_v4(),
                agent: agent.into(),
            })
        };
        let items = history([
            switch("next"),
            Event::Message(Uuid::new_v4(), "second".into()),
            switch("back"),
            Event::Answer {
                text: "first".into(),
            },
            Event::SummaryFinished {
                covers_up_to: Uuid::new_v4(),
            },
            Event::Switched,
            switch("pending"),
            Event::Message(Uuid::new_v4(), "waiting".into()),
        ]);
        assert!(matches!(&items[..], [
                Event::Answer { .. }, Event::Switch(a), Event::Message(_, second),
                Event::Switch(b), Event::Message(_, waiting)
            ] if a.agent == "next" && second == "second" && b.agent == "back" && waiting == "waiting"));
    }
}
