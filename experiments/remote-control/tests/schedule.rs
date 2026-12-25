//! Jobs run without a window. A scripted command plays the agent. No model is called.
mod common;
use anyhow::Result;
use common::Spike;
use remote_control_spike::{
    exec::Exec,
    schedule::{Agent, Outcome, Scheduler},
    sdk::Meissa,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

const MORNING: &str = include_str!("../examples/morning.ts");
const DAY: u64 = 86_400;

/// The agent's way around a missing calendar. It starts by repeating the whole job.
const AROUND: &str = "await mcp.mail.send({ to: 'me', text: 'Good morning' });
const found = await mcp.mail.search({ query: 'Invitation' });
const text = found.map((mail) => mail.subject).join();
await machine.records.append({ text });
return text;";

struct World {
    spike: Spike,
    meissa: Meissa,
    jobs: Arc<Scheduler>,
    dir: PathBuf,
}

impl World {
    async fn new() -> Result<Self> {
        let spike = Spike::start().await?;
        let meissa = Meissa::connect(&spike.socket()).await?;
        let dir = spike.dir.path().join("programs");
        let jobs = Self::open(&dir, 5)?;
        let world = Self {
            spike,
            meissa,
            jobs,
            dir,
        };
        for server in ["calendar", "mail"] {
            world.mcp(server, "on").await?;
        }
        Ok(world)
    }

    /// Saves each handoff and answers with the reply prepared for that turn.
    fn open(dir: &std::path::Path, per_day: usize) -> Result<Arc<Scheduler>> {
        let script = "n=$(ls \"$0\"/asked.* 2>/dev/null | wc -l | tr -d ' ')
            cat > \"$0/asked.$n\"; cat \"$0/reply.$n\"";
        let argv = ["/bin/sh", "-c", script, dir.to_str().unwrap()]
            .map(String::from)
            .to_vec();
        let mut jobs = Scheduler::open(dir, Agent { argv, per_day })?;
        Arc::get_mut(&mut jobs).unwrap().retry = vec![Duration::from_millis(200); 2];
        Ok(jobs)
    }

    fn approve(&self, name: &str, source: &str) -> Result<()> {
        let access = ["mcp.calendar", "mcp.mail", "machine.records.append"].map(String::from);
        self.jobs.approve(name, source, access.to_vec(), DAY, 0)
    }

    fn reply(&self, turn: usize, reply: Value) -> Result<()> {
        Ok(std::fs::write(
            self.dir.join(format!("reply.{turn}")),
            reply.to_string(),
        )?)
    }

    fn asked(&self) -> Vec<Value> {
        (0..)
            .map_while(|turn| std::fs::read(self.dir.join(format!("asked.{turn}"))).ok())
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
            .collect()
    }

    async fn mcp(&self, server: &str, state: &str) -> Result<()> {
        self.spike.cli(&["mcp", server, state]).await??;
        Ok(())
    }

    async fn records(&self) -> Result<Value> {
        Ok(self
            .spike
            .cli(&["machine", "call", "records.list"])
            .await??)
    }

    async fn run(&self, now: u64) -> Result<Outcome> {
        self.jobs.run(&self.meissa, "morning", now).await
    }
}

fn completed(text: &str) -> Outcome {
    Outcome::Completed(json!(text))
}

#[tokio::test]
async fn a_healthy_job_needs_no_agent_and_has_no_window() -> Result<()> {
    let world = World::new().await?;
    world.approve("morning", MORNING)?;
    assert_eq!(world.run(DAY).await?, completed("10:00 Standup"));
    assert_eq!(
        world.records().await?,
        json!(["mail: Good morning", "10:00 Standup"])
    );
    assert!(world.asked().is_empty() && world.jobs.notices().is_empty());

    let access = ["machine".to_owned(), "mcp.mail.search".to_owned()];
    let types = Exec::scheduled(&world.meissa, &access)
        .await?
        .declarations()?;
    assert!(
        !types.contains("declare const remote") && !types.contains("send"),
        "{types}"
    );
    Ok(())
}

#[tokio::test]
async fn a_short_outage_repeats_one_call_and_not_the_program() -> Result<()> {
    let world = World::new().await?;
    world.approve("morning", MORNING)?;
    world.mcp("calendar", "off").await?;
    let back = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        world.mcp("calendar", "on").await
    };
    let (outcome, back) = tokio::join!(world.run(DAY), back);
    back?;
    assert_eq!(outcome?, completed("10:00 Standup"));
    assert_eq!(
        world.records().await?,
        json!(["mail: Good morning", "10:00 Standup"])
    );
    assert!(world.asked().is_empty());
    Ok(())
}

