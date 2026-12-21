# Local Machine experiment

A standalone Rust CLI exercises the Machine design against the existing text-only adapters. There is no server, sync, plugin loader, shell tool or background daemon. The experiment is outside the production workspace.

## Run from the repository root

Run `cargo run --locked --manifest-path experiments/machine/Cargo.toml -- experiments/machine/local.db`. Use a new private database in a trusted directory. Opening a database can resume pending requests and launch configured executables. Dialogs, summaries and instructions are plaintext. Only one process can own the database. Live sends and summarization consume provider usage.

At the prompt, enter one command per line:

```text
/provider personal claude
/agent writer personal Write short answers.
/agent reviewer personal Look for unsupported claims.
/new writer
Remember that I chose SQLite.
/switch reviewer
What did I choose?
/quit
```

Reopen the same database in the same working directory. Use `/list`, `/use DIALOG_ID` and `/history`. Plain text queues a message. `/cancel` targets the selected dialog's current generation. EOF and `/quit` drain work. `/retry` rechecks uncertain delivery or unblocks failed setup. It never resends an in-flight batch with unknown delivery. Use `/help` for command syntax.

- `/provider NAME claude [EXECUTABLE [CLAUDE_HOME]]` uses the installed Claude Code by default. The home argument locates transcripts only. For a custom profile supply a trusted launcher that selects the same home. Paths must be single tokens. Claude resumes from a completed text transcript with its native ID and the saved cursor. Compaction, branches, external writers and tool records are unsupported.
- `/provider NAME openai` uses the existing ChatGPT registration. All OpenAI entries share that registration. The adapter picks its first visible model and fetches the catalog again each time. Agent instructions are user text. Neither adapter accepts per-agent model settings or system instructions through the current contract. Tools stay disabled.
- `/provider NAME ws` uses the original ChatGPT registration over WebSocket. `/provider NAME ws second` selects the named Keychain registration `account:second`. A new label can open browser sign-in. Use distinct names per provider instance and check `/list` before sending. Only the WebSocket driver supports named OpenAI accounts here. The WS model is fixed to `gpt-6.3-astra`. Each busy dialog uses an independent socket. Each provider instance owns a [pool](../openai-websocket/src/pool.rs) of up to four connections. Idle connections expire after 60 seconds. Cold starts rebuild user and assistant text roles from successful batches. Native reasoning items are not persisted.
- Switching from a segment with answers asks its current provider for a summary. The next segment receives only this context plus its own instructions and new messages. A switch can therefore share sensitive information across provider instances. The summary prompt cannot guarantee redaction. An empty segment passes the previous summary through without another call.

## Failure handling

The [orchestrator](src/orchestrator.rs) projects provider pauses from durable events. [Policy](src/policy.rs) distinguishes provider-wide failures from dialog-specific failures. Queued messages stay in order during a pause. A pause applies to one registered provider name. Aliases for the same account are not linked. Already active requests can finish. There is no implicit switch to another account.

- A sign-in failure, exhausted quota, throttling or an unavailable provider pauses new sends across its dialogs. A future reset timestamp or positive retry delay schedules resumption. Otherwise `/resume NAME` explicitly releases all queues on that instance. A plain HTTP 429 carries no reset information here.
- Context overflow and unclassified errors block that dialog until `/retry`. A queued switch stays behind earlier messages. Manual intervention may be necessary if the current agent cannot summarize.
- Uncertain delivery retains the dispatch checkpoint. Restart and `/retry` only reconcile it. The experiment can recover Claude text transcripts but cannot prove delivery after a lost OpenAI response.
- OpenAI HTTP, SSE, WebSocket and Claude Code emit [typed failures](../../machine/dialog-segment/src/error.rs) on the segment stream. Queue policy consumes the event directly. The original [fixture suite](../provider-failures/README.md) is independent of this CLI.

## What the experiment established

The CLI and orchestrator share a local event log. Commands are durable before dispatch. A watch notification only wakes readers, which catch up by sequence. Deltas are transient. A single orchestrator rebuilds projections and runs at most one task per dialog. A task owns a segment only for the current batch. A switch splits the queue. Segment IDs survive unloading, and each switch allocates a new one.

`AnswerStarted` fixes the ordered message IDs. `SummaryStarted` records the last covered sequence. Each start and its private driver checkpoint commit together before the network call. The result and driver cursor also commit together. Older databases can still replay `Dispatched` events. An interrupted send requires reconciliation because SQLite cannot tell whether the provider received it.

The [registry](src/registry.rs) reuses a provider instance by its registered name. The OpenAI provider owns all socket selection, expiration and continuation checks. The [original spike](../socket-pool/README.md) explores failure cases separately.

The [offline tests](tests/lab.rs) use the installed Claude Code with a loopback Messages endpoint and a temporary profile. They verify restart, summary routing, A → B → A with three distinct native IDs, and recovery after killing Machine while Claude finishes. The [orchestrator tests](src/tests.rs) use a local Responses endpoint to check isolation, cancellation, batching and the contents of a rebuilt prompt. They do not assess model recall or summary quality.

Run `cargo test --manifest-path experiments/machine/Cargo.toml --offline --locked` with cached dependencies and Claude Code on PATH. No real credentials are required.

## What needs to change before promotion

1. The HTTP adapter currently formats prior pairs as JSON in a user message, losing message roles and native response items. An interrupted OpenAI submission stays unresolved. The Claude provider locates the transcript and validates the cursor. Its snapshot may still be incomplete, in which case retry reconciliation after the writer finishes.
2. Separate account selection from executable lookup. Add an explicit account, model and instruction contract and expose unavailability. Both registries currently use immutable names and insert-only records. No credentials belong in either table.
3. The orchestrator replays the entire log on startup and retains all active-segment text. It checks only dialogs with new events unless a provider resumes, which wakes all queues. SQLite calls and transcript reads are synchronous. Before scaling, measure replay and bound retained history. The local notifications assume all writes use this store.
4. Cancellation or a failed Claude turn can leave an unmatched input in the transcript. The adapter can reject further sends when continuity is uncertain. There is no automatic retry or UI to repair an unresolved segment. The CLI experiment uses a drain on exit rather than a forced shutdown deadline.
