//! The only writer of the projection tables. Each event is a query or two.
//! It runs in the transaction that adds the event to the journal, so a
//! mismatch with the tables rejects the event itself.
use super::profiles;
use crate::{Event, ProviderError, Recipients, Record, policy};
use anyhow::{Context, Result, ensure};
use dialog_events::rows::{Notice, WAITING};
use rusqlite::{OptionalExtension, Params, Transaction, params};

pub(super) fn reduce(tx: &Transaction<'_>, record: &Record) -> Result<()> {
    profiles::apply(tx, record)?;
    stop_unsent(tx, &record.envelope.event)?;

    let seq = record.seq;
    let id = record.envelope.id.to_string();
    let dialog = record.envelope.dialog.to_string();
    let cause = record.envelope.caused_by.map(|id| id.to_string());
    match &record.envelope.event {
        Event::Created(segment) => {
            let (segment, agent) = (segment.id.to_string(), &segment.agent);
            run(
                tx,
                "INSERT INTO dialogs(id,created,version,segment,agent) VALUES(?1,?2,?2,?3,?4)",
                params![dialog, seq, segment, agent],
            )?;
            run(
                tx,
                "INSERT INTO messages(seq,version,place,dialog,id,kind,status,segment,agent)
                 VALUES(?1,?1,?1,?2,?3,'switch','done',?4,?5)",
                params![seq, dialog, id, segment, agent],
            )?;
        }
        Event::Message(message, text) => {
            run(
                tx,
                "INSERT INTO messages(seq,version,place,dialog,id,kind,status,text)
                 VALUES(?1,?1,?2,?3,?4,'message','waiting',?5)",
                params![seq, WAITING + seq, dialog, message.to_string(), text],
            )?;
            stop_incoming(tx, &dialog)?;
        }
        Event::Switch(segment) => {
            run(
                tx,
                "INSERT INTO messages(seq,version,place,dialog,id,kind,status,segment,agent)
                 VALUES(?1,?1,?2,?3,?4,'switch','waiting',?5,?6)",
                params![
                    seq,
                    WAITING + seq,
                    dialog,
                    id,
                    segment.id.to_string(),
                    segment.agent
                ],
            )?;
            stop_incoming(tx, &dialog)?;
        }
        Event::AnswerStarted { segment, messages } => {
            start(tx, &dialog, seq, &id, &segment.to_string())?;
            ensure!(!messages.is_empty(), "Empty answer batch");
            for message in messages {
                take_next(tx, seq, &dialog, "message", Some(&message.to_string()))?;
            }
        }
        Event::SummaryStarted {
            segment,
            covers_up_to,
        } => {
            start(tx, &dialog, seq, &id, &segment.to_string())?;
            check_summary(tx, &dialog, &covers_up_to.to_string())?;
            take_next(tx, seq, &dialog, "switch", None)?;
        }
        Event::Answer { text } => {
            // The answer must name the exact attempt whose messages it closes.
            one(
                tx,
                "UPDATE dialogs SET last_start=attempt,attempt=NULL,attempt_id=NULL,
                 answer=?1,answer_id=?2,blocked=0 WHERE id=?3 AND attempt_id=?4",
                params![seq, id, dialog, cause],
            )
            .context("Answer without a matching start")?;
            let closed = tx
                .prepare_cached(
                    "UPDATE messages SET status='done',version=?1,answer=?1,
                     segment=(SELECT segment FROM dialogs WHERE id=?2)
                     WHERE dialog=?2 AND status='working' AND kind='message'",
                )?
                .execute(params![seq, dialog])?;
            ensure!(closed > 0, "Answer without a matching start");
            // The row keeps the ID its unfinished text was shown under.
            run(
                tx,
                "INSERT INTO messages(seq,version,place,dialog,id,kind,status,text,answer,segment)
                 SELECT ?1,?1,?1,id,?2,'answer','done',?3,?1,segment FROM dialogs WHERE id=?4",
                params![seq, cause, text, dialog],
            )?;
        }
        Event::SummaryFinished { covers_up_to } => {
            check_summary(tx, &dialog, &covers_up_to.to_string())?;
            one(
                tx,
                "UPDATE dialogs SET summary=? WHERE id=? AND attempt IS NOT NULL",
                params![id, dialog],
            )
            .context("Summary without a matching start")?;
            switch(tx, seq, &dialog, "working")?;
        }
        Event::Switched => switch(tx, seq, &dialog, "waiting")?,
        Event::ProviderFailed {
            provider,
            error,
            retry_at,
        } => {
            pause(tx, seq, provider, error, *retry_at)?;
            // With an unknown delivery keep the exact selection for a later check.
            // A definite rejection returns every message to the queue.
            if !matches!(error, ProviderError::DeliveryUnknown) {
                finish(tx, seq, &dialog, "waiting")?;
            }
            let blocked = !policy::shared(error)
                || matches!(
                    error,
                    ProviderError::UsageLimitReached { .. } | ProviderError::AuthenticationRequired
                );
            block(tx, &dialog, blocked)?;
        }
        Event::Cancelled => {
            // Cancelled messages are closed. A cancelled summary keeps its switch.
            let answering = tx
                .prepare_cached(
                    "SELECT 1 FROM messages WHERE dialog=? AND status='working' AND kind='message'",
                )?
                .exists([&dialog])?;
            if answering {
                finish(tx, seq, &dialog, "cancelled")?;
            } else {
                finish(tx, seq, &dialog, "waiting")?;
                block(tx, &dialog, true)?;
            }
            close_cancel(tx, cause)?;
        }
        Event::DeliveryUncertain { .. } => block(tx, &dialog, true)?,
        Event::SendStopped => one(
            tx,
            "UPDATE dialogs SET blocked=1,stop_pending=0 WHERE id=?",
            [&dialog],
        )?,
        Event::Retry => one(
            tx,
            "UPDATE dialogs SET blocked=0,stop_pending=0 WHERE id=?",
            [&dialog],
        )?,
        Event::Cancel => run(
            tx,
            "INSERT INTO cancels(seq,dialog,id,accepted) VALUES(?,?,?,0)",
            params![seq, dialog, id],
        )?,
        Event::CommandAccepted => run(tx, "UPDATE cancels SET accepted=1 WHERE id=?", [cause])?,
        Event::CommandRejected { .. } | Event::CommandFailed { .. } => close_cancel(tx, cause)?,
        Event::ResumeProvider(provider) => {
            run(
                tx,
                "DELETE FROM provider_pauses WHERE provider=?",
                [provider],
            )?;
            // A Remote may see a different subset of failures. Retain the
            // individual sources until a resume visible to everyone.
            if record.envelope.recipients == Recipients::InScope {
                run(tx, "DELETE FROM pause_sources WHERE provider=?", [provider])?;
            } else {
                run(
                    tx,
                    "INSERT INTO pause_sources VALUES(?,?)",
                    params![seq, provider],
                )?;
            }
        }
        Event::AuthProfile(_) | Event::AgentConfigurationChanged { .. } => {}
        Event::AnswerDelta { .. }
        | Event::ToolCallStarted { .. }
        | Event::ToolCallFinished { .. } => {
            anyhow::bail!("Ephemeral event in the journal")
        }
    }
    if let Some(notice) = notice(&record.envelope.event)
        && record.envelope.recipients == Recipients::InScope
    {
        run(
            tx,
            "INSERT INTO messages(seq,version,place,dialog,id,kind,status,notice)
             VALUES(?1,?1,?1,?2,?3,'notice','done',?4)",
            params![seq, dialog, id, serde_json::to_string(&notice)?],
        )?;
    }
    run(
        tx,
        "UPDATE dialogs SET version=? WHERE id=?",
        params![seq, dialog],
    )
}

