//! Local Machine time. Journal timestamps use milliseconds, provider deadlines use seconds.
use crate::Timestamp;
use anyhow::Result;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

pub(crate) fn ticks() -> Interval {
    let period = Duration::from_secs(1);
    let mut ticks = interval_at(Instant::now() + period, period);
    // After a slow pass deliver one current tick, then wait a full period.
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks
}

pub(crate) fn now_ms() -> Result<Timestamp> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}
