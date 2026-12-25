//! Check a TypeScript program against live actions, then run it with only those actions.
//! A program that waits for a person can be saved and continued by another process.
use crate::{
    Action, CallError, Code, Target,
    sdk::{Handle, Meissa},
    types::{Tree, declarations, signature},
};
use anyhow::{Context, Result, bail, ensure};
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use psychoscript::{
    Data, DurableFunction, HostError, HostFunction, HostValue, Interrupted, Limits, Outcome,
    Program, ProgramOptions, RunOutcome, Runtime,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

const HEAP_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Problem {
    pub line: u32,
    pub column: u32,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CallState {
    Done,
    /// An earlier run already did exactly this. Its result was used again.
    Reused,
    /// Nothing ran on the target.
    Refused {
        code: Code,
    },
    /// The call was sent. Its effect may or may not have happened.
    Unknown,
    /// Nothing runs until a person decides.
    Waiting {
        approval: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallLog {
    pub action: String,
    pub args: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(flatten)]
    pub state: CallState,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    /// The check failed. No action was called.
    Rejected {
        problems: Vec<Problem>,
    },
    Completed {
        value: Value,
    },
    Failed {
        kind: String,
        message: String,
    },
    /// The program left this process. Continue it from `Report::saved`.
    Paused {
        approval: String,
        request: String,
    },
}

#[derive(Debug, Serialize)]
pub struct Report {
    #[serde(flatten)]
    pub status: Status,
    /// Every action that was sent, in order. This is what a partial failure left behind.
    pub calls: Vec<CallLog>,
    pub logs: Vec<String>,
    #[serde(skip)]
    pub saved: Option<Saved>,
}

/// Where one name in a program leads.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    path: Vec<String>,
    target: Target,
    action: Action,
}

/// All that a later process needs. The API is saved too, because a snapshot fits only the
/// names it was made with, and windows or MCP servers can change while a person thinks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    api: Vec<Entry>,
    calls: Vec<CallLog>,
    logs: Vec<String>,
    timeout_ms: u64,
    state: Value,
}

/// A program cannot approve its own request. The decision comes from outside the run.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Decision {
    Approved,
    Denied { reason: String },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Request {
    summary: String,
}

const APPROVAL: &str = "approvals.request";

struct Bound {
    handle: Handle,
    action: Action,
}

/// The API of one program, read from the live catalogs when it is created.
pub struct Exec {
    api: Tree<Bound>,
    entries: Vec<Entry>,
    /// Actions left out because their schema has no TypeScript form here.
    pub skipped: Vec<String>,
    /// Waits before repeating one call that did not run because its tool was away.
    pub retry: Vec<Duration>,
    /// What an earlier attempt at the same task did. An identical finished call returns its
    /// saved result. An identical call with an unknown outcome is refused.
    pub history: Vec<CallLog>,
}

impl Exec {
    /// `origin` is the window the request came from. It becomes `remote`, whichever window is
    /// active later. Every window is also reachable as `remotes.NAME`.
    pub async fn new(meissa: &Meissa, origin: &str) -> Result<Self> {
        Self::open(meissa, Some(origin), |_| true).await
    }

    /// Nobody's window asked for a scheduled run, so there is no `remote`. Actions outside
    /// `access` do not exist for the program.
    pub async fn scheduled(meissa: &Meissa, access: &[String]) -> Result<Self> {
        let allowed = |name: &str| {
            access.iter().any(|prefix| {
                name.strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
        };
        Self::open(meissa, None, allowed).await
    }

    async fn open(
        meissa: &Meissa,
        origin: Option<&str>,
        allowed: impl Fn(&str) -> bool,
    ) -> Result<Self> {
        let machine = meissa.machine();
        let mut targets = vec![(vec!["machine".to_owned()], machine.clone())];
        if let Some(origin) = origin {
            targets.push((vec!["remote".to_owned()], meissa.remote(origin).await?));
        }
        for window in machine
            .call("remotes.list", json!({}))
            .await?
            .as_array()
            .into_iter()
            .flatten()
        {
            let field = |name: &str| window[name].as_str().unwrap_or_default().to_owned();
            // A window can close between the list and this lookup.
            if let Ok(handle) = meissa.remote(&field("id")).await {
                targets.push((vec!["remotes".into(), field("name")], handle));
            }
        }
        let mut entries = vec![Entry {
            path: vec!["machine".into(), "approvals".into(), "request".into()],
            target: Target::Machine,
            action: Action::new::<Request, Decision>(APPROVAL, "Ask the user to approve"),
        }];
        for (prefix, handle) in targets {
            for action in handle.catalog().await? {
                let mut path: Vec<String> = action.method.split('.').map(String::from).collect();
                // MCP servers get their own root, although Machine carries the call.
                if path[0] != "mcp" {
                    path.splice(0..0, prefix.iter().cloned());
                }
                entries.push(Entry {
                    path,
                    target: handle.target().clone(),
                    action,
                });
            }
        }
        entries.retain(|entry| allowed(&entry.path.join(".")));
        Ok(Self::from_entries(meissa, entries))
    }

    fn from_entries(meissa: &Meissa, entries: Vec<Entry>) -> Self {
        let mut api = Tree::default();
        let (mut kept, mut skipped) = (Vec::new(), Vec::new());
        for entry in entries {
            let path: Vec<&str> = entry.path.iter().map(String::as_str).collect();
            let bound = Bound {
                handle: meissa.handle(entry.target.clone()),
                action: entry.action.clone(),
            };
            // One unusual tool must not take the rest of the API away.
            match signature(&entry.action).and_then(|_| api.insert(&path, bound)) {
                Ok(()) => kept.push(entry),
                Err(err) => skipped.push(format!("{}: {err:#}", path.join("."))),
            }
        }
        Self {
            api,
            entries: kept,
            skipped,
            retry: vec![],
            history: vec![],
        }
    }

    pub fn declarations(&self) -> Result<String> {
        declarations(&self.api, |bound| &bound.action)
    }

    pub async fn run(&self, source: &str, timeout_ms: u64) -> Result<Report> {
        let problems = self.check(source).await?;
        if !problems.is_empty() {
            let status = Status::Rejected { problems };
            return Ok(Report {
                status,
                calls: vec![],
                logs: vec![],
                saved: None,
            });
        }
        Ok(self.run_unchecked(source, timeout_ms).await)
    }

    pub async fn check(&self, source: &str) -> Result<Vec<Problem>> {
        let mut problems = strict_syntax(source);
        if problems.is_empty() {
            problems = check_types(source, &self.declarations()?).await?;
        }
        Ok(problems)
    }

    /// The type check helps the agent. These limits hold even without it.
    pub async fn run_unchecked(&self, source: &str, timeout_ms: u64) -> Report {
        let run = Shared {
            retry: self.retry.clone().into(),
            history: Arc::new(Mutex::new(self.history.clone())),
            ..Shared::default()
        };
        let options = ProgramOptions::new().typescript(true);
        let program = self.runtime(&run, timeout_ms).program(source, &options);
        self.drive(program, run, timeout_ms, vec![]).await
    }

    /// Continue a saved program with one decision. Finished calls are not repeated.
    pub async fn resume(
        meissa: &Meissa,
        saved: Saved,
        approval: &str,
        decision: Decision,
    ) -> Result<Report> {
        let exec = Self::from_entries(meissa, saved.api);
        let waiting = CallState::Waiting {
            approval: approval.into(),
        };
        ensure!(
            saved.calls.iter().any(|c| c.state == waiting),
            "No such approval is waiting"
        );
        let run = Shared::default();
        *run.calls.lock().unwrap() = saved.calls;
        *run.decision.lock().unwrap() = Some((approval.into(), decision));
        let program = exec
            .runtime(&run, saved.timeout_ms)
            .resume(&psychoscript::Snapshot(saved.state))
            .map_err(|err| anyhow::anyhow!("Cannot continue this program: {err}"))?;
        Ok(exec.drive(program, run, saved.timeout_ms, saved.logs).await)
    }

    fn runtime(&self, run: &Shared, timeout_ms: u64) -> Runtime {
        let globals: Vec<_> = match &self.api {
            Tree::Branch(targets) => targets
                .iter()
                .map(|(name, tree)| (name.clone(), bind(name, tree, run)))
                .collect(),
            Tree::Leaf(_) => vec![],
        };
        Runtime::make()
            .globals(move |_| globals.clone())
            .limits(Limits {
                timeout_ms: Some(timeout_ms),
                max_heap_bytes: Some(HEAP_BYTES),
                max_output_bytes: Some(64 * 1024),
                ..Limits::default()
            })
    }

    async fn drive(
        &self,
        program: Program,
        run: Shared,
        timeout_ms: u64,
        mut logs: Vec<String>,
    ) -> Report {
        let suspender = program.suspender();
        let mut running = std::pin::pin!(program.run_resumable_async());
        let outcome: Result<RunOutcome, Interrupted> = loop {
            tokio::select! {
                outcome = &mut running => break outcome,
                () = run.waiting.notified() => {
                    let suspender = suspender.clone();
                    let suspend = tokio::task::spawn_blocking(move || suspender.suspend(None));
                    tokio::select! {
                        outcome = &mut running => break outcome,
                        // Another call is still running. Try again once it has had time to end.
                        Ok(Err(_)) = suspend => {
                            let waiting = run.waiting.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                waiting.notify_one();
                            });
                        }
                    }
                }
            }
        };
        let calls = run.calls.lock().unwrap().clone();
        let mut saved = None;
        let status = match outcome {
            Ok(RunOutcome::Done(outcome)) => {
                logs.extend(outcome.log_lines());
                finished(&outcome)
            }
            Ok(RunOutcome::Suspended(suspended)) => {
                let asked = run.asked.lock().unwrap().clone().unwrap_or_default();
                saved = Some(Saved {
                    api: self.entries.clone(),
                    calls: calls.clone(),
                    logs: logs.clone(),
                    timeout_ms,
                    state: suspended.state.0,
                });
                Status::Paused {
                    approval: asked.0,
                    request: asked.1,
                }
            }
            Err(_) => Status::Failed {
                kind: "Interrupted".into(),
                message: "The program was interrupted".into(),
            },
        };
        Report {
            status,
            calls,
            logs,
            saved,
        }
    }
}

fn finished(outcome: &Outcome) -> Status {
    match outcome.json() {
        Ok(value) => Status::Completed { value },
        Err(err) => Status::Failed {
            kind: err.kind.to_string(),
            message: err.message.to_string_lossy().into_owned(),
        },
    }
}

/// What the host functions of one run share with the code that drives it.
#[derive(Clone, Default)]
struct Shared {
    calls: Arc<Mutex<Vec<CallLog>>>,
    decision: Arc<Mutex<Option<(String, Decision)>>>,
    asked: Arc<Mutex<Option<(String, String)>>>,
    waiting: Arc<Notify>,
    retry: Arc<[Duration]>,
    history: Arc<Mutex<Vec<CallLog>>>,
}

impl Shared {
    /// The outcome of the same call in an earlier attempt, if it settles this one.
    fn earlier(&self, action: &str, args: &Value) -> Option<Result<Value, CallError>> {
        let mut history = self.history.lock().unwrap();
        let same = |call: &CallLog| call.action == action && call.args == *args;
        if history
            .iter()
            .any(|c| same(c) && c.state == CallState::Unknown)
        {
            let text = format!("An earlier run may already have done '{action}'");
            return Some(Err(CallError::new(Code::OutcomeUnknown, text)));
        }
        let done = |c: &CallLog| matches!(c.state, CallState::Done | CallState::Reused);
        // Two identical calls in the first run answer two identical calls now.
        let index = history.iter().position(|c| same(c) && done(c))?;
        Some(Ok(history.remove(index).result.unwrap_or(Value::Null)))
    }
}

/// `start` runs once. `wait` runs again in whichever process continues the program.
fn approval(label: &str, run: &Shared) -> HostValue {
    let (label, starting, waiting) = (label.to_owned(), run.clone(), run.clone());
    DurableFunction::new(
        move |args, call| {
            let (label, run) = (label.clone(), starting.clone());
            async move {
                let args = args
                    .first()
                    .and_then(HostValue::to_json)
                    .unwrap_or(Value::Null);
                let Request { summary } =
                    serde_json::from_value(args).map_err(|err| failure(Code::InvalidArgs, err))?;
                let approval = call.key();
                let state = CallState::Waiting {
                    approval: approval.clone(),
                };
                run.calls.lock().unwrap().push(CallLog {
                    action: label,
                    args: json!({ "summary": summary }),
                    result: None,
                    state,
                });
                Ok(Data::from(
                    json!({ "approval": approval, "summary": summary }),
                ))
            }
        },
        move |data, _| {
            let run = waiting.clone();
            async move {
                let data = data.to_json();
                let text = |name: &str| data[name].as_str().unwrap_or_default().to_owned();
                let id = text("approval");
                let decided = run
                    .decision
                    .lock()
                    .unwrap()
                    .take_if(|(for_id, _)| *for_id == id);
                let Some((_, decision)) = decided else {
                    *run.asked.lock().unwrap() = Some((id, text("summary")));
                    run.waiting.notify_one();
                    return std::future::pending().await;
                };
                let waiting = CallState::Waiting { approval: id };
                if let Some(call) = run
                    .calls
                    .lock()
                    .unwrap()
                    .iter_mut()
                    .find(|call| call.state == waiting)
                {
                    call.state = CallState::Done;
                }
                Ok(HostValue::from_json(&json!(decision)))
            }
        },
        |_, _| async {},
    )
    .into()
}

fn failure(code: Code, message: impl ToString) -> HostValue {
    let code = json!(code).as_str().unwrap_or_default().to_owned();
    HostError::new(message.to_string())
        .with_field("code", code)
        .into()
}

fn bind(label: &str, tree: &Tree<Bound>, run: &Shared) -> HostValue {
    let bound = match tree {
        Tree::Leaf(bound) => bound,
        Tree::Branch(children) => {
            return HostValue::object(children.iter().map(|(name, child)| {
                (name.as_str(), bind(&format!("{label}.{name}"), child, run))
            }));
        }
    };
    if bound.action.method == APPROVAL {
        return approval(label, run);
    }
    let (handle, method) = (bound.handle.clone(), bound.action.method.clone());
    let (label, run) = (label.to_owned(), run.clone());
    HostFunction::new_async(move |args, _| {
        let (handle, run) = (handle.clone(), run.clone());
        let (method, action) = (method.clone(), label.clone());
        async move {
            let args = match args.first() {
                None => json!({}),
                Some(value) => value.to_json().unwrap_or(Value::Null),
            };
            let earlier = run.earlier(&action, &args);
            // Stays unknown if the program stops before the reply.
            let index = {
                let mut calls = run.calls.lock().unwrap();
                let state = CallState::Unknown;
                calls.push(CallLog {
                    action,
                    args: args.clone(),
                    result: None,
                    state,
                });
                calls.len() - 1
            };
            let reused = matches!(earlier, Some(Ok(_)));
            let blocked = matches!(earlier, Some(Err(_)));
            let result = match earlier {
                Some(result) => result,
                None => call(&handle, &method, args, &run.retry).await,
            };
            let mut calls = run.calls.lock().unwrap();
            calls[index].state = match &result {
                Ok(_) if reused => CallState::Reused,
                Ok(_) => CallState::Done,
                Err(CallError {
                    code: Code::OutcomeUnknown,
                    ..
                }) if !blocked => CallState::Unknown,
                Err(err) => CallState::Refused { code: err.code },
            };
            calls[index].result = result.as_ref().ok().cloned();
            result
                .map(|value| HostValue::from_json(&value))
                .map_err(|err| failure(err.code, err))
        }
    })
    .into()
}

/// Repeat only a call that certainly did not run. The rest of the program is not repeated.
async fn call(
    handle: &Handle,
    method: &str,
    args: Value,
    retry: &[Duration],
) -> Result<Value, CallError> {
    for wait in retry {
        match handle.call(method, args.clone()).await {
            Err(CallError {
                code: Code::Unavailable,
                ..
            }) => tokio::time::sleep(*wait).await,
            result => return result,
        }
    }
    handle.call(method, args).await
}

/// Reject the ways to switch the type checker off, and calls nobody waits for.
fn strict_syntax(source: &str) -> Vec<Problem> {
    let allocator = Allocator::default();
    let kind = SourceType::ts();
    let parsed = Parser::new(&allocator, source, kind)
        .with_options(oxc_parser::ParseOptions {
            allow_return_outside_function: true,
            ..Default::default()
        })
        .parse();
    let mut rules = Rules {
        source,
        problems: vec![],
    };
    rules.visit_program(&parsed.program);
    for comment in &parsed.program.comments {
        let text = comment.span.source_text(source);
        if ["@ts-ignore", "@ts-expect-error", "@ts-nocheck"]
            .iter()
            .any(|tag| text.contains(tag))
        {
            rules.report(comment.span, "Fix the type error instead of suppressing it");
        }
    }
    rules.problems
}

struct Rules<'s> {
    source: &'s str,
    problems: Vec<Problem>,
}

