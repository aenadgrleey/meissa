# Machine orchestrator

The [Machine CLI](../../cli/README.md) is one client of this library. The host opens a [MachineStore](src/store.rs), configures [providers and agents](src/registry.rs) and runs one [MachineOrchestrator](src/orchestrator.rs) per store. An empty registry is valid.

Clients append `Created`, `Message`, `Switch`, `Retry` and `Cancel` to a dialog. `ResumeProvider` uses the nil dialog ID. Subscribe before reading the journal with `store.journal().since(...)` and keep the last applied sequence. Notifications can coalesce. `live()` provides ephemeral envelopes to trusted local observers. Each `AnswerDelta` refers to its `AnswerStarted` UUID. A slow or late subscriber may miss updates. The committed answer is authoritative.

The [event contract](../../contracts/README.md) separates commands, facts and feedback. For cancellation the [executor](src/executor.rs) writes `CommandAccepted` before signalling the task, then `Cancelled` on confirmation or `CommandFailed` if the task ends without confirming. An idle or duplicate cancellation gets `CommandRejected`. All feedback refers to the command UUID. Other commands currently rely on their domain events. After a restart an accepted cancellation without a terminal result receives `CancellationNotConfirmed`. It cannot target a new task.

The [SQLite upgrade](src/schema.rs) assigns event UUIDs once, retains local sequence numbers and moves old summaries into `dialog_summaries`. Earlier timestamps are unknown (zero). The upgrade leaves earlier causal links unset. A broken summary boundary rolls back the upgrade. Older binaries cannot read the new summary format.

For the local prototype each database stores a stable owner Machine UUID. Cloning a database copies that identity. Independent Machines must use independent databases. `AgentRegistry::announce_change` explicitly records a notification for selected peer Machines. It contains only the agent ID. Adding an agent never triggers automatic publication. No network delivery or import is implemented.

[MachineStore](src/store.rs) opens one SQLite connection. Clients submit commands through `append`. The executor commits results through the same store. Subscribers receive the latest journal sequence after commit.

- [EventStore](src/store/events.rs) inserts the journal record and any private checkpoint or summary. Readers use `store.journal()` for journal pages and dialog history.
- [ProjectionStore](src/store/projections.rs) applies the [dialog reducer](src/projection.rs) in the same transaction. Readers use `store.projections()` for the directory and [scheduling snapshots](src/store/snapshot.rs). Opening the store rebuilds missing projections in pages and resumes interrupted builds at the last committed position.

The [scheduler](src/scheduling.rs) reads pending dialogs at startup and changed dialogs on subsequent wakes. It supplies a snapshot of each page to the [pure decision function](src/decide.rs). The orchestrator executes the selected effects. Workers commit their own results. The executor reserves each dialog until the scheduler observes the final sequence of the result transaction. A local one-second tick checks deadlines in memory. Missed ticks coalesce and never enter the journal. Reading a journal position or launching a task leaves all messages pending. A committed answer consumes its exact batch when applied. A `Send` effect carries the message IDs up to the next switch. Independent dialogs can run concurrently. A switch creates a fresh segment and carries forward only the summary. Stop accepting commands before signalling shutdown so the orchestrator can drain the queues.

The [scheduling design](../../docs/dialog-scheduling.md) describes projection recovery, the inputs to `decide` and task ownership.

The [driver](src/driver.rs) commits a start event with its checkpoint before sending. The executor commits the answer or summary with the resulting cursor. On restart it checks unfinished requests against provider history. An unknown outcome blocks the dialog until reconciliation succeeds. See [failure policy](src/policy.rs) for provider pauses.

Use a private local file. SQLite stores dialog text, instructions and summaries in plaintext. All writers must use the same store. The library currently hosts text conversations only.

Run `cargo test --locked --offline -p dialog-orchestrator` from the repository root with cached dependencies and Claude Code on PATH. The [integration tests](tests/dialogs.rs) use loopback endpoints.
