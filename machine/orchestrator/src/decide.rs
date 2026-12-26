//! Machine scheduling rules. The caller supplies open work, task ownership and time.
use crate::{
    DialogId, EventId,
    dialog::{Command, Dialog},
    scheduling::State,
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
    for open in state.dialogs {
        let actions = decide_dialog(open.dialog, open.active, open.startup);
        effects.extend(
            actions
                .into_iter()
                .map(|action| Effect::Dialog(open.id, action)),
        );
    }
    effects
}

/// Resolve every cancellation against the task that exists before new work starts.
fn decide_dialog(dialog: &Dialog, active: bool, startup: bool) -> Vec<DialogEffect> {
    let mut effects = Vec::new();
    if startup && let Some(command) = dialog.accepted_cancel {
        // Losing the task is not evidence that the provider stopped.
        effects.push(DialogEffect::FailCancel(command));
    }
    // The task can finish between this snapshot and execution. Resolve each
    // request against the live task before dispatching any new batch.
    effects.extend(dialog.cancels.iter().copied().map(DialogEffect::Cancel));
    if !active {
        effects.extend(decide_dispatch(dialog, startup));
    }
    effects
}

// A provider result or a switch changes the snapshot. Only the first batch is eligible.
fn decide_dispatch(dialog: &Dialog, startup: bool) -> Option<DialogEffect> {
    // On restart, check an uncertain attempt once even if the dialog was blocked.
    if dialog.attempt.is_some() && (startup || !dialog.blocked) {
        return Some(DialogEffect::Reconcile);
    }
    if dialog.blocked {
        return None;
    }
    let first = dialog.queue.first()?;
    match first.command {
        Command::Switch if dialog.answer.is_none() => Some(DialogEffect::Switch(first.id)),
        _ if dialog.stop_pending || dialog.profile_stopped => Some(DialogEffect::Stop),
        _ if dialog.profile_paused => None,
        Command::Switch => Some(DialogEffect::Summarize(first.id)),
        Command::Message(_) => {
            let ids = dialog.queue.iter().map_while(|p| match p.command {
                Command::Message(id) => Some(id),
                Command::Switch => None,
            });
            Some(DialogEffect::Send(ids.collect()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog::{Mark, Pending};

    fn dialog(commands: &[Command]) -> Dialog {
        let queue = commands.iter().zip(1..).map(|(command, seq)| Pending {
            seq,
            id: Uuid::new_v4(),
            command: *command,
            working: false,
        });
        Dialog {
            queue: queue.collect(),
            ..Default::default()
        }
    }

    fn message() -> Command {
        Command::Message(Uuid::new_v4())
    }

    fn mark() -> Option<Mark> {
        Some(Mark {
            seq: 1,
            id: Uuid::new_v4(),
        })
    }

    #[test]
    fn live_task_owns_the_dialog_before_and_after_the_start_record() {
        let mut d = dialog(&[message()]);
        assert!(decide_dialog(&d, true, false).is_empty());
        d.attempt = mark();
        assert!(decide_dialog(&d, true, false).is_empty());
        assert_eq!(decide_dialog(&d, false, false), [DialogEffect::Reconcile]);
    }

    #[test]
    fn restart_only_bypasses_a_block_for_reconciliation() {
        let mut d = dialog(&[message()]);
        d.blocked = true;
        assert!(decide_dialog(&d, false, true).is_empty());
        d.attempt = mark();
        assert_eq!(decide_dialog(&d, false, true), [DialogEffect::Reconcile]);
        assert!(decide_dialog(&d, false, false).is_empty());
        d.blocked = false;
        assert_eq!(decide_dialog(&d, false, false), [DialogEffect::Reconcile]);
    }

    #[test]
    fn provider_pause_only_prevents_new_submissions() {
        let mut messages = dialog(&[message()]);
        messages.profile_paused = true;
        assert!(decide_dialog(&messages, false, false).is_empty());
        let mut d = dialog(&[Command::Switch]);
        d.profile_paused = true;
        assert_eq!(
            decide_dialog(&d, false, false),
            [DialogEffect::Switch(d.queue[0].id)]
        );
        d.answer = mark();
        assert!(decide_dialog(&d, false, false).is_empty());
        d.attempt = mark();
        assert_eq!(decide_dialog(&d, false, false), [DialogEffect::Reconcile]);
    }

    #[test]
    fn a_closed_profile_stops_unsent_work_but_not_a_plain_switch() {
        for (stop_pending, profile_stopped) in [(true, false), (false, true)] {
            let mut d = dialog(&[message()]);
            (d.stop_pending, d.profile_stopped) = (stop_pending, profile_stopped);
            assert_eq!(decide_dialog(&d, false, false), [DialogEffect::Stop]);
            d.queue[0].command = Command::Switch;
            assert_eq!(
                decide_dialog(&d, false, false),
                [DialogEffect::Switch(d.queue[0].id)]
            );
        }
    }

    #[test]
    fn multiple_cancellations_cannot_retarget_queued_work() {
        let [first, second, queued] = [1, 2, 3].map(Uuid::from_u128);
        let mut d = dialog(&[Command::Message(queued)]);
        d.cancels = vec![first, second];
        let cancels = [DialogEffect::Cancel(first), DialogEffect::Cancel(second)];
        assert_eq!(decide_dialog(&d, true, false), cancels);
        let effects = decide_dialog(&d, false, false);
        assert_eq!(effects[..2], cancels);
        assert_eq!(effects[2..], [DialogEffect::Send(vec![queued])]);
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
