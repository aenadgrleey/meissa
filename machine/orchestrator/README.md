# Dialog orchestrator

The [Machine CLI](../../experiments/machine/README.md) is one client of this library. The host opens a [DialogStore](src/store.rs), configures [providers and agents](src/registry.rs) and runs one [DialogOrchestrator](src/orchestrator.rs) per store. An empty registry is valid.

Clients append `Created`, `Message`, `Switch`, `Retry` and `Cancel` to a dialog. `ResumeProvider` uses the nil dialog ID. Subscribe before reading the journal with `since` and keep the last applied sequence. Notifications can coalesce. `live()` provides ephemeral envelopes to trusted local observers. Each `AnswerDelta` refers to its `AnswerStarted` UUID. A slow or late subscriber may miss updates. The committed answer is authoritative.

The [event contract](../../contracts/README.md) separates commands, facts and feedback. For cancellation the orchestrator writes `CommandAccepted` before signalling the task, then `Cancelled` on confirmation or `CommandFailed` if the task ends without confirming. An idle or duplicate cancellation gets `CommandRejected`. All feedback refers to the command UUID. Other commands currently rely on their domain events. A crash after acceptance can leave cancellation without a terminal result.

The [SQLite upgrade](src/schema.rs) assigns event UUIDs once, retains local sequence numbers and moves old summaries into `dialog_summaries`. Earlier timestamps are unknown (zero). The upgrade leaves earlier causal links unset. A broken summary boundary rolls back the upgrade. Older binaries cannot read the new summary format.

For the local prototype each database stores a stable owner Machine UUID. Cloning a database copies that identity. Independent Machines must use independent databases. `AgentRegistry::announce_change` explicitly records a notification for selected peer Machines. It contains only the agent ID. Adding an agent never triggers automatic publication. No network delivery or import is implemented.

The orchestrator replays the journal through the latest observed sequence before scheduling work. Each [dialog projection](src/projection.rs) groups queued messages up to the next switch. Independent dialogs can run concurrently. A switch creates a fresh segment and carries forward only the summary. Stop accepting commands before signalling shutdown so the orchestrator can drain the queues.

The [driver](src/driver.rs) commits a start event with its checkpoint before sending. It commits the answer or summary with the resulting cursor. On restart it checks unfinished requests against provider history. An unknown outcome blocks the dialog until reconciliation succeeds. See [failure policy](src/policy.rs) for provider pauses.

Use a private local file. SQLite stores dialog text, instructions and summaries in plaintext. All writers must use the same store. The library currently hosts text conversations only.

Run `cargo test --locked --offline -p dialog-orchestrator` from the repository root with cached dependencies and Claude Code on PATH. The [integration tests](tests/dialogs.rs) use loopback endpoints.
