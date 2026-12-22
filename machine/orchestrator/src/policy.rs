//! A projection of provider health. Only explicit provider deadlines allow timed retries.
use crate::store::Event;
use dialog_events::ProviderErrorKind as ProviderError;

// Discard adapter diagnostics before a shared event reaches the journal.
pub fn classify(error: dialog_segment::ProviderError) -> ProviderError {
    use dialog_segment::ProviderError::*;
    match error {
        AuthenticationRequired => ProviderError::AuthenticationRequired,
        UsageLimitReached { resets_at } => ProviderError::UsageLimitReached { resets_at },
        RateLimited { retry_after } => ProviderError::RateLimited { retry_after },
        Unavailable => ProviderError::Unavailable,
        ContextOverflow => ProviderError::ContextOverflow,
        DeliveryUnknown => ProviderError::DeliveryUnknown,
        Other(_) => ProviderError::Other,
    }
}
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

        _ => None,
    };
    Event::ProviderFailed {
        provider,
        error,
        retry_at,
    }
}

pub(crate) fn extends_pause(current: Option<i64>, new: Option<i64>) -> bool {
    current.is_some() && (new.is_none() || new > current)
}

#[derive(Default)]
pub struct ProviderAvailability(pub(crate) HashMap<String, (ProviderError, Option<i64>)>);
impl ProviderAvailability {
    pub fn get(&self, provider: &str) -> Option<&(ProviderError, Option<i64>)> {
        self.0.get(provider)
    }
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
                if extends_pause(pause.1, *retry_at) {
                    *pause = (error.clone(), *retry_at);
                }
            }
            Event::ResumeProvider(id) => {
                self.0.remove(id);
            }
            _ => {}
        }
    }
    pub(crate) fn next(&self) -> Option<(&str, i64)> {
        self.0
            .iter()
            // Old journals may have stored a resume deadline for a usage
            // rejection. Only transient throttles permit timed resumption.
            .filter(|(_, (error, _))| matches!(error, ProviderError::RateLimited { .. }))
            .filter_map(|(id, (_, until))| Some((id.as_str(), (*until)?)))
            .min_by_key(|(_, t)| *t)
    }
}
