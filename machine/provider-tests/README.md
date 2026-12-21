# Offline provider tests

Run `cargo test --workspace --locked --offline` from the repository root after fetching the dependencies. The integration suite alone runs with `cargo test --locked --offline -p provider-tests`. Install the official `claude` executable on PATH. The suite was verified with Claude Code 2.1.330 on macOS. Tests need loopback networking and permission to start local processes. They do not require a provider account.

## Common provider contract

[providers.rs](tests/providers.rs) runs the same scenarios against every registered segment adapter. A factory returns a fixture owner and an `OpenedSegment` from `Provider::open`. The same stream carries replay and live records. The diagnostic `replay-check` feature also checks in-memory cursors without adding methods to the control handle. The owner keeps the temporary directory and server alive. Register another implementation with `contract!(name, factory)`. The shared scenarios check:

- ordered input and streaming, two-turn recall, replay after a cursor and subsequent live delivery
- duplicate IDs, invalid input, unknown cursors and overlapping sends
- cancellation after the first delta, malformed output, an explicit failure and an early EOF

Teach a new fixture the prompts in [the contract](tests/providers.rs). The first normal reply is `привет`. The prompt `second` must check the prior exchange before replying `again`. The prompts `stall`, `failed`, `malformed` and `truncated` each send a partial delta before their respective fault.

## Protocol boundaries

[OpenAI](tests/support/openai.rs) serves Responses over a WebSocket on a random port at 127.0.0.1. The test feature ties the loopback endpoint to a fixed dummy credential. The fixture checks incremental input, parent rejection, replay of opaque output items, and interrupted writes. A separate [OAuth refresh test](../openai-auth/src/refresh_tests.rs) exercises form submission and token rotation with synthetic values. Neither path reads Keychain.

[Claude Code](src/lib.rs) runs the installed binary with `--bare`, an isolated home, a temporary config directory and a dummy API key. A launcher sets environment variables and replaces itself with Claude using `exec`. The only simulated component is the Anthropic Messages endpoint at `ANTHROPIC_BASE_URL`. It streams events over HTTP on a random loopback port and checks the conversation history on the second request. Claude owns the actual stream-json protocol, transcript and `--resume` behavior. The suite does not use a signed-in profile or require a router.

[Recovery tests](tests/support/recovery.rs) kill a child running the adapter after it checkpoints the input cursor. The HTTP server holds the rest of the response until the client dies. Claude finishes the turn and writes its transcript. A new adapter reads the missing answer once and continues the same conversation. The tests also cover missed delivery, API errors, malformed records and duplicate cursors. Recovery reads a snapshot. Live file watching and SQLite persistence remain outside this test.