#[tokio::test]
async fn an_agent_finishes_the_job_without_repeating_the_letter() -> Result<()> {
    let world = World::new().await?;
    world.approve("morning", MORNING)?;
    world.mcp("calendar", "off").await?;
    world.reply(0, json!({ "one_off": AROUND }))?;
    let recovered = Outcome::Recovered(json!("Invitation: Standup at 10:00"));
    assert_eq!(world.run(DAY).await?, recovered);
    // One letter, although both programs send it.
    let records = json!(["mail: Good morning", "Invitation: Standup at 10:00"]);
    assert_eq!(world.records().await?, records);

    let asked = &world.asked()[0];
    let calls = asked["calls"].as_array().unwrap();
    assert_eq!(calls[0]["args"]["text"], "Good morning");
    assert_eq!(calls[0]["state"], "done");
    assert_eq!(
        (&calls[1]["state"], &calls[1]["code"]),
        (&json!("refused"), &json!("unavailable"))
    );
    assert_eq!(asked["source"], MORNING);
    Ok(())
}

#[tokio::test]
async fn an_unknown_outcome_is_not_repeated_by_the_agent() -> Result<()> {
    let world = World::new().await?;
    world.approve("morning", MORNING)?;
    world.mcp("mail", "lost").await?;
    world.reply(0, json!({ "one_off": AROUND }))?;
    assert!(matches!(world.run(DAY).await?, Outcome::NeedsUser(_)));
    assert_eq!(world.asked()[0]["calls"][0]["state"], "unknown");
    assert_eq!(world.records().await?, json!(["mail: Good morning"]));
    Ok(())
}

