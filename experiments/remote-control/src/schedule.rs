//! Programs that run without a person. An agent takes over when one fails.
use crate::{
    Code,
    exec::{CallLog, CallState, Exec, Problem, Report, Status},
    sdk::Meissa,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const DAY: u64 = 24 * 60 * 60;
const TIMEOUT_MS: u64 = 60_000;
/// A one-off that fails its check changed nothing, so the agent may correct it once.
const ATTEMPTS: usize = 2;

/// What the user approved. Editing the file changes nothing until the next approval.
#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    pub source: String,
    pub access: Vec<String>,
    pub every_secs: u64,
    next_at: u64,
    running: bool,
    /// The last failure an agent was started for, and when.
    escalated: Option<(u64, u64)>,
    /// The last failure the user heard about.
    reported: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    jobs: BTreeMap<String, Job>,
    /// When agents were started, for the daily budget.
    agents: Vec<u64>,
    notices: Vec<String>,
}

/// All an agent gets. Access is a limit, not a request.
#[derive(Clone, Debug, Serialize)]
pub struct Handoff {
    pub job: String,
    pub source: String,
    pub failure: Status,
    /// Finished calls, with arguments and results. Identical ones are not repeated.
    pub calls: Vec<CallLog>,
    /// The SDK as it is now, limited to the approved access.
    pub types: String,
    /// Problems in the agent's previous one-off, if it did not pass the check.
    pub problems: Vec<Problem>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Repair {
    /// Finishes this run. Never saved as the job.
    pub one_off: Option<String>,
    /// A proposed new version of the job. It waits for the user.
    pub fix: Option<String>,
    pub note: String,
}

/// Any command that reads a handoff on stdin and prints a repair.
pub struct Agent {
    pub argv: Vec<String>,
    pub per_day: usize,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Completed(Value),
    /// The program failed and the agent's one-off finished the task.
    Recovered(Value),
    /// The user has to act, or already knows about this failure.
    NeedsUser(String),
    AlreadyRunning,
}

pub struct Scheduler {
    dir: PathBuf,
    state: Mutex<State>,
    agent: Agent,
    pub retry: Vec<Duration>,
}

impl Scheduler {
    pub fn open(dir: &Path, agent: Agent) -> Result<Arc<Self>> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("state.json");
        let mut state: State = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(err) => return Err(err.into()),
        };
        // The calls of an interrupted run are lost here, so nobody may guess what it did.
        for (name, job) in &mut state.jobs {
            if std::mem::take(&mut job.running) {
                state
                    .notices
                    .push(format!("{name}: interrupted, its outcome is unknown"));
            }
        }
        let retry = vec![Duration::from_secs(1), Duration::from_secs(3)];
        let scheduler = Self {
            dir: dir.into(),
            state: Mutex::new(state),
            agent,
            retry,
        };
        scheduler.update(|_| ())?;
        Ok(Arc::new(scheduler))
    }

    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> Result<T> {
        let mut state = self.state.lock().unwrap();
        let result = change(&mut state);
        let path = self.dir.join("state.json");
        let next = path.with_extension("new");
        std::fs::write(&next, serde_json::to_vec_pretty(&*state)?)?;
        std::fs::rename(next, path)?;
        Ok(result)
    }

    /// The user approves this exact text, access and schedule.
    pub fn approve(
        &self,
        name: &str,
        source: &str,
        access: Vec<String>,
        every_secs: u64,
        now: u64,
    ) -> Result<()> {
        ensure!(
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "Use letters, digits and '-' in a program name"
        );
        ensure!(every_secs > 0, "A schedule needs an interval");
        std::fs::write(self.file(name), source)?;
        self.update(|state| {
            let running = state.jobs.get(name).is_some_and(|job| job.running);
            let job = Job {
                source: source.into(),
                access,
                every_secs,
                next_at: now + every_secs,
                running,
                escalated: None,
                reported: None,
            };
            state.jobs.insert(name.into(), job);
        })
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.ts"))
    }

    pub fn proposal(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.proposed.ts"))
    }

    /// The user accepts the agent's fix. Access and schedule stay as they were.
    pub fn accept(&self, name: &str, now: u64) -> Result<()> {
        let proposal = self.proposal(name);
        let source = std::fs::read_to_string(&proposal).context("No proposed fix")?;
        let job = self.job(name)?;
        self.approve(name, &source, job.access, job.every_secs, now)?;
        Ok(std::fs::remove_file(proposal)?)
    }

    pub fn job(&self, name: &str) -> Result<Job> {
        let state = self.state.lock().unwrap();
        state
            .jobs
            .get(name)
            .cloned()
            .with_context(|| format!("No job '{name}'"))
    }

    pub fn list(&self) -> Value {
        let state = self.state.lock().unwrap();
        let jobs = state.jobs.iter().map(|(name, job)| {
            json!({ "name": name, "access": job.access, "every_secs": job.every_secs,
                    "next_at": job.next_at, "fix_waiting": self.proposal(name).exists() })
        });
        json!({ "jobs": jobs.collect::<Vec<_>>(), "notices": state.notices })
    }

    pub fn notices(&self) -> Vec<String> {
        self.state.lock().unwrap().notices.clone()
    }

    /// Jobs due now. However many runs were missed, each job is due once.
    pub fn due(&self, now: u64) -> Result<Vec<String>> {
        self.update(|state| {
            let mut due = Vec::new();
            for (name, job) in &mut state.jobs {
                if now >= job.next_at {
                    let missed = (now - job.next_at) / job.every_secs;
                    job.next_at += (missed + 1) * job.every_secs;
                    due.push(name.clone());
                }
            }
            due
        })
    }

    pub async fn run(&self, meissa: &Meissa, name: &str, now: u64) -> Result<Outcome> {
        let job = self.job(name)?;
        let free = |state: &mut State| {
            state
                .jobs
                .get_mut(name)
                .is_some_and(|job| !std::mem::replace(&mut job.running, true))
        };
        if !self.update(free)? {
            return Ok(Outcome::AlreadyRunning);
        }
        let result = self.attempt(meissa, name, &job, now).await;
        self.update(|state| {
            if let Some(job) = state.jobs.get_mut(name) {
                job.running = false;
            }
        })?;
        result
    }

    async fn attempt(&self, meissa: &Meissa, name: &str, job: &Job, now: u64) -> Result<Outcome> {
        let mut exec = Exec::scheduled(meissa, &job.access).await?;
        exec.retry = self.retry.clone();
        let report = exec.run(&job.source, TIMEOUT_MS).await?;
        if let Status::Completed { value } = report.status {
            // A later failure is a new event, even if it looks the same.
            self.update(|state| {
                if let Some(job) = state.jobs.get_mut(name) {
                    (job.escalated, job.reported) = (None, None);
                }
            })?;
            return Ok(Outcome::Completed(value));
        }
        let failure = signature(&report);
        if let Some(CallState::Refused {
            code: Code::NeedsLogin,
        }) = report.calls.last().map(|call| &call.state)
        {
            let action = &report.calls.last().unwrap().action;
            return self.tell(name, failure, format!("sign in to use {action}"));
        }
        if let Status::Paused { request, .. } = &report.status {
            return self.tell(name, failure, format!("asks for approval: {request}"));
        }
        let refused = self.update(|state| {
            state.agents.retain(|at| at + DAY > now);
            let job = state.jobs.get_mut(name)?;
            if job
                .escalated
                .is_some_and(|(id, at)| id == failure && at + DAY > now)
            {
                return Some("still fails the same way, an agent already tried today");
            }
            if state.agents.len() >= self.agent.per_day {
                return Some("failed, and today's agent budget is used up");
            }
            // Count it before the start. A crash must not make agents free.
            job.escalated = Some((failure, now));
            state.agents.push(now);
            None
        })?;
        if let Some(reason) = refused {
            return self.tell(name, failure, reason.into());
        }
        self.recover(meissa, name, job, report, failure).await
    }

    async fn recover(
        &self,
        meissa: &Meissa,
        name: &str,
        job: &Job,
        report: Report,
        failure: u64,
    ) -> Result<Outcome> {
        // The tools may have changed since the failed run.
        let mut exec = Exec::scheduled(meissa, &job.access).await?;
        exec.history = report.calls.clone();
        let mut handoff = Handoff {
            job: name.into(),
            source: job.source.clone(),
            failure: report.status,
            calls: report.calls,
            types: exec.declarations()?,
            problems: vec![],
        };
        for _ in 0..ATTEMPTS {
            let repair = match self.agent.ask(&handoff).await {
                Ok(repair) => repair,
                Err(err) => return self.tell(name, failure, format!("the agent failed: {err:#}")),
            };
            if let Some(fix) = &repair.fix
                && exec.check(fix).await?.is_empty()
            {
                std::fs::write(self.proposal(name), fix)?;
                self.update(|state| {
                    state
                        .notices
                        .push(format!("{name}: a fix waits for approval. {}", repair.note))
                })?;
            }
            let Some(one_off) = repair.one_off else {
                return self.tell(name, failure, format!("not finished. {}", repair.note));
            };
            match exec.run(&one_off, TIMEOUT_MS).await?.status {
                Status::Completed { value } => return Ok(Outcome::Recovered(value)),
                Status::Rejected { problems } => handoff.problems = problems,
                other => {
                    let text = format!("the agent's program failed too: {}", json!(other));
                    return self.tell(name, failure, text);
                }
            }
        }
        self.tell(
            name,
            failure,
            "the agent's programs did not pass the check".into(),
        )
    }

    /// Say it once per failure, not once per run.
    fn tell(&self, name: &str, failure: u64, text: String) -> Result<Outcome> {
        self.update(|state| {
            if let Some(job) = state.jobs.get_mut(name)
                && job.reported != Some(failure)
            {
                job.reported = Some(failure);
                state.notices.push(format!("{name}: {text}"));
            }
        })?;
        Ok(Outcome::NeedsUser(text))
    }
}

