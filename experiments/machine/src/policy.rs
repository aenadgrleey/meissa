//! A projection of provider health. Only explicit provider deadlines allow timed retries.
use crate::store::Event;
use dialog_segment::ProviderError;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn shared(error: &ProviderError) -> bool {
    matches!(
        error,
        ProviderError::AuthenticationRequired
            | ProviderError::UsageLimitReached { .. }
            | ProviderError::RateLimited { .. }
            | ProviderError::Unavailable
    )
}
pub fn failure(provider: String, error: ProviderError, at: i64) -> Event {
    let retry_at = match &error {
        ProviderError::RateLimited {
            retry_after: Some(delay),
        } if *delay > 0 => i64::try_from(*delay).ok().and_then(|s| at.checked_add(s)),
        ProviderError::UsageLimitReached { resets_at } => resets_at.filter(|t| *t > at),
        _ => None,
    };
    Event::ProviderFailed {
        provider,
        error,
        retry_at,
    }
}

#[derive(Default)]
pub struct Pauses(pub HashMap<String, (ProviderError, Option<i64>)>);
impl Pauses {
    pub fn apply(&mut self, event: &Event) {
        match event {
            Event::ProviderFailed {
                provider,
                error,
                retry_at,
            } if shared(error) => {
                // Concurrent requests may report different failures. Never shorten a pause.
                let pause = self
                    .0
                    .entry(provider.clone())
                    .or_insert((error.clone(), *retry_at));
                if pause.1.is_some() && (retry_at.is_none() || *retry_at > pause.1) {
                    *pause = (error.clone(), *retry_at);
                }
            }
            Event::ResumeProvider(id) => {
                self.0.remove(id);
            }
            _ => {}
        }
    }
    pub fn next(&self) -> Option<(&String, i64)> {
        self.0
            .iter()
            .filter_map(|(id, (_, until))| Some((id, (*until)?)))
            .min_by_key(|(_, t)| *t)
    }
}
