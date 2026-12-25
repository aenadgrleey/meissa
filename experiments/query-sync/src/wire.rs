//! One JSON object per line. A `Batch` is the only thing Machine sends. It moves
//! a Remote from one version to another, so a cut between lines loses nothing.
use crate::feed::{Page, Range};
use crate::query::Query;
use crate::table::{Object, Table};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Up {
    Hello {
        remote: String,
        /// Identifies the database that produced the Remote's copy.
        epoch: Option<String>,
        /// Older failures were shown and can be forgotten.
        oldest: i64,
    },
    Subscribe {
        sub: i64,
        query: Query,
        /// The Remote's copy is correct up to here. Zero means it has none.
        since: i64,
        /// Sent only with a limit. Rows leave such a result without changing.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        have: Vec<String>,
        /// The stretches of a feed the Remote holds. Absent if this is not a feed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ranges: Option<Vec<Range>>,
    },
    /// The Remote dropped its old copy and took this Machine's epoch. Versions it
    /// names from here on are this Machine's own.
    Adopted,
    /// Load more of a feed.
    Page {
        sub: i64,
        number: i64,
        page: Page,
    },
    /// All earlier subscriptions are listed. Answering before this would move
    /// some results to a new version and leave the others behind for good.
    Ready,
    Unsubscribe {
        sub: i64,
    },
    Call {
        seq: i64,
        oldest: i64,
        table: String,
        action: String,
        args: Object,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Batch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    pub version: i64,
    /// Every command up to this number has run. Its rows are already here.
    pub done: i64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub failed: BTreeMap<i64, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<Table>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rows: BTreeMap<String, Vec<Vec<Value>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub subs: BTreeMap<i64, Delta>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Delta {
    /// Forget the previous result first.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// All stretches of a feed that the Remote holds after this batch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranges: Option<Vec<Range>>,
    /// Pages up to this number are answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(crate) fn line(value: &impl Serialize) -> Vec<u8> {
    let mut out = serde_json::to_vec(value).expect("Serializable");
    out.push(b'\n');
    out
}
