//! Project only quota metadata. A full window can still allow paid usage.
//! Additional metered features have independent limits.
use crate::{LimitSource, UsageLimit, UsageSnapshot};
use anyhow::{Context, Result};
use serde_json::Value;

pub(super) fn parse(result: &Value) -> Result<UsageSnapshot> {
    let main = &result["rate_limit"];
    let allowed = main["allowed"]
        .as_bool()
        .context("Missing usage permission")?;
    let mut limits = Vec::new();
    windows(&mut limits, "codex", main, LimitSource::Provider)?;
    if let Some(extra) = result["additional_rate_limits"].as_array() {
        for item in extra {
            if let Some(name) = item["limit_name"].as_str() {
                windows(
                    &mut limits,
                    name,
                    &item["rate_limit"],
                    LimitSource::Informational,
                )?;
            }
        }
    }
    windows(
        &mut limits,
        "code review",
        &result["code_review_rate_limit"],
        LimitSource::Informational,
    )?;
    Ok(UsageSnapshot {
        plan: result["plan_type"].as_str().map(str::to_owned),
        limits,
        allowed: Some(allowed),
    })
}

fn windows(
    limits: &mut Vec<UsageLimit>,
    name: &str,
    bucket: &Value,
    source: LimitSource,
) -> Result<()> {
    for key in ["primary_window", "secondary_window"] {
        let w = &bucket[key];
        if w.is_null() {
            continue;
        }
        let used = w["used_percent"]
            .as_u64()
            .filter(|&v| v <= 100)
            .context("Invalid quota")?;
        let duration = match w["limit_window_seconds"].as_u64() {
            Some(n) if n > 0 && n % 86400 == 0 => format!("{}d", n / 86400),
            Some(n) if n > 0 && n % 3600 == 0 => format!("{}h", n / 3600),
            Some(n) if n > 0 => format!("{} min", n.div_ceil(60)),
            _ => key.trim_end_matches("_window").into(),
        };
        limits.push(UsageLimit {
            id: format!("{name}/{key}"),
            name: format!("{name} {duration}"),
            used_percent: used as u8,
            resets_at: w["reset_at"].as_i64().filter(|t| *t > 0),
            source: source.clone(),
        });
    }
    Ok(())
}

#[test]
fn only_an_explicit_denial_stops_sending() -> Result<()> {
    use crate::{AuthProfileState, store::profiles::stopped};
    use serde_json::json;
    let mut result = json!({"plan_type":"plus","rate_limit":{"allowed":true,
        "primary_window":{"used_percent":99,"limit_window_seconds":18000,"reset_at":123},
        "secondary_window":{"used_percent":100,"limit_window_seconds":604800,"reset_at":145}},
        "additional_rate_limits":[{"limit_name":"other","rate_limit":{"primary_window":{"used_percent":100}}}]});
    let UsageSnapshot {
        plan,
        limits,
        allowed,
    } = parse(&result)?;
    assert_eq!(plan.as_deref(), Some("plus"));
    assert_eq!(limits.len(), 3);
    assert_eq!(limits[0].name, "codex 5h");
    assert_eq!(limits[1].name, "codex 7d");
    assert_eq!(limits[1].resets_at, Some(145));
    let mut state = AuthProfileState {
        limits,
        usage_allowed: allowed,
        ..Default::default()
    };
    assert!(!stopped(&state));
    result["rate_limit"]["allowed"] = json!(false);
    let snapshot = parse(&result)?;
    state.limits = snapshot.limits;
    state.usage_allowed = snapshot.allowed;
    assert!(stopped(&state));
    result["rate_limit"]["secondary_window"] = Value::Null;
    let snapshot = parse(&result)?;
    state.limits = snapshot.limits;
    state.usage_allowed = snapshot.allowed;
    assert!(stopped(&state));
    result["rate_limit"]["primary_window"]["used_percent"] = json!(120);
    assert!(parse(&result).is_err());
    assert!(parse(&json!({})).is_err());
    Ok(())
}
