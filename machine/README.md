# Meissa Machine

Both text adapters implement [Provider and DialogSegment](dialog-segment/src/lib.rs). The [experimental CLI](../experiments/agent-session/README.md) exercises them. The [Machine design](../docs/machine.md) describes the planned agent loop, tools and persistence.

Run `cargo test --locked --offline --workspace` from the repository root after dependencies are cached. The [offline provider tests](provider-tests/README.md) require the installed `claude` binary on PATH. Both adapters use local HTTP servers with dummy credentials during tests.

- OpenAI uses the [direct probe's registration](../experiments/openai-direct/README.md), the first visible model and streamed Responses with storage disabled. History stays in memory. Valid access tokens are cached within this process across messages and segments until 90 seconds before expiry. A new executable may prompt for Keychain access. Run one OpenAI experiment at a time to avoid competing refreshes.
- Claude Code runs with tools disabled and streams JSON. The first call specifies a session ID. Subsequent processes resume that ID. Claude manages its own local transcript. Multiple input messages become one prompt separated by blank lines on this adapter. It remembers the additional message IDs in memory. Only the first ID survives in the transcript.

## Provider failures

Adapters publish `Event::Failed(ProviderError)` on the segment stream. [OpenAI](openai/src/error.rs) reads HTTP status, numeric Retry-After seconds and structured Responses errors before discarding the payload. [Claude](claude/src/error.rs) classifies failed CLI records, including flagged API errors. Ordinary answer text never determines provider health.

The [shared type](dialog-segment/src/error.rs) carries only a category, optional timing information or a fixed application label. Cancellation remains a separate event. An interrupted response with no known outcome yields `DeliveryUnknown`. A category alone does not authorize resubmission. Queue and retry policy belong to the orchestrator.

## Replay and recovery

Save the segment ID and the opaque cursor returned with each accepted input and final answer. Pass a checkpoint to `Provider::open`. The returned `OpenedSegment` contains the control handle and one event stream. The provider queues available records strictly after the saved cursor before it returns. New events follow on the same stream. A pending request with no verifiable outcome cannot be resubmitted. Start, text deltas, completion, failure and cancellation are live notifications only. Drain the stream promptly because each receiver has an unbounded queue.

Claude locates the saved transcript under the configured home. To select the file explicitly, call `segment_claude::resume(id, path, after)`. Both paths read a snapshot before returning. Give the previous writer time to finish first. The adapter does not watch external writes. The first message ID identifies the batch sent to Claude. An unmatched input blocks new sends until the transcript is reconciled. Never automatically retry missing acknowledgments. Compaction, branches and tool history are outside this reader's scope.

OpenAI HTTP builds a new segment from committed text pairs. A local acceptance event does not confirm remote delivery. The WebSocket experiment can also reuse a matching warm connection. SQLite checkpoint persistence lives in the Machine experiment. The `replay-check` feature lets the diagnostic CLI and contract tests seek within a live in-memory log.