impl Rules<'_> {
    fn report(&mut self, span: Span, message: &str) {
        let before = &self.source[..span.start as usize];
        let line = before.matches('\n').count() as u32 + 1;
        let column = before
            .rsplit('\n')
            .next()
            .unwrap_or("")
            .encode_utf16()
            .count() as u32
            + 1;
        self.problems.push(Problem {
            line,
            column,
            message: message.into(),
        });
    }
}

impl<'a> Visit<'a> for Rules<'_> {
    fn visit_ts_any_keyword(&mut self, node: &TSAnyKeyword) {
        self.report(
            node.span,
            "'any' turns type checking off. Use 'unknown' and narrow it",
        );
    }

    fn visit_ts_as_expression(&mut self, node: &TSAsExpression<'a>) {
        if !node.type_annotation.is_const_type_reference() {
            self.report(
                node.span,
                "'as' hides type errors. Narrow the value instead",
            );
        }
        walk::walk_ts_as_expression(self, node);
    }

    fn visit_ts_type_assertion(&mut self, node: &TSTypeAssertion<'a>) {
        self.report(
            node.span,
            "A type assertion hides type errors. Narrow the value instead",
        );
        walk::walk_ts_type_assertion(self, node);
    }

    fn visit_ts_non_null_expression(&mut self, node: &TSNonNullExpression<'a>) {
        self.report(node.span, "'!' hides a missing value. Check for it instead");
        walk::walk_ts_non_null_expression(self, node);
    }

    fn visit_ts_type_predicate(&mut self, node: &TSTypePredicate<'a>) {
        self.report(
            node.span,
            "A type predicate is not verified. Narrow the value inline",
        );
        walk::walk_ts_type_predicate(self, node);
    }

    fn visit_expression_statement(&mut self, node: &ExpressionStatement<'a>) {
        if let Expression::CallExpression(call) = &node.expression
            && is_action(&call.callee)
        {
            self.report(
                node.expression.span(),
                "Await this action to learn what happened",
            );
        }
        walk::walk_expression_statement(self, node);
    }
}

