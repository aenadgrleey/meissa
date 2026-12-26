//! What changed for one Remote since it last looked. The version of a row is the
//! journal position of the event that changed it, so nothing is tracked per
//! Remote in the database. Rows are never deleted, only moved.
use super::{EventStore, ProjectionStore, projections::VERSION};
use crate::{DialogId, Segment};
use anyhow::{Context, Result, bail, ensure};
use dialog_events::rows::{
    Batch, Body, DialogRow, Feed, Held, Key, Known, MessageRow, Status, Stretch, join,
};
use rusqlite::{Connection, Row, params};
use std::collections::BTreeMap;

const NEWEST: u32 = 50;
/// A page ends early rather than exceed the size of a socket frame.
const PAGE_BYTES: usize = 4 * 1024 * 1024;

/// The position of one connected Remote. It lives as long as the connection.
pub struct RowReader {
    /// Dialog rows up to here are sent.
    list: i64,
    feeds: BTreeMap<DialogId, Followed>,
    greeting: Option<Known>,
    first: bool,
    /// The size of the first page of a dialog.
    pub(crate) newest: u32,
}

struct Followed {
    version: i64,
    stretches: Vec<Stretch>,
    pages: Vec<(Key, u32)>,
    fresh: bool,
}

impl RowReader {
    pub fn new(known: Option<Known>) -> Self {
        Self {
            list: 0,
            feeds: BTreeMap::new(),
            greeting: known,
            first: true,
            newest: NEWEST,
        }
    }

    /// Following a dialog twice changes nothing.
    pub fn follow(&mut self, dialog: DialogId, held: Option<Held>) {
        let held = held.unwrap_or_default();
        let newest = self.newest;
        self.feeds.entry(dialog).or_insert_with(|| Followed {
            // The newest part was open at the top. Close it at the version it is
            // correct for. What came later may be too much to send at once.
            stretches: held
                .stretches
                .into_iter()
                .map(|s| Stretch {
                    lo: s.lo,
                    hi: s.hi.min(Key {
                        place: held.version,
                        seq: i64::MAX,
                    }),
                })
                .filter(|s| s.lo <= s.hi)
                .collect(),
            version: held.version,
            pages: vec![(Key::END, newest)],
            fresh: true,
        });
    }

    pub fn leave(&mut self, dialog: DialogId) {
        self.feeds.remove(&dialog);
    }

    pub fn follows(&self, dialog: DialogId) -> bool {
        self.feeds.contains_key(&dialog)
    }

    /// The page must touch a loaded part. Otherwise it would leave a gap that
    /// the Remote does not know about.
    pub fn older(&mut self, dialog: DialogId, below: Key, limit: u32) -> Result<()> {
        ensure!((1..=1000).contains(&limit), "A page has 1 to 1,000 rows");
        let feed = self
            .feeds
            .get_mut(&dialog)
            .context("Follow the dialog first")?;
        ensure!(
            feed.stretches.iter().any(|s| s.contains(below)),
            "Load next to a part you have"
        );
        feed.pages.push((below, limit));
        Ok(())
    }
}

impl ProjectionStore {
    /// Read everything at one journal position. None means nothing is new.
    pub fn changes(&self, reader: &mut RowReader) -> Result<Option<Batch>> {
        let db = self.journal.db();
        let version = EventStore::last_seq(&db)?;
        let mut batch = Batch {
            version,
            ..Default::default()
        };
        if reader.first {
            let epoch = format!("{}:{VERSION}", self.journal.machine_id());
            match &reader.greeting {
                Some(known) if known.epoch == epoch && known.version <= version => {
                    reader.list = known.version;
                }
                _ => batch.reset = true,
            }
            batch.epoch = Some(epoch);
        }
        batch.dialogs = dialogs(&db, reader.list)?;
        for (dialog, feed) in &mut reader.feeds {
            if (feed.version < version || !feed.pages.is_empty())
                && let Some(change) = feed.read(&db, *dialog)?
            {
                batch.feeds.push(change);
            }
            feed.version = version;
        }
        reader.list = version;
        let news = reader.first || !batch.dialogs.is_empty() || !batch.feeds.is_empty();
        reader.first = false;
        Ok(news.then_some(batch))
    }
}

