use anyhow::{Context, Result};
use dialog_segment::{Cursor, EventStream, OpenedSegment, Record};
pub use provider_tests::ClaudeServer as Claude;
pub use provider_tests::openai;
use std::time::Duration;
pub trait Resume {
    fn resume(&self, id: &str, after: Option<Cursor>) -> Result<OpenedSegment>;
}
impl Resume for Claude {
    fn resume(&self, id: &str, after: Option<Cursor>) -> Result<OpenedSegment> {
        segment_claude::resume_with_binary(id.into(), &self.transcript(id)?, self.launcher(), after)
    }
}
pub async fn next(stream: &mut EventStream) -> Result<Record> {
    tokio::time::timeout(Duration::from_secs(15), stream.recv())
        .await
        .context("No segment event within 15 seconds")?
        .context("Segment closed")
}