/// Events that people see as a line in the dialog.
fn notice(event: &Event) -> Option<Notice> {
    Some(match event {
        Event::CommandRejected { reason } => Notice::CancelRejected(*reason),
        Event::CommandFailed { reason } => Notice::CancelFailed(*reason),
        Event::Cancelled => Notice::Cancelled,
        Event::DeliveryUncertain { .. } => Notice::DeliveryUncertain,
        Event::SendStopped => Notice::SendStopped,
        Event::ProviderFailed {
            provider,
            error,
            retry_at,
        } => Notice::ProviderFailed {
            provider: provider.clone(),
            error: error.clone(),
            retry_at: *retry_at,
        },
        _ => return None,
    })
}

fn run(tx: &Transaction<'_>, sql: &str, params: impl Params) -> Result<()> {
    tx.prepare_cached(sql)?.execute(params)?;
    Ok(())
}

fn one(tx: &Transaction<'_>, sql: &str, params: impl Params) -> Result<()> {
    let changed = tx.prepare_cached(sql)?.execute(params)?;
    ensure!(changed == 1, "Event does not match the dialog");
    Ok(())
}

fn block(tx: &Transaction<'_>, dialog: &str, blocked: bool) -> Result<()> {
    one(
        tx,
        "UPDATE dialogs SET blocked=? WHERE id=?",
        params![blocked, dialog],
    )
}

fn start(tx: &Transaction<'_>, dialog: &str, seq: i64, id: &str, segment: &str) -> Result<()> {
    one(
        tx,
        "UPDATE dialogs SET attempt=?,attempt_id=? WHERE id=? AND segment=? AND attempt IS NULL",
        params![seq, id, dialog, segment],
    )
    .context("Wrong segment or overlapping batch")
}

/// Only the oldest waiting command can start, whatever was queued after it.
fn take_next(
    tx: &Transaction<'_>,
    start: i64,
    dialog: &str,
    kind: &str,
    id: Option<&str>,
) -> Result<()> {
    one(
        tx,
        "UPDATE messages SET status='working',place=?4,version=?4 WHERE kind=?2 AND id=coalesce(?3,id) AND seq=
         (SELECT min(seq) FROM messages WHERE dialog=?1 AND status='waiting')",
        params![dialog, kind, id, start],
    )
    .context("Batch differs from the queue")
}

