# Meissa Machine

Both provider adapters implement [Provider and DialogSegment](dialog-segment/src/lib.rs). The [Machine orchestrator](orchestrator/README.md) schedules batches, persists dialog events in SQLite and recovers interrupted work. The [CLI](../cli/README.md) connects every local client to one host. The [provider tests](provider-tests/README.md) check individual segments. The [OpenAI agent loop](openai/src/agent.rs) supports [one-shot exec](../docs/cli.md#one-shot-exec) with approval for each command.

Run `cargo test --locked --offline --workspace` from the repository root after dependencies are cached. The [offline provider tests](provider-tests/README.md) require the installed `claude` binary on PATH. The tests use local WebSocket and HTTP servers with dummy credentials.

- OpenAI uses the [Responses WebSocket](openai/src/websocket/mod.rs) for every model request. `Provider::chatgpt()` uses the default Codex OAuth registration and `gpt-6.3-astra`. `Provider::new(model, account)` selects a model and an optional named registration. The [auth library](openai-auth/src/lib.rs) handles OAuth, refresh and usage over HTTPS. The [profile registry](orchestrator/src/registry.rs) supplies the matching credential for each new connection. ChatGPT and Platform API keys use distinct hosts. The optional [macOS setup](../cli/README.md#local-macos-signing) keeps Keychain access in a signed helper across local builds. Refreshes serialize per registration inside one Machine process. Run only one Machine per registration.
- Claude Code runs with tools disabled and streams JSON. The first call specifies a session ID. Subsequent processes resume that ID. Claude manages its own local transcript. Multiple input messages become one prompt separated by blank lines on this adapter. It remembers the additional message IDs in memory. Only the first ID survives in the transcript.

## Provider failures

Adapters publish `Event::Failed(ProviderError)` on the segment stream. [OpenAI](openai/src/error.rs) reads WebSocket handshake status, numeric Retry-After seconds and structured Responses errors before discarding the payload. [Claude](claude/src/error.rs) classifies failed CLI records, including flagged API errors. Ordinary answer text never determines provider health.

The [shared type](dialog-segment/src/error.rs) carries only a category, optional timing information or a fixed application label. Cancellation remains a separate event. An interrupted response with no known outcome yields `DeliveryUnknown`. A category alone does not authorize resubmission. Queue and retry policy belong to the orchestrator.

## Replay and recovery

Save the segment ID and the opaque cursor returned with each accepted input and final answer. Pass a checkpoint to `Provider::open`. The returned `OpenedSegment` contains the control handle and one event stream. The provider queues available records strictly after the saved cursor before it returns. New events follow on the same stream. A pending request with no verifiable outcome cannot be resubmitted. Start, text deltas, completion, failure and cancellation are live notifications only. Drain the stream promptly because each receiver has an unbounded queue.

Claude locates the saved transcript under the configured home. To select the file explicitly, call `segment_claude::resume(id, path, after)`. Both paths read a snapshot before returning. Give the previous writer time to finish first. The adapter does not watch external writes. The first message ID identifies the batch sent to Claude. An unmatched input blocks new sends until the transcript is reconciled. Never automatically retry missing acknowledgments. Compaction, branches and tool history are outside this reader's scope.

Each OpenAI profile owns a [pool](openai/src/websocket/pool.rs) with four slots. A busy segment holds one slot. At capacity a new segment evicts the least recently used idle entry or waits if every slot is busy. Idle entries expire after 60 seconds. These are local defaults.

On a matching segment, native ID and cursor, the driver reuses the socket and sends only new input with its previous response ID. Losing the socket discards that ID. An explicit parent rejection before any progress permits one full request with the in-memory history. Cold starts rebuild user and assistant roles from committed text. Native output items are retained only while cached. A pending send without a confirmed result returns `DeliveryUnknown`. Never retry a lost write automatically.