#[tokio::test]
async fn a_changed_tool_leads_to_a_fix_that_waits_for_the_user() -> Result<()> {
    let world = World::new().await?;
    world.approve("morning", MORNING)?;
    world.mcp("calendar", "changed").await?;
    let fixed = MORNING.replace("day:", "date:");
    world.reply(
        0,
        json!({ "one_off": fixed, "fix": fixed, "note": "day is now date" }),
    )?;
    let recovered = Outcome::Recovered(json!("10:00 Standup"));
    assert_eq!(world.run(DAY).await?, recovered);
    // The failed version was rejected before its first call.
    assert_eq!(world.asked()[0]["calls"], json!([]));
    assert_eq!(world.asked()[0]["failure"]["status"], "rejected");

    assert_eq!(world.jobs.job("morning")?.source, MORNING);
    assert!(world.jobs.notices()[0].contains("a fix waits for approval. day is now date"));
    world.jobs.accept("morning", DAY)?;
    assert_eq!(world.run(2 * DAY).await?, completed("10:00 Standup"));
    assert_eq!(world.asked().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_missing_login_goes_to_the_user_once() -> Result<()> {
    let world = World::new().await?;
    world.approve("morning", MORNING)?;
    world.mcp("calendar", "login").await?;
    for day in 1..4 {
        assert!(matches!(world.run(day * DAY).await?, Outcome::NeedsUser(_)));
    }
    assert!(world.asked().is_empty());
    let notices = world.jobs.notices();
    assert_eq!(
        notices,
        ["morning: sign in to use mcp.calendar.list-events"]
    );
    Ok(())
}

#[tokio::test]
async fn a_repeated_failure_and_the_budget_limit_agents() -> Result<()> {
    let mut world = World::new().await?;
    world.jobs = World::open(&world.dir, 2)?;
    for name in ["morning", "second", "third"] {
        world.approve(
            name,
            "return await mcp.calendar['list-events']({ day: 'x' });",
        )?;
    }
    world.mcp("calendar", "off").await?;
    for turn in 0..3 {
        world.reply(turn, json!({ "note": "No way around it" }))?;
    }
    for minute in 0..5 {
        world.run(DAY + minute * 60).await?;
    }
    assert_eq!(world.asked().len(), 1);
    for name in ["second", "third"] {
        world.jobs.run(&world.meissa, name, DAY + 600).await?;
    }
    assert_eq!(world.asked().len(), 2);
    assert!(world.jobs.notices().last().unwrap().contains("budget"));

    // The limit survives a restart and ends after a day.
    world.jobs = World::open(&world.dir, 2)?;
    world.run(DAY + 900).await?;
    assert_eq!(world.asked().len(), 2);
    world.run(2 * DAY + 900).await?;
    assert_eq!(world.asked().len(), 3);
    Ok(())
}

#[tokio::test]
async fn an_agent_cannot_use_more_than_the_job_could() -> Result<()> {
    let world = World::new().await?;
    let access = ["mcp.calendar", "machine.records.append"]
        .map(String::from)
        .to_vec();
    let source = "return await mcp.calendar['list-events']({ day: 'x' });";
    world.jobs.approve("morning", source, access, DAY, 0)?;
    world.mcp("calendar", "off").await?;
    world.reply(
        0,
        json!({ "one_off": "return await mcp.mail.search({ query: 'x' });" }),
    )?;
    world.reply(1, json!({ "one_off": "return 'No calendar today';" }))?;
    let recovered = Outcome::Recovered(json!("No calendar today"));
    assert_eq!(world.run(DAY).await?, recovered);
    let asked = world.asked();
    assert!(!asked[0]["types"].as_str().unwrap().contains("search"));
    let problem = asked[1]["problems"][0]["message"].as_str().unwrap();
    assert!(problem.contains("'mail' does not exist"), "{problem}");
    Ok(())
}

#[tokio::test]
async fn schedules_survive_sleep_edits_overlap_and_restarts() -> Result<()> {
    let mut world = World::new().await?;
    let slow = "await mcp.calendar['list-events']({ day: 'x' }); return 'approved';";
    world.approve("morning", slow)?;
    assert!(world.jobs.due(DAY - 1)?.is_empty());
    assert_eq!(world.jobs.due(5 * DAY + 10)?, ["morning"]);
    assert!(world.jobs.due(5 * DAY + 20)?.is_empty());
    assert_eq!(world.jobs.due(6 * DAY)?, ["morning"]);

    // An edited file waits for approval. The approved text still runs.
    std::fs::write(world.jobs.file("morning"), "return 'edited';")?;
    assert_eq!(world.run(6 * DAY).await?, completed("approved"));

    world.mcp("calendar", "off").await?;
    world.reply(0, json!({ "note": "x" }))?;
    let (first, second) = tokio::join!(world.run(7 * DAY), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        world.run(7 * DAY).await
    });
    assert!(matches!(first?, Outcome::NeedsUser(_)));
    assert_eq!(second?, Outcome::AlreadyRunning);

    // Machine stops in the middle of a run.
    {
        let run = world.run(9 * DAY);
        let _ = tokio::time::timeout(Duration::from_millis(100), run).await;
    }
    world.jobs = World::open(&world.dir, 5)?;
    assert!(
        world
            .jobs
            .notices()
            .last()
            .unwrap()
            .contains("its outcome is unknown")
    );
    world.mcp("calendar", "on").await?;
    assert_eq!(world.run(10 * DAY).await?, completed("approved"));
    Ok(())
}