/// Close the attempt and give its messages their next status. Messages that
/// wait again go back to the end.
fn finish(tx: &Transaction<'_>, seq: i64, dialog: &str, status: &str) -> Result<()> {
    run(
        tx,
        "UPDATE messages SET status=?1,version=?2,
         place=CASE WHEN ?1='waiting' THEN ?3+seq ELSE place END
         WHERE dialog=?4 AND status='working'",
        params![status, seq, WAITING, dialog],
    )?;
    one(
        tx,
        "UPDATE dialogs SET attempt=NULL,attempt_id=NULL WHERE id=?",
        [dialog],
    )
}

fn check_summary(tx: &Transaction<'_>, dialog: &str, covers_up_to: &str) -> Result<()> {
    ensure!(
        tx.prepare_cached("SELECT 1 FROM dialogs WHERE id=? AND answer_id=?")?
            .exists([dialog, covers_up_to])?,
        "Unexpected summary boundary"
    );
    Ok(())
}

/// Activate the next agent. Its segment starts without history of its own.
fn switch(tx: &Transaction<'_>, at: i64, dialog: &str, status: &str) -> Result<()> {
    let (seq, segment, agent): (i64, Option<String>, Option<String>) = tx
        .prepare_cached(
            "SELECT seq,CASE WHEN kind='switch' AND status=?2 THEN segment END,agent FROM messages
             WHERE dialog=?1 AND status IN ('waiting','working') ORDER BY seq LIMIT 1",
        )?
        .query_row([dialog, status], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .context("Missing agent switch")?;
    let segment = segment.context("Expected agent switch")?;
    run(
        tx,
        "UPDATE messages SET status='done',place=?1,version=?1 WHERE seq=?2",
        [at, seq],
    )?;
    one(
        tx,
        "UPDATE dialogs SET segment=?1,attempt=NULL,attempt_id=NULL,last_start=NULL,
         answer=NULL,answer_id=NULL,blocked=0,stop_pending=0,agent=?2 WHERE id=?3",
        params![segment, agent, dialog],
    )
}

fn close_cancel(tx: &Transaction<'_>, cause: Option<String>) -> Result<()> {
    run(tx, "DELETE FROM cancels WHERE id=?", [cause])
}

/// Concurrent requests may report different failures. Never shorten a pause.
fn pause(
    tx: &Transaction<'_>,
    seq: i64,
    provider: &str,
    error: &ProviderError,
    retry_at: Option<i64>,
) -> Result<()> {
    if !policy::shared(error) {
        return Ok(());
    }
    run(
        tx,
        "INSERT INTO pause_sources VALUES(?,?)",
        params![seq, provider],
    )?;
    let current: Option<Option<i64>> = tx
        .prepare_cached("SELECT retry_at FROM provider_pauses WHERE provider=?")?
        .query_row([provider], |r| r.get(0))
        .optional()?;
    if current.is_none_or(|deadline| policy::extends_pause(deadline, retry_at)) {
        run(
            tx,
            "INSERT OR REPLACE INTO provider_pauses VALUES(?,?,?)",
            params![provider, serde_json::to_string(error)?, retry_at],
        )?;
    }
    Ok(())
}

/// When a profile closes, hold everything not yet sent through it.
/// Messages of the current attempt still own their reply.
fn stop_unsent(tx: &Transaction<'_>, event: &Event) -> Result<()> {
    let id = match event {
        Event::AuthProfile(fact) => fact.profile_id(),
        Event::ProviderFailed {
            provider,
            error: ProviderError::UsageLimitReached { .. } | ProviderError::AuthenticationRequired,
            ..
        } => provider,
        _ => return Ok(()),
    };
    if closed(tx, id)? {
        run(
            tx,
            "UPDATE dialogs SET stop_pending=1 WHERE (id,segment) IN
             (SELECT dialog,segment FROM segment_bindings WHERE profile_id=?)
             AND EXISTS (SELECT 1 FROM messages WHERE dialog=dialogs.id AND status='waiting')",
            [id],
        )?;
    }
    Ok(())
}

/// Hold a command that arrives while the profile is closed.
fn stop_incoming(tx: &Transaction<'_>, dialog: &str) -> Result<()> {
    let profile: Option<String> = tx
        .prepare_cached(
            "SELECT b.profile_id FROM dialogs d JOIN segment_bindings b
             ON b.dialog=d.id AND b.segment=d.segment WHERE d.id=? AND d.blocked=0",
        )?
        .query_row([dialog], |r| r.get(0))
        .optional()?;
    if let Some(id) = profile
        && profiles::read(tx, &id)?
            .as_ref()
            .is_some_and(profiles::stopped)
    {
        run(tx, "UPDATE dialogs SET stop_pending=1 WHERE id=?", [dialog])?;
    }
    Ok(())
}

fn closed(tx: &Transaction<'_>, profile: &str) -> Result<bool> {
    Ok(profiles::read(tx, profile)?
        .as_ref()
        .is_none_or(profiles::stopped))
}
