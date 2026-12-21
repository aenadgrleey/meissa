use serde::{Deserialize, Serialize};

/// A provider failure describes a cause, never permission to repeat a send.
/// Other must contain a fixed application label, never provider-supplied text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderError {
    AuthenticationRequired,
    /// Unix timestamp in seconds, when explicitly supplied.
    UsageLimitReached {
        resets_at: Option<i64>,
    },
    /// Delay in seconds. A missing delay does not authorize immediate retry.
    RateLimited {
        retry_after: Option<u64>,
    },
    Unavailable,
    ContextOverflow,
    DeliveryUnknown,
    Other(String),
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::AuthenticationRequired => "Provider authentication required",
            Self::UsageLimitReached { .. } => "Provider usage limit reached",
            Self::RateLimited { .. } => "Provider rate limit reached",
            Self::Unavailable => "Provider unavailable",
            Self::ContextOverflow => "Context limit exceeded",
            Self::DeliveryUnknown => "Delivery unknown. Reconcile before resending",
            Self::Other(label) => label,
        })
    }
}
impl std::error::Error for ProviderError {}
