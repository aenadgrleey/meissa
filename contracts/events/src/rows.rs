//! What a Remote stores and shows. Machine sends finished rows, so a Remote
//! never works out a dialog from events.
use crate::{DialogId, EventId, FailureReason, ProviderErrorKind, RejectionReason, Segment};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Commands without a result are placed after everything else.
pub const WAITING: i64 = 1 << 52;

/// Where a row stands in its dialog. A message takes its place when an agent
/// starts on it, so its answer always follows it.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct Key {
    pub place: i64,
    pub seq: i64,
}

impl Key {
    pub const START: Self = Self { place: 0, seq: 0 };
    pub const END: Self = Self {
        place: (1 << 53) - 1,
        seq: 0,
    };
}

/// A loaded part of a dialog with nothing missing inside, both ends included.
/// Whatever lies between two stretches is a hole.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stretch {
    pub lo: Key,
    pub hi: Key,
}

impl Stretch {
    pub fn contains(&self, key: Key) -> bool {
        self.lo <= key && key <= self.hi
    }
}

/// Add a stretch, newest first. Stretches that share a place become one, which
/// is how a hole closes.
pub fn join(stretches: &mut Vec<Stretch>, new: Stretch) {
    stretches.push(new);
    stretches.sort_by_key(|s| std::cmp::Reverse((s.hi, s.lo)));
    stretches.dedup_by(|next, last| {
        let touch = last.lo <= next.hi;
        if touch {
            last.lo = last.lo.min(next.lo);
        }
        touch
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Waiting,
    Working,
    Done,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum Notice {
    CancelRejected(RejectionReason),
    CancelFailed(FailureReason),
    Cancelled,
    DeliveryUncertain,
    SendStopped,
    ProviderFailed {
        provider: String,
        error: ProviderErrorKind,
        /// Unix seconds.
        retry_at: Option<i64>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Message(String),
    Answer(String),
    /// The agent that takes over. The first one starts the dialog.
    Agent(Segment),
    Notice(Notice),
}

/// One line of a dialog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MessageRow {
    #[serde(flatten)]
    pub key: Key,
    /// Stays the same for the whole life of the row. An answer has the ID of
    /// its attempt, also while it is being written.
    pub id: Uuid,
    pub status: Status,
    pub body: Body,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DialogRow {
    pub id: DialogId,
    /// Dialogs are listed in this order.
    pub created: i64,
    pub segment: Segment,
    /// The request being answered or summarized.
    pub attempt: Option<EventId>,
    /// Nothing runs until an explicit retry.
    pub blocked: bool,
}

/// The copy a Remote already has.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Known {
    /// The database this copy came from.
    pub epoch: String,
    pub version: i64,
}

/// The loaded parts of one dialog and the version they are correct for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Held {
    pub version: i64,
    pub stretches: Vec<Stretch>,
}

/// Moves everything a Remote follows to one version. Apply it in one transaction.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Batch {
    /// Present in the first batch of a connection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    /// The old copy cannot be continued. Forget it first.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
    pub version: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dialogs: Vec<DialogRow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<Feed>,
}

/// Changes in one followed dialog.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    pub dialog: DialogId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<MessageRow>,
    /// Every loaded part after this batch.
    pub stretches: Vec<Stretch>,
    /// Rows whose place on the Remote is wrong. They are in a hole now.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<i64>,
}

/// The next piece of an answer that is still being written. It never enters
/// the database. The finished answer arrives as a row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub dialog: DialogId,
    pub attempt: EventId,
    /// Bytes before this piece. Zero starts the text over.
    pub at: usize,
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stretch(lo: i64, hi: i64) -> Stretch {
        let key = |place| Key { place, seq: place };
        Stretch {
            lo: key(lo),
            hi: key(hi),
        }
    }

    #[test]
    fn a_hole_closes_only_when_its_sides_share_a_place() {
        let mut held = Vec::new();
        for new in [stretch(1, 10), stretch(40, 50), stretch(20, 30)] {
            join(&mut held, new);
        }
        assert_eq!(held, [stretch(40, 50), stretch(20, 30), stretch(1, 10)]);
        join(&mut held, stretch(31, 40));
        assert_eq!(held, [stretch(31, 50), stretch(20, 30), stretch(1, 10)]);
        join(&mut held, stretch(5, 35));
        assert_eq!(held, [stretch(1, 50)]);
        join(&mut held, stretch(7, 9));
        assert_eq!(held, [stretch(1, 50)]);
    }
}
