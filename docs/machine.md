# Machine: first local agent

The [Machine library](../machine/README.md) implements OpenAI and text-only Claude segments and persists dialog events in SQLite. The [CLI](../cli/README.md) can resume a conversation after a restart. The [one-shot OpenAI loop](cli.md#one-shot-exec) supports local exec with per-call approval. The [direct probe](../experiments/openai-direct/README.md) tested sign-in and a synthetic tool result.

Nash chose a provider-independent model, a single entry point for shell execution and one batch for all pending messages. The wider approval and sync design below remains a proposal.

The [CLI design](cli.md) runs Shared Core and a Machine node in the `--machine` process. Each terminal Remote is a separate node. Closing the last terminal leaves Machine running.

## C4 levels 1 and 2: context and containers

The user talks to Meissa. Meissa sends context to an LLM provider and runs approved commands on the user's Mac. The host owns SQLite. Each client runs in a separate process. Meissa handles Codex OAuth directly and stores ChatGPT credentials in Keychain. The same workspace supplies the Responses WebSocket and usage checks. Claude Code manages its own sign-ins. API keys come from the Machine environment. The Server, sync and Android belong to the [wider system](architecture.md) and do not participate in this milestone.

```mermaid
flowchart TB
    user["User"] <-->|Terminal| tui["meissa --tui"]
    tui <-->|Unix socket| machine["meissa --machine"]
    remote["Remote"] <-.->|Future sync| server["Server"]
    server <-.->|Future sync| machine
    machine <-->|Read and append| db[("Local SQLite")]
    machine <-->|WebSocket| openai["OpenAI Responses API"]
    machine <-->|Stream JSON| claude["Claude Code process"]
```

## C4 level 3: components

The diagram shows today's journal reader and OpenAI tool loop alongside planned sync. The [scheduling design](dialog-scheduling.md) describes the SQLite projections.

```mermaid
flowchart TB
    user["User"] <--> cli
    subgraph terminal_client["meissa --tui"]
        cli["PlainTerminal"] <-->|Intents and rendering| client["InteractiveApp"]
        client <-->|Effects and changes| transport["MeissaClient"]
    end
    transport <-->|Unix socket| local
    subgraph machine["meissa --machine"]
        local["Client session"]
        local <-->|commands and events| store["MachineStore"]
        sync["Sync · later"] <-.->|replicated events| store
        store -->|append record| journal["EventStore"]
        store -->|apply in same transaction| projections["ProjectionStore"]
        store -->|notify after commit| orchestrator["MachineOrchestrator"]
        projections -->|scheduling snapshot| orchestrator
        clock["Machine clock"] -->|local tick every second| orchestrator
        orchestrator -->|state, pending command IDs, time| rules["Machine decision functions"]
        rules -->|effects| orchestrator
        orchestrator -->|resume provider| store
        orchestrator -->|dialog effects| executor["DialogExecutor"]
        executor -->|task ownership| orchestrator
        executor -->|append progress and results| store
        executor -->|open| provider["Provider"]
        provider -->|segment and events| executor
        executor -->|send, cancel| segment["DialogSegment"]
        segment -->|backfill and live events| executor
        claude["Claude adapter"] -. implements .-> provider
        openai["OpenAI adapter"] -. implements .-> provider
        openai --> runtime["OpenAI tool loop"]
        runtime <-->|call, result| exec["Exec"]
        exec <--> terminal["Terminal"]
    end
    journal <--> db[("Local SQLite")]
    projections <--> db
    claude <-->|Stream JSON| binary["Claude Code process"]
    openai <-->|WebSocket| api["OpenAI Responses API"]
    terminal <-->|approved command, output| shell["Local shell"]
```

## C4 level 4: code boundaries

### Machine orchestration and dispatch

One long-lived orchestrator observes the Machine's local event log through `MachineStore`. Clients append commands and observe results through the store. The orchestrator exposes only its lifecycle to the host.

```rust
impl MachineOrchestrator {
    pub async fn run(self, shutdown: CancellationToken) -> Result<()>;
}
```

The loop accepts `JournalChanged { last_seq }` and `Tick(timestamp)`. The executor commits worker outcomes through `MachineStore`. Each journal write updates the [SQLite projections](../machine/orchestrator/src/store/projections.rs) in the same transaction. [SchedulingState](../machine/orchestrator/src/scheduling.rs) reads pending work at startup and changed dialogs on subsequent wakes. It combines each snapshot with live task ownership after releasing the database lock. Local ticks check deadlines without reading dialog history or writing clock events. **Work must remain discoverable until handled.** Notifications can coalesce. Check for work at startup, on wake and after a task completes, even when no client observes the dialog.

Load a segment on demand. Persist progress and release the in-memory object when the dialog has no outstanding work. Preserve its logical ID. Recheck pending input on completion so a concurrent arrival cannot be lost. Shutting down the Machine is distinct from user cancellation.

Once recovery, any required summary and the previous generation are complete, immediately take an ordered snapshot of all eligible pending messages for the active segment. Persist the selected message IDs before calling `DialogSegment::send` once. Reconcile uncertain submissions before retrying. Later arrivals wait for the next dispatch. There is no deliberate batching delay. The pure `decide` function selects the ordered message IDs for the `Send` effect.

An agent switch separates batches. Never send messages from opposite sides of a switch together.

The [Machine orchestrator](../machine/orchestrator/README.md) commits `AnswerStarted { segment, messages }` or `SummaryStarted { segment, covers_up_to }` and a private driver checkpoint in one SQLite transaction. The network send happens after commit. A crash between these steps can leave even an unsent request awaiting reconciliation. The completion transaction pairs `Answer` or `SummaryFinished` with the resulting driver cursor. Summary text goes into a private table in that transaction. Both summary events use the UUID of the last covered answer. Only the driver reads checkpoint contents.

### Provider extensibility

An agent selects an AuthProfile by stable ID. Each segment captures that choice. Multiple profiles can use the same driver with different accounts. Keep driver lookup in the provider registry and account settings, credentials and native history formats inside the adapter. The orchestrator uses the segment contract and declared capabilities. Adding a driver should require no changes to dialog scheduling or the event log.

Each OpenAI instance owns a [WebSocket pool](../machine/openai/src/websocket/pool.rs). It uses the segment ID to select an idle connection and checks the saved cursor and native ID before continuing. The provider handles connection loss and the scope of `previous_response_id`. The orchestrator never sees sockets or response IDs.

Register built-in drivers directly for the first milestone. [User-installed plugins](priorities.md#user-installed-provider-plugins) are deferred. The internal Rust traits can evolve freely until we need an external contract.

### Opening a segment

The [registry](../machine/orchestrator/src/registry.rs) resolves each configured instance once and keeps an `Arc<dyn Provider>`. OpenAI WebSocket and Claude Code implement the same [contract](../machine/dialog-segment/src/lib.rs). The orchestrator asks the instance to open a segment for each batch or recovery attempt.

```rust
trait Provider: Send + Sync {
    async fn open(&self, request: OpenSegment<'_>) -> Result<OpenedSegment, ProviderError>;
}

struct OpenedSegment {
    segment: Box<dyn DialogSegment>,
    events: EventStream,
}
```

`OpenSegment` carries the logical segment ID, the saved driver checkpoint if any, and the local context needed for reconstruction. The driver owns native history and chooses how to use instructions, summaries and committed turns. Opening must never submit the pending batch.

`OpenedSegment` supplies a control handle and one ordered stream. The provider attaches the reader and queues the replayable suffix before returning. A restored Claude transcript can replay unseen records. After a verified rebuild from completed turns, a fresh native segment starts with a new cursor sequence. A pending submission with no verifiable result stays unresolved. The driver cannot silently reset the cursor in that case. The caller should never have to inspect the transport, locate transcript files or decide how to format history.

### Dialog segment contract

The CLI appends dialog commands to the log. Each switch reserves a new [DialogSegment](glossary.md#conversations) ID. The orchestrator activates it after processing earlier messages and any required summary. Claude → OpenAI → Claude creates three distinct segments, even if OpenAI receives no messages. The first Claude segment stays closed. Restarting the Machine and recovering the active segment preserves its ID.

A segment can span multiple message batches and context compactions. There is no separate `Run` object, table or ID. The [sync design](architecture.md) still uses `run_started` and `run_finished` for wire records. The local experiment has no sync layer.

```rust
trait DialogSegment {
    fn id(&self) -> DialogSegmentId;
    async fn send(&self, messages: Vec<Message>) -> Result<()>;
    async fn cancel(&self) -> Result<()>;
}
```

The driver consumes the returned stream. `DialogExecutor` serializes sends per dialog. A successful send acknowledges submission. The stream reports completion, cancellation or failure. Cancel targets the current work.

Adapters publish `Event::Failed(ProviderError)` on the same stream as the answer. Throttling may carry a relative delay, while a usage limit may include an absolute reset time. Cancellation is distinct. The orchestrator decides which queues to pause. A failed stream never grants permission to replay a request.

### Replay and recovery

Without a cursor, a restored transcript starts with the first available event. A cursor belongs to one segment and is exclusive. Replay and live delivery form a single ordered stream. No separate history call is needed.

Implemented for text segments: only accepted inputs and final answers carry opaque cursors. Live deltas and lifecycle notifications are transient. Claude can reload a saved, quiescent transcript using its session ID and path. OpenAI replay is in memory. See [recovery limits](../machine/README.md#replay-and-recovery).

Proposed persistence:

- Each durable event carries a stable cursor. Save the projected record and the last applied cursor in one SQLite transaction. Deduplicate retries by segment ID and cursor. A cursor is independent of the server's sync order.
- Read from one ordered source for both replay and live updates. If the adapter has separate sources, buffer live events before reading history and reconcile their overlap by stable identity. Report a gap explicitly if the adapter cannot establish continuity. Never silently skip to the live tail.
- The native segment owns its history in Meissa. For a Claude Code session, Claude's local transcript is authoritative for what it recorded. Keep the mapping from segment ID to Claude session ID on the Machine. SQLite projects that history for Meissa. Before shipping this adapter, verify which messages, tool results and compaction events survive a restart and how live and stored identifiers correspond. Treat unrecoverable streaming deltas as display data.
- If a command could have executed before a disconnect, reconcile its result before continuing. A missing result leaves the outcome unknown. Reopening never resends a message or executes a command.

### Native segment

The [OpenAI implementation](../machine/openai/src/agent.rs) accepts only complete function calls. A [Machine handler](../machine/orchestrator/src/exec.rs) associates a single-use approval channel with one message. Local commands and results stay in a private table keyed by answer start and provider call ID. The CLI controller confirms each request over its own socket. The shared journal carries the completed answer. Cross-device approvals and cold reconstruction of native tool items remain open.

- The OpenAI loop offers one tool, `exec`, for up to six sequential calls. It sends each result back to the model over the Responses WebSocket. A denial is a tool result. No process starts on denial.
- The [terminal](../machine/orchestrator/src/terminal.rs) starts the approved executable with literal arguments. The caller must check the working directory and arguments on every request. See the [one-shot protocol](cli.md#one-shot-exec).
- Agent instructions and provider settings belong to Machine. Credential material stays outside the database. [Phone approval](priorities.md) remains planned.

### Local journal and proposed tool events

The [Rust contract](../contracts/README.md) distinguishes commands, facts and feedback. Each record carries a stable UUID and a local sequence. The static scope and optional recipient list determine who may receive each event. A per-recipient envelope omits the local sequence and other recipient IDs. Durable events enter the journal. Ephemeral updates go to live subscribers only. Tool calls and results below are proposals. Text deltas currently bypass the journal.

```text
message
AnswerStarted { segment, messages }
tool_call { call_id, name, command }
tool_result { call_id, status, bounded_output, truncated }
Answer { text }
```

Persist the call before dispatch and the result before continuing inference. A batch may have zero or more call/result pairs. The full answer completes the batch. Rebuild context from messages, paired calls and results, and full answers. Exclude display chunks. A call missing its result after a crash has an unknown outcome. Never replay it automatically.

## Acceptance demo

1. Start an empty dialog. Ask the agent to run `uuidgen` once and return its output. Inspect the single advertised tool, review the command and approve it. Match the generated UUID against the stored result and final answer.
2. Restart the process and reopen the dialog. Ask for the same UUID without running anything. Verify the answer matches and the log still has exactly one tool call. Verify the second request used local history without a provider session ID.
3. Decline a second command. Verify no process starts and the log records denial. Simulate a crash after dispatch and verify reopening never reruns the command.
4. With a scripted provider, hold one run open, submit three messages and release it. Verify one new run receives all three in order and emits one final answer.
5. Disconnect after a stored event. Append one event while disconnected and another during replay. Resume from the saved cursor and verify both appear once, in order, without a second send. Repeat with a duplicate and an unavailable cursor. Verify deduplication and an explicit gap respectively.
