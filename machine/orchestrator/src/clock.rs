//! Local Machine time. Journal timestamps use milliseconds, provider deadlines use seconds.
use crate::Timestamp;
use anyhow::Result;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

pub(crate) fn ticks() -> Interval {
    let period = Duration::from_secs(1);
    // Provider resets are integral Unix seconds. Align the first tick to the
    // next boundary instead of inheriting the Machine startup offset.
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let first = Instant::now() + period - Duration::from_nanos(elapsed.subsec_nanos().into());
    let mut ticks = interval_at(first, period);
    // After a slow pass deliver one current tick, then wait a full period.
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticks
}

pub(crate) fn now_ms() -> Result<Timestamp> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}
