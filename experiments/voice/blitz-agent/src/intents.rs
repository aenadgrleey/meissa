// Application-wide agent commands. No Dioxus, DOM, node ids or render callbacks.
use crate::state::UiState;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Description {
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    args: Option<TemperatureRange>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct TemperatureRange {
    celsius: [i32; 2],
}

pub type Catalog = BTreeMap<String, Description>;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub rev: u64,
    pub intent: String,
    #[serde(default)]
    pub args: BTreeMap<String, i32>,
}

impl Action {
    pub fn simple(rev: u64, name: &str) -> Self {
        Self {
            rev,
            intent: name.to_owned(),
            args: BTreeMap::new(),
        }
    }
}

enum Operation {
    Step(i32),
    Auto(bool),
    SetTarget,
}
use Operation::*;

const COMMANDS: &[(&str, &str, Operation)] = &[
    ("increase", "Повысить на 1 °C", Step(1)),
    ("decrease", "Понизить на 1 °C", Step(-1)),
    ("start_auto", "Включить автоматический режим", Auto(true)),
    ("stop_auto", "Выключить автоматический режим", Auto(false)),
    ("set_target", "Задать цель в целых °C", SetTarget),
];

fn available(
    state: UiState,
) -> impl Iterator<Item = (&'static str, &'static str, &'static Operation)> {
    COMMANDS
        .iter()
        .filter(move |(_, _, op)| match op {
            Step(d) => state.can_step(*d),
            Auto(enabled) => state.auto != *enabled,
            SetTarget => true,
        })
        .map(|(name, description, op)| (*name, *description, op))
}

pub fn catalog(state: UiState) -> Catalog {
    available(state)
        .map(|(name, description, op)| {
            let args = matches!(op, SetTarget).then_some(TemperatureRange {
                celsius: [state.min_c, state.max_c],
            });
            (
                name.to_owned(),
                Description {
                    description: description.to_owned(),
                    args,
                },
            )
        })
        .collect()
}

pub fn apply(mut state: UiState, cmd: &Action) -> Result<UiState> {
    let (_, _, op) = available(state)
        .find(|(name, _, _)| *name == cmd.intent)
        .context("unknown or unavailable intent")?;
    if !matches!(op, SetTarget) {
        ensure!(cmd.args.is_empty(), "unexpected arguments");
    }
    match op {
        Step(delta) => state.step(*delta),
        Auto(enabled) => state.set_auto(*enabled),
        SetTarget => {
            ensure!(cmd.args.len() == 1, "expected only celsius");
            let value = *cmd.args.get("celsius").context("missing celsius")?;
            ensure!(value != state.target_c, "target already set");
            ensure!(state.set_target(value), "target outside allowed range");
        }
    }
    Ok(state)
}
