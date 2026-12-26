//! Tables that hold original data. Everything derived from the journal lives
//! in store/projections.rs and can be rebuilt at any time.
use anyhow::{Result, ensure};
use rusqlite::Connection;
use uuid::Uuid;

// "Meis". Marks the file as ours before any projection exists.
const APPLICATION_ID: i64 = 0x4d65_6973;

const SCHEMA: &str = "
    CREATE TABLE machine_identity (
        singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL);
    CREATE TABLE providers (id TEXT PRIMARY KEY, config TEXT NOT NULL);
    CREATE TABLE agents (
        id TEXT PRIMARY KEY, provider TEXT NOT NULL REFERENCES providers(id),
        instructions TEXT NOT NULL, model TEXT);
    CREATE TABLE segment_bindings (
        dialog TEXT NOT NULL, segment TEXT NOT NULL, agent TEXT NOT NULL,
        profile_id TEXT NOT NULL REFERENCES providers(id), instructions TEXT NOT NULL,
        model TEXT, revision INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY(dialog,segment));
    CREATE INDEX segment_profile ON segment_bindings(profile_id);
    -- NULL recipients mean the default scope of the event type.
    CREATE TABLE events (
        seq INTEGER PRIMARY KEY, dialog TEXT NOT NULL, payload TEXT NOT NULL,
        event_id TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL,
        caused_by TEXT REFERENCES events(event_id), recipients TEXT);
    CREATE INDEX dialog_events ON events(dialog,seq);
    CREATE INDEX event_causes ON events(caused_by) WHERE caused_by IS NOT NULL;
    -- Private data that never appears in an event.
    CREATE TABLE initial_context (segment TEXT PRIMARY KEY, turns TEXT NOT NULL);
    CREATE TABLE driver_checkpoints (
        seq INTEGER PRIMARY KEY REFERENCES events(seq), payload TEXT NOT NULL);
    CREATE TABLE dialog_summaries (
        event_id TEXT PRIMARY KEY REFERENCES events(event_id), text TEXT NOT NULL);
    CREATE TABLE exec_calls (
        id TEXT PRIMARY KEY, answer_start TEXT NOT NULL REFERENCES events(event_id),
        provider_call TEXT NOT NULL, cwd TEXT NOT NULL, argv TEXT NOT NULL,
        status TEXT NOT NULL, result TEXT,
        UNIQUE(answer_start,provider_call));
";

/// Create a new database or check that an existing one is ours.
/// Return the identity of the Machine that owns it.
pub(crate) fn init(db: &mut Connection) -> Result<Uuid> {
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction()?;
    let id: i64 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if id != APPLICATION_ID {
        ensure!(
            !tx.prepare("SELECT 1 FROM sqlite_schema")?.exists([])?,
            "This is not a Meissa database, or it was created by an older version"
        );
        tx.execute_batch(SCHEMA)?;
        tx.execute(
            "INSERT INTO machine_identity VALUES(1,?)",
            [Uuid::new_v4().to_string()],
        )?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
    }
    let owner = tx
        .query_row("SELECT id FROM machine_identity", [], |r| {
            r.get::<_, String>(0)
        })?
        .parse::<Uuid>()?;
    ensure!(!owner.is_nil(), "Invalid Machine identity");
    tx.commit()?;
    Ok(owner)
}