/// Two runs that stop at the same action for the same reason are one failure.
fn signature(report: &Report) -> u64 {
    let mut hasher = DefaultHasher::new();
    match &report.status {
        Status::Rejected { problems } => {
            for problem in problems {
                (problem.line, &problem.message).hash(&mut hasher);
            }
        }
        Status::Failed { kind, .. } => kind.hash(&mut hasher),
        _ => {}
    }
    if let Some(call) = report.calls.last() {
        // An approval ID is new every time and says nothing about the failure.
        let state = match &call.state {
            CallState::Waiting { .. } => "waiting".to_owned(),
            state => json!(state).to_string(),
        };
        (&call.action, state).hash(&mut hasher);
    }
    hasher.finish()
}

impl Agent {
    async fn ask(&self, handoff: &Handoff) -> Result<Repair> {
        let (program, args) = self.argv.split_first().context("No agent command")?;
        let mut child = tokio::process::Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().unwrap();
        let input = serde_json::to_vec(handoff)?;
        let exchange = async {
            // An agent may answer without reading everything.
            let write = async {
                let _ = stdin.write_all(&input).await;
                drop(stdin);
            };
            let ((), output) = tokio::join!(write, child.wait_with_output());
            output
        };
        let output = tokio::time::timeout(Duration::from_secs(300), exchange)
            .await
            .context("The agent took too long")??;
        ensure!(
            output.status.success(),
            "The agent exited with {}",
            output.status
        );
        serde_json::from_slice(&output.stdout).context("The agent's answer is not a repair")
    }
}
