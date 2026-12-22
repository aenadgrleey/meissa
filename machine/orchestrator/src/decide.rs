//! Machine scheduling rules. The caller supplies task ownership, time and projected facts.
use crate::{
    DialogId, EventId,
    projection::{Command, Pending},
    scheduling::{DialogState, State},
};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DialogEffect {
    Cancel(EventId),
    FailCancel(EventId),
    Reconcile,
    Stop,
    Switch(EventId),
    Summarize(EventId),
    Send(Vec<Uuid>),
}

pub(crate) enum Effect {
    Dialog(DialogId, DialogEffect),
    ResumeProvider { provider: String, deadline: i64 },
}

pub(crate) fn decide(state: State<'_>) -> Vec<Effect> {
    let mut effects = Vec::new();
    if let Some((provider, at)) = state.deadline
        && at <= state.now
    {
        effects.push(Effect::ResumeProvider {
            provider: provider.to_owned(),
            deadline: at,
        });
    }
    for dialog in state.dialogs {
        let actions = decide_dialog(&dialog.state, dialog.pending());
        effects.extend(
            actions
                .into_iter()
                .map(|action| Effect::Dialog(dialog.id, action)),
        );
    }
    effects
}

/// Resolve every cancellation against the task that exists before new work starts.
fn decide_dialog<'a>(
    state: &DialogState<'_>,
    pending: impl IntoIterator<Item = &'a Pending>,
) -> Vec<DialogEffect> {
    let mut effects = decide_cancellation(state);
    if !state.active {
        effects.extend(decide_dispatch(state, pending.into_iter()));
    }
    effects
}

fn decide_cancellation(state: &DialogState<'_>) -> Vec<DialogEffect> {
    let mut effects = Vec::new();
    if state.startup
        && let Some(command) = state.accepted_cancel
    {
        // Losing the task is not evidence that the provider stopped.
        effects.push(DialogEffect::FailCancel(command));
    }
    // The task can finish between this snapshot and execution. Resolve each
    // request against the live task before dispatching any new batch.
    effects.extend(
        state
            .pending_cancels
            .iter()
            .copied()
            .map(DialogEffect::Cancel),
    );
    effects
}

