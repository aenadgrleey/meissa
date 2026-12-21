# Meissa Machine

Both text adapters implement [AgentSession](session/src/lib.rs). The [experimental CLI](../experiments/agent-session/README.md) exercises them. The [Machine design](../docs/machine.md) describes the planned agent loop, tools and persistence.

Run `cargo test --locked --offline --workspace` from the repository root after dependencies are cached. The [offline provider tests](provider-tests/README.md) require the installed `claude` binary on PATH. Both adapters use local HTTP servers with dummy credentials during tests.

- OpenAI uses the [direct probe's registration](../experiments/openai-direct/README.md), the first visible model and streamed Responses with storage disabled. History stays in memory. Valid access tokens are cached within this process across messages and sessions until 90 seconds before expiry. A new executable may prompt for Keychain access. Run one OpenAI experiment at a time to avoid competing refreshes.
- Claude Code runs with tools disabled and streams JSON. The first call specifies a session ID. Subsequent processes resume that ID. Claude manages its own local transcript. Multiple input messages become one prompt separated by blank lines on this adapter. It remembers the additional message IDs in memory. Only the first ID survives in the transcript.

## Replay and recovery

Save the session ID and the opaque cursor returned with each accepted input and final answer. Reopen a subscription with `subscribe(Some(Cursor::from_saved(value)))`. The first record follows the saved cursor. Unknown cursors fail explicitly. Start, text deltas, completion, failure and cancellation are live notifications only. Drain subscriptions promptly because each receiver has an unbounded queue.

For Claude, call `session_claude::resume(id, path)` with a completed or interrupted text-only transcript from the same CLI profile. It loads a snapshot before subscribing. Give the previous writer time to finish first. The adapter does not watch external writes. The first message ID identifies the batch sent to Claude. An unmatched input blocks new sends until the transcript is reconciled. Never automatically retry missing acknowledgments. Compaction, branches and tool history are outside this reader's scope.

OpenAI replay lasts for the session object’s lifetime. Its accepted event represents local submission. No SQLite checkpoint store exists yet. Replaying records makes no network requests.
