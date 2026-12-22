//! Upgrade the original SQLite journal in place. Sequence numbers and driver
//! checkpoint references stay unchanged. Old timestamps are unknown.
use anyhow::{Result, ensure};
use rusqlite::Connection;
use uuid::Uuid;

pub(crate) fn init(db: &mut Connection) -> Result<Uuid> {
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction()?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS providers (id TEXT PRIMARY KEY, config TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS agents (id TEXT PRIMARY KEY, provider TEXT NOT NULL REFERENCES providers(id), instructions TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS events (
            seq INTEGER PRIMARY KEY, dialog TEXT NOT NULL, payload TEXT NOT NULL,
            event_id TEXT NOT NULL, created_at INTEGER NOT NULL, caused_by TEXT REFERENCES events(event_id)
        );
        CREATE TABLE IF NOT EXISTS segment_bindings (
            dialog TEXT NOT NULL, segment TEXT NOT NULL, agent TEXT NOT NULL,
            profile_id TEXT NOT NULL REFERENCES providers(id), instructions TEXT NOT NULL,
            PRIMARY KEY(dialog,segment));
        CREATE INDEX IF NOT EXISTS segment_profile ON segment_bindings(profile_id);
        CREATE TABLE IF NOT EXISTS initial_context (
            dialog TEXT PRIMARY KEY, turns TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS driver_checkpoints (
            seq INTEGER PRIMARY KEY REFERENCES events(seq), payload TEXT NOT NULL);
        CREATE INDEX IF NOT EXISTS dialog_events ON events(dialog,seq);")?;
    // Keep the original column order for databases created before model selection.
    for (table, column, definition) in [
        ("agents", "model", "TEXT"),
        ("segment_bindings", "model", "TEXT"),
        ("segment_bindings", "revision", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !tx
            .prepare("SELECT 1 FROM pragma_table_info(?) WHERE name=?")?
            .exists([table, column])?
        {
            tx.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition}"
            ))?;
        }
    }
    let legacy = !tx
        .prepare("SELECT 1 FROM pragma_table_info('events') WHERE name='event_id'")?
        .exists([])?;
    if legacy {
        tx.execute_batch(
            "
            ALTER TABLE events ADD COLUMN event_id TEXT NOT NULL DEFAULT '';
            ALTER TABLE events ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;
        ",
        )?;
        let mut rows = tx.prepare("SELECT seq FROM events ORDER BY seq")?;
        let mut assign = tx.prepare("UPDATE events SET event_id=? WHERE seq=?")?;
        for seq in rows.query_map([], |r| r.get::<_, i64>(0))? {
            assign.execute(rusqlite::params![Uuid::new_v4().to_string(), seq?])?;
        }
    }
    tx.execute_batch("CREATE UNIQUE INDEX IF NOT EXISTS event_identity ON events(event_id);")?;
    if legacy {
        tx.execute_batch(
            "ALTER TABLE events ADD COLUMN caused_by TEXT REFERENCES events(event_id);",
        )?;
    }
    tx.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS event_causes ON events(caused_by) WHERE caused_by IS NOT NULL;
        CREATE TABLE IF NOT EXISTS exec_calls (
            id TEXT PRIMARY KEY, answer_start TEXT NOT NULL REFERENCES events(event_id),
            provider_call TEXT NOT NULL, cwd TEXT NOT NULL, argv TEXT NOT NULL,
            status TEXT NOT NULL, result TEXT,
            UNIQUE(answer_start,provider_call));
        CREATE TABLE IF NOT EXISTS dialog_summaries (
            event_id TEXT PRIMARY KEY REFERENCES events(event_id), text TEXT NOT NULL
        );",
    )?;
    if legacy {
        // Resolve the old local answer position against the same dialog only.
        let missing = tx
            .prepare(
                "
            SELECT 1 FROM events e
            WHERE coalesce(json_extract(e.payload,'$.Summary.covers_up_to'),
                           json_extract(e.payload,'$.SummaryStarted.covers_up_to')) IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM events a WHERE a.dialog=e.dialog AND a.seq<e.seq
                AND a.seq=coalesce(json_extract(e.payload,'$.Summary.covers_up_to'),
                                   json_extract(e.payload,'$.SummaryStarted.covers_up_to'))
                AND json_type(a.payload,'$.Answer')='object')",
            )?
            .exists([])?;
        ensure!(!missing, "Invalid legacy summary boundary");
        tx.execute_batch("
            INSERT INTO dialog_summaries(event_id,text)
                SELECT event_id,json_extract(payload,'$.Summary.text') FROM events
                WHERE json_type(payload,'$.Summary')='object';
            UPDATE events AS e SET payload=json_object('SummaryFinished',json_object('covers_up_to',
                (SELECT event_id FROM events WHERE seq=json_extract(e.payload,'$.Summary.covers_up_to'))))
                WHERE json_type(e.payload,'$.Summary')='object';
            UPDATE events AS e SET payload=json_set(payload,'$.SummaryStarted.covers_up_to',
                (SELECT event_id FROM events WHERE seq=json_extract(e.payload,'$.SummaryStarted.covers_up_to')))
                WHERE json_type(e.payload,'$.SummaryStarted')='object';
            UPDATE events SET payload=json_set(payload,'$.ProviderFailed.error','Other')
                WHERE json_type(payload,'$.ProviderFailed.error.Other') IS NOT NULL;
        ")?;
    }
    if !tx
        .prepare("SELECT 1 FROM pragma_table_info('events') WHERE name='recipients'")?
        .exists([])?
    {
        // NULL is the default scope of the event type, including for old journals.
        tx.execute_batch("ALTER TABLE events ADD COLUMN recipients TEXT;")?;
    }
    // One local journal belongs to one Machine. Preserve its routing identity on reopen.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS machine_identity (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL
    );",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO machine_identity VALUES(1,?)",
        [Uuid::new_v4().to_string()],
    )?;
    let owner = tx
        .query_row(
            "SELECT id FROM machine_identity WHERE singleton=1",
            [],
            |r| r.get::<_, String>(0),
        )?
        .parse::<Uuid>()?;
    ensure!(!owner.is_nil(), "Invalid Machine identity");
    tx.commit()?;
    Ok(owner)
}