// A provider result or a switch changes the snapshot. Only the first batch is eligible.
fn decide_dispatch<'a>(
    state: &DialogState<'_>,
    pending: impl Iterator<Item = &'a Pending>,
) -> Option<DialogEffect> {
    // On restart, check an uncertain attempt once even if the dialog was blocked.
    if state.unfinished && (state.startup || !state.blocked) {
        return Some(DialogEffect::Reconcile);
    }
    if state.blocked {
        return None;
    }

    let mut pending = pending.peekable();
    let first = pending.peek()?;
    match &first.command {
        Command::Switch(_) if !state.has_answer => Some(DialogEffect::Switch(first.id)),
        _ if state.send_stopped => Some(DialogEffect::Stop),
        _ if state.provider_paused => None,
        Command::Switch(_) => Some(DialogEffect::Summarize(first.id)),
        Command::Message(..) => {
            let ids = pending
                .map_while(|e| match &e.command {
                    Command::Message(id) => Some(*id),
                    _ => None,
                })
                .collect();
            Some(DialogEffect::Send(ids))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Envelope, Event, projection::Projection};
    fn pending(command: Command) -> Pending {
        Pending {
            seq: 1,
            id: Uuid::new_v4(),
            command,
        }
    }
    use anyhow::Result;

    fn envelope(event: Event) -> Envelope {
        Envelope {
            id: Uuid::new_v4(),
            dialog: Uuid::from_u128(1),
            owner_machine: Uuid::from_u128(2),
            recipients: Default::default(),
            created_at: 0,
            caused_by: None,
            event,
        }
    }

    fn switch() -> Envelope {
        envelope(Event::Switch(crate::Segment {
            id: Uuid::new_v4(),
            agent: "next".into(),
        }))
    }

    #[test]
    fn effects_follow_the_queue_across_switches() -> Result<()> {
        let [a, b, c, d] = [1, 2, 3, 4].map(Uuid::from_u128);
        let segment = Uuid::new_v4();
        let created = envelope(Event::Created(crate::Segment {
            id: segment,
            agent: "first".into(),
        }));
        let message = |id| envelope(Event::Message(id, "text".into()));
        let first = message(a);
        let cause = first.id;
        let switch = switch();
        let command = switch.id;
        let mut p = Projection::default();
        let mut seq = 0;
        let mut record = |envelope| {
            seq += 1;
            crate::Record { seq, envelope }
        };
        for input in [created, first, message(b), message(c), switch, message(d)] {
            p.apply(record(input))?;
        }

        let state = DialogState::default();
        assert_eq!(
            decide_dialog(&state, p.pending()),
            [DialogEffect::Send(vec![a, b, c])]
        );
        assert_eq!(p.message_batch(&[a, b, c])?.cause, cause);
        assert!(p.message_batch(&[b, a, c]).is_err());
        p.apply(record(envelope(Event::AnswerStarted {
            segment,
            messages: vec![a, b, c],
        })))?;
        let answer = envelope(Event::Answer { text: "ok".into() });
        let covers_up_to = answer.id;
        p.apply(record(answer))?;
        let answered = DialogState {
            has_answer: true,
            ..Default::default()
        };
        assert_eq!(
            decide_dialog(&answered, p.pending()),
            [DialogEffect::Summarize(command)]
        );

        p.apply(record(envelope(Event::SummaryStarted {
            segment,
            covers_up_to,
        })))?;
        p.apply(record(envelope(Event::SummaryFinished { covers_up_to })))?;
        assert_eq!(
            decide_dialog(&state, p.pending()),
            [DialogEffect::Send(vec![d])]
        );
        assert!(decide_dialog(&state, &[]).is_empty());
        Ok(())
    }

    #[test]
    fn live_task_owns_the_dialog_before_and_after_the_start_record() {
        let mut state = DialogState {
            active: true,
            ..Default::default()
        };
        let queue = [pending(Command::Message(Uuid::new_v4()))];
        assert!(decide_dialog(&state, &queue).is_empty());
        state.unfinished = true;
        assert!(decide_dialog(&state, &queue).is_empty());
        state.active = false;
        assert_eq!(decide_dialog(&state, &queue), [DialogEffect::Reconcile]);
    }

    #[test]
    fn restart_only_bypasses_a_block_for_reconciliation() {
        let mut state = DialogState {
            blocked: true,
            startup: true,
            ..Default::default()
        };
        let queue = [pending(Command::Message(Uuid::new_v4()))];
        assert!(decide_dialog(&state, &queue).is_empty());
        state.unfinished = true;
        assert_eq!(decide_dialog(&state, &queue), [DialogEffect::Reconcile]);
        state.startup = false;
        assert!(decide_dialog(&state, &queue).is_empty());
        state.blocked = false;
        assert_eq!(decide_dialog(&state, &queue), [DialogEffect::Reconcile]);
    }

    #[test]
    fn provider_pause_only_prevents_new_submissions() {
        let switches = [pending(Command::Switch(crate::Segment {
            id: Uuid::new_v4(),
            agent: "next".into(),
        }))];
        let messages = [pending(Command::Message(Uuid::new_v4()))];
        let mut state = DialogState {
            provider_paused: true,
            ..Default::default()
        };
        assert_eq!(
            decide_dialog(&state, &switches),
            [DialogEffect::Switch(switches[0].id)]
        );
        assert!(decide_dialog(&state, &messages).is_empty());
        state.has_answer = true;
        assert!(decide_dialog(&state, &switches).is_empty());
        state.unfinished = true;
        assert_eq!(decide_dialog(&state, &switches), [DialogEffect::Reconcile]);
    }

    #[test]
    fn multiple_cancellations_cannot_retarget_queued_work() {
        let [first, second, message] = [1, 2, 3].map(Uuid::from_u128);
        let pending = [pending(Command::Message(message))];
        let mut state = DialogState {
            active: true,
            pending_cancels: &[first, second],
            ..Default::default()
        };
        assert_eq!(
            decide_dialog(&state, &pending),
            [DialogEffect::Cancel(first), DialogEffect::Cancel(second)]
        );
        state.active = false;
        assert_eq!(
            decide_dialog(&state, &pending),
            [
                DialogEffect::Cancel(first),
                DialogEffect::Cancel(second),
                DialogEffect::Send(vec![message])
            ]
        );
    }

    #[test]
    fn a_provider_pause_expires_at_the_deadline() {
        let at = |now| {
            decide(State {
                dialogs: vec![],
                deadline: Some(("main", 101)),
                now,
            })
        };
        assert!(at(100).is_empty());
        for now in [101, 102] {
            assert!(
                matches!(at(now).as_slice(), [Effect::ResumeProvider {provider, deadline:101}] if provider == "main")
            );
        }
    }
}