fn is_action(callee: &Expression) -> bool {
    match callee {
        Expression::StaticMemberExpression(member) => is_action(&member.object),
        Expression::ComputedMemberExpression(member) => is_action(&member.object),
        Expression::Identifier(name) => {
            matches!(name.name.as_str(), "machine" | "remote" | "remotes" | "mcp")
        }
        _ => false,
    }
}

fn checker() -> Result<PathBuf> {
    let path = std::env::var_os("MEISSA_SPIKE_TSC")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tools/tsc-rs-0.9.0-darwin-arm64/tsc")
        });
    ensure!(
        path.is_file(),
        "No type checker at {}. Run setup.sh",
        path.display()
    );
    Ok(path)
}

async fn check_types(source: &str, declarations: &str) -> Result<Vec<Problem>> {
    let dir = tempfile::tempdir()?;
    let config = json!({
        "compilerOptions": {
            "strict": true, "noEmit": true, "target": "es2024", "lib": ["es2024"], "types": [],
            "noUncheckedIndexedAccess": true, "noImplicitReturns": true,
            "noFallthroughCasesInSwitch": true,
        },
        "files": ["meissa.d.ts", "program.ts"],
    });
    std::fs::write(dir.path().join("tsconfig.json"), config.to_string())?;
    std::fs::write(dir.path().join("meissa.d.ts"), declarations)?;
    // A body can use top-level return. The wrapper adds exactly one line.
    let wrapped = format!("export {{}}; async function program() {{\n{source}\n}}\n");
    std::fs::write(dir.path().join("program.ts"), wrapped)?;
    let output = tokio::process::Command::new(checker()?)
        .args(["-p", ".", "--pretty", "false"])
        .current_dir(dir.path())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(20), output)
        .await
        .context("The type check timed out")??;
    if output.status.success() {
        return Ok(vec![]);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let problems: Vec<_> = stdout.lines().filter_map(problem).collect();
    if problems.is_empty() {
        bail!(
            "The type checker failed: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(problems)
}

/// `program.ts(3,14): error TS2339: ...`
fn problem(line: &str) -> Option<Problem> {
    let (position, message) = line.strip_prefix("program.ts(")?.split_once("): ")?;
    let (line, column) = position.split_once(',')?;
    Some(Problem {
        line: line.parse::<u32>().ok()?.saturating_sub(1),
        column: column.parse().ok()?,
        message: message.trim_start_matches("error ").into(),
    })
}
