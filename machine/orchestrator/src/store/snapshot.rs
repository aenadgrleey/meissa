//! Read one consistent page without touching live tasks or waiting on notifications.
use super::ProjectionStore;
use crate::{DialogId, ProviderAvailability, projection::Projection};
use anyhow::{Result, ensure};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

const PAGE_SIZE: usize = 128;

// Pin an upper bound so continuous writes cannot starve a scheduling pass.
// A provider resume can give many dialogs the same revision.
#[derive(Clone)]
struct Scan {
    through: i64,
    after: i64,
    dialog: String,
}

/// Local read position. A partial scan must finish before waiting for a newer commit.
#[derive(Default)]
pub(crate) struct Cursor {
    pub applied: Option<i64>,
    scan: Option<Scan>,
}

impl Cursor {
    pub fn pending_page(&self) -> Option<i64> {
        self.scan.as_ref().map(|scan| scan.through)
    }
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub cursor: Cursor,
    pub through: i64,
    pub changed: Vec<DialogId>,
    pub dialogs: HashMap<DialogId, Projection>,
    pub availability: ProviderAvailability,
    pub paused: HashSet<DialogId>,
    pub stopped: HashSet<DialogId>,
    pub profiles: Vec<crate::AuthProfileState>,
}

impl ProjectionStore {
    /// Keep only the current decision snapshot. On startup the partial index
    /// skips idle dialogs. Later passes must also release completed live tasks.
    pub(crate) fn snapshot(&self, wake: i64, cursor: &Cursor) -> Result<Snapshot> {
        let db = self.journal.db();
        let through: i64 = db.query_row("SELECT seq FROM projection_progress", [], |r| r.get(0))?;
        ensure!(through >= wake, "Machine projection behind journal");
        let availability = availability(&db)?;
        let mut paused = HashSet::new();
        let profiles = super::profiles::states(&db)?;
        let mut stopped = HashSet::new();
        let mut binding = db.prepare_cached(
            "SELECT profile_id FROM segment_bindings WHERE dialog=? AND segment=?",
        )?;
        let mut dialogs = HashMap::new();
        let mut ids = Vec::new();
        let mut scan = cursor.scan.clone().unwrap_or_else(|| Scan {
            through,
            after: cursor.applied.map_or(0, |seq| seq + 1),
            dialog: String::new(),
        });
        // Creation order is stable during startup, even when new messages
        // arrive for a blocked attempt still awaiting its first reconciliation.
        let sql = if cursor.applied.is_none() {
            "SELECT dialog,has_work,created_seq FROM dialog_states
             WHERE has_work=1 AND created_seq>?1 AND created_seq<=?3
             ORDER BY created_seq LIMIT ?4"
        } else {
            "SELECT dialog,has_work,updated_seq FROM dialog_states
             WHERE (updated_seq,dialog)>(?1,?2) AND updated_seq<=?3
             ORDER BY updated_seq,dialog LIMIT ?4"
        };
        let mut q = db.prepare_cached(sql)?;
        let mut rows = q.query(rusqlite::params![
            scan.after,
            scan.dialog,
            scan.through,
            PAGE_SIZE as i64
        ])?;
        while let Some(row) = rows.next()? {
            scan.dialog = row.get(0)?;
            scan.after = row.get(2)?;
            let id = scan.dialog.parse()?;
            if row.get::<_, bool>(1)? {
                let projection = self.projected_dialog(&db, id)?;
                if let Some(segment) = &projection.segment {
                    let profile_id: String = binding
                        .query_row([&scan.dialog, &segment.id.to_string()], |row| row.get(0))?;
                    if availability.get(&profile_id).is_some() {
                        paused.insert(id);
                    }
                    if profiles
                        .iter()
                        .find(|s| s.profile_id == profile_id)
                        .is_none_or(super::profiles::stopped)
                    {
                        stopped.insert(id);
                    }
                }
                dialogs.insert(id, projection);
            }
            ids.push(id);
        }
        let cursor = if ids.len() < PAGE_SIZE {
            Cursor {
                applied: Some(scan.through),
                scan: None,
            }
        } else {
            Cursor {
                applied: cursor.applied,
                scan: Some(scan),
            }
        };
        Ok(Snapshot {
            cursor,
            through,
            changed: ids,
            dialogs,
            availability,
            profiles,
            stopped,
            paused,
        })
    }
}
fn availability(db: &Connection) -> Result<ProviderAvailability> {
    let mut pauses = ProviderAvailability::default();
    let mut q = db.prepare_cached("SELECT provider,error,retry_at FROM provider_pauses")?;
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        pauses.0.insert(
            row.get(0)?,
            (
                serde_json::from_str(row.get_ref(1)?.as_str()?)?,
                row.get(2)?,
            ),
        );
    }
    Ok(pauses)
}