impl Followed {
    fn read(&mut self, db: &Connection, dialog: DialogId) -> Result<Option<Feed>> {
        let id = dialog.to_string();
        let mut rows = BTreeMap::new();
        let mut news = std::mem::take(&mut self.fresh);
        for (below, limit) in std::mem::take(&mut self.pages) {
            news = true;
            let (page, covered) = page(db, &id, below, limit)?;
            rows.extend(page.into_iter().map(|row| (row.key.seq, row)));
            join(&mut self.stretches, covered);
        }
        let mut gone = Vec::new();
        // Without an earlier copy the pages already have everything.
        let changed = match self.version {
            0 => Vec::new(),
            since => changed(db, &id, since)?,
        };
        for key in changed {
            if self.stretches.iter().any(|s| s.contains(key)) {
                if let std::collections::btree_map::Entry::Vacant(slot) = rows.entry(key.seq) {
                    slot.insert(message(db, key.seq)?);
                }
            } else if key.seq <= self.version {
                gone.push(key.seq);
            }
        }
        news |= !rows.is_empty() || !gone.is_empty();
        Ok(news.then(|| Feed {
            dialog,
            rows: rows.into_values().collect(),
            stretches: self.stretches.clone(),
            gone,
        }))
    }
}

fn dialogs(db: &Connection, since: i64) -> Result<Vec<DialogRow>> {
    let mut query = db.prepare_cached(
        "SELECT d.id,d.created,d.segment,b.agent,d.attempt_id,d.blocked FROM dialogs d
         JOIN segment_bindings b ON b.dialog=d.id AND b.segment=d.segment
         WHERE d.version>? ORDER BY d.created",
    )?;
    let mut rows = query.query([since])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(DialogRow {
            id: row.get_ref(0)?.as_str()?.parse()?,
            created: row.get(1)?,
            segment: Segment {
                id: row.get_ref(2)?.as_str()?.parse()?,
                agent: row.get(3)?,
            },
            attempt: row
                .get::<_, Option<String>>(4)?
                .map(|id| id.parse())
                .transpose()?,
            blocked: row.get(5)?,
        });
    }
    Ok(out)
}

fn changed(db: &Connection, dialog: &str, since: i64) -> Result<Vec<Key>> {
    Ok(db
        .prepare_cached("SELECT place,seq FROM messages WHERE dialog=? AND version>?")?
        .query_map(params![dialog, since], |r| {
            Ok(Key {
                place: r.get(0)?,
                seq: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

const COLUMNS: &str = "m.place,m.seq,m.id,m.kind,m.status,m.text,m.segment,
    (SELECT agent FROM segment_bindings WHERE dialog=m.dialog AND segment=m.segment),m.notice";

/// Rows from `below` down, newest first, and the part of the dialog they cover.
fn page(
    db: &Connection,
    dialog: &str,
    below: Key,
    limit: u32,
) -> Result<(Vec<MessageRow>, Stretch)> {
    let mut query = db.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM messages m WHERE m.dialog=? AND (m.place,m.seq)<=(?,?)
         ORDER BY m.place DESC,m.seq DESC"
    ))?;
    let mut rows = query.query(params![dialog, below.place, below.seq])?;
    let mut page: Vec<MessageRow> = Vec::new();
    let mut bytes = 0;
    // The row at `below` is usually known already and does not count.
    let mut count = 0;
    while let Some(row) = rows.next()? {
        if count >= limit || bytes >= PAGE_BYTES {
            let lo = page.last().context("Empty page")?.key;
            return Ok((page, Stretch { lo, hi: below }));
        }
        let row = read(row)?;
        bytes += match &row.body {
            Body::Message(text) | Body::Answer(text) => text.len(),
            Body::Agent(_) | Body::Notice(_) => 0,
        };
        count += u32::from(row.key != below);
        page.push(row);
    }
    let lo = Key::START;
    Ok((page, Stretch { lo, hi: below }))
}

fn message(db: &Connection, seq: i64) -> Result<MessageRow> {
    let mut query =
        db.prepare_cached(&format!("SELECT {COLUMNS} FROM messages m WHERE m.seq=?"))?;
    let mut rows = query.query([seq])?;
    read(rows.next()?.context("Missing message")?)
}

fn read(row: &Row<'_>) -> Result<MessageRow> {
    let text = |index| row.get::<_, String>(index);
    Ok(MessageRow {
        key: Key {
            place: row.get(0)?,
            seq: row.get(1)?,
        },
        id: row.get_ref(2)?.as_str()?.parse()?,
        status: match row.get_ref(4)?.as_str()? {
            "waiting" => Status::Waiting,
            "working" => Status::Working,
            "done" => Status::Done,
            "cancelled" => Status::Cancelled,
            other => bail!("Unknown status {other}"),
        },
        body: match row.get_ref(3)?.as_str()? {
            "message" => Body::Message(text(5)?),
            "answer" => Body::Answer(text(5)?),
            "switch" => Body::Agent(Segment {
                id: row.get_ref(6)?.as_str()?.parse()?,
                agent: text(7)?,
            }),
            "notice" => Body::Notice(serde_json::from_str(row.get_ref(8)?.as_str()?)?),
            other => bail!("Unknown kind {other}"),
        },
    })
}
