pub mod openai;
use agent_session::{AgentSession, EventStream, Record};
use anyhow::{Context, Result};
pub use provider_tests::ClaudeServer as Claude;
use std::time::Duration;
pub trait Resume {
    fn resume(&self, id: &str) -> Result<Box<dyn AgentSession>>;
}
impl Resume for Claude {
    fn resume(&self, id: &str) -> Result<Box<dyn AgentSession>> {
        session_claude::resume_with_binary(id.into(), &self.transcript(id)?, self.launcher())
    }
}
pub async fn next(stream: &mut EventStream) -> Result<Record> {
    tokio::time::timeout(Duration::from_secs(15), stream.recv())
        .await
        .context("No session event within 15 seconds")?
        .context("Session closed")
}
