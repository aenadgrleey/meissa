# Machine: first local agent

Design snapshot, 2026-12-21. The [transport experiment](../experiments/agent-session/README.md) exercises the session interface. The [Machine library](../machine/README.md) implements text-only OpenAI and Claude sessions with in-memory replay. SQLite, the agent loop and tools below are planned. The first milestone is a terminal conversation that survives a restart. One agent has one tool, `exec`. The [direct probe](../experiments/openai-direct/README.md) tested sign-in and a synthetic tool result. It never ran a command or recovered a dialog.

Nash chose a provider-independent model, a single entry point for shell execution and one batch for all pending messages. The SQLite mapping, adapter choice and approval flow below are proposals.

## C4 levels 1 and 2: context and containers

The user talks to Meissa. Meissa sends context to an LLM provider and runs approved commands on the user's Mac. The local build has one Rust process with a CLI and one SQLite database. Credentials stay in Keychain. The Server, sync and Android belong to the [wider system](architecture.md) and do not participate in this milestone.

## C4 level 3: components

```mermaid
flowchart TB
    user["User"] <--> cli
    subgraph machine["Machine · one Rust process"]
        cli["CLI"] <-->|messages, output, approval| runner["DialogRunner"]
        runner <-->|read history, append events| db[("SQLite log")]
        runner <-->|send, cancel, subscribe| session["AgentSession"]
        native["Native session"] -. implements .-> session
        native --> runtime["Runtime"]
        runtime <-->|request, stream| provider["Provider"]
        openai["OpenAI adapter"] -. implements .-> provider
        runtime <-->|call, result| exec["Exec"]
        exec <--> terminal["Terminal"]
    end
    openai <-->|HTTPS| api["OpenAI Responses API"]
    terminal <-->|approved command, output| shell["Local shell"]
```

## C4 level 4: code boundaries

### Long-lived session contract

Decided with Nash, 2026-12-21. A dialog can outlive an agent session. An agent creates a session or resumes it by ID. The same subscription spans multiple batches and context compactions. There is no separate `Run` object, table or ID. The existing `run_started` and `run_finished` names describe events in the session.

```rust
trait AgentSession {
    fn id(&self) -> SessionId;
    async fn send(&self, messages: Vec<Message>) -> Result<()>;
    async fn cancel(&self) -> Result<()>;
    fn subscribe(&self, after: Option<Cursor>) -> Result<EventStream>;
}
```

`DialogRunner` subscribes once and serializes sends per dialog. A successful send acknowledges submission. The stream reports completion, cancellation or failure. Cancel targets the current work. Keep subsequent messages queued until the current work ends. Snapshot all pending messages in order for the next send. Keep batch selection in one function so a Machine setting can change it later.

### Subscription and recovery

`subscribe(None)` starts with the first available event. A cursor belongs to one session and is exclusive. Replay and live delivery form a single ordered stream. No separate history call is needed.

Implemented for text sessions: only accepted inputs and final answers carry opaque cursors. Live deltas and lifecycle notifications are transient. Claude can reload a saved, quiescent transcript using its session ID and path. OpenAI replay is in memory. See [recovery limits](../machine/README.md#replay-and-recovery).

Proposed persistence:

- Each durable event carries a stable cursor. Save the projected record and the last applied cursor in one SQLite transaction. Deduplicate retries by session and cursor. A cursor is independent of the server's sync order.
- Read from one ordered source for both replay and live updates. If the adapter has separate sources, buffer live events before reading history and reconcile their overlap by stable identity. Report a gap explicitly if the adapter cannot establish continuity. Never silently skip to the live tail.
- The native session owns its history in Meissa. For a Claude Code session, Claude's local transcript is authoritative for what it recorded. Keep the mapping to its session ID on the Machine. SQLite projects that history for Meissa. Before shipping this adapter, verify which messages, tool results and compaction events survive a restart and how live and stored identifiers correspond. Treat unrecoverable streaming deltas as display data.
- If a command could have executed before a disconnect, reconcile its result before continuing. A missing result leaves the outcome unknown. Resubscribing never resends a message or executes a command.

### Native session

- `Runtime` owns the loop. It passes Meissa messages and the sole tool definition to `Provider`. It waits for complete arguments, emits a tool call, receives its result and continues until a final answer or failure.
- `Provider.stream(request)` yields Meissa events such as text deltas, complete tool calls, completion and failure. The adapter translates wire types and handles authentication. It has no database handle. Use a scripted provider for tests and try direct OpenAI first. The choice for the full product remains open.
- `Exec` validates the command. `Terminal` is the sole shell entry point. Require independent review and explicit approval of the exact command and destination before execution. Route the approval request through the runner to the CLI. A denial returns a tool result without starting a process. Local execution only. The wider product requires [phone approval](priorities.md).
- Agent instructions, provider, model and permissions belong to the Machine. Record the provider and model used for each batch. Whether editable provider profiles also live in SQLite is open.

### Proposed local log

Each event belongs to a session. Use a local sequence for this offline prototype. The synced design uses server order. Keep provider payloads and credentials out of the shared record format.

```text
message
run_started { answers_up_to, provider, model }
tool_call { call_id, name, command }
tool_result { call_id, status, bounded_output, truncated }
answer_chunk ...
answer { text }
run_finished
```

Persist the call before dispatch and the result before continuing inference. A run may have zero or more call/result pairs. Commit the full answer and finish together. Rebuild context from messages, paired calls and results, and full answers. Exclude display chunks. A call missing its result after a crash has an unknown outcome. Never replay it automatically.

## Acceptance demo

1. Start an empty dialog. Ask the agent to run `uuidgen` once and return its output. Inspect the single advertised tool, review the command and approve it. Match the generated UUID against the stored result and final answer.
2. Restart the process and reopen the dialog. Ask for the same UUID without running anything. Verify the answer matches and the log still has exactly one tool call. Verify the second request used local history without a provider session ID.
3. Decline a second command. Verify no process starts and the log records denial. Simulate a crash after dispatch and verify reopening never reruns the command.
4. With a scripted provider, hold one run open, submit three messages and release it. Verify one new run receives all three in order and emits one final answer.
5. Disconnect after a stored event. Append one event while disconnected and another during replay. Resume from the saved cursor and verify both appear once, in order, without a second send. Repeat with a duplicate and an unavailable cursor. Verify deduplication and an explicit gap respectively.
