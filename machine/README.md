# Meissa Machine

The Rust CLI currently supports text conversations. Both adapters implement [AgentSession](session/src/lib.rs). The [Machine design](../docs/machine.md) describes the planned agent loop, tools and persistence.

## Try it on macOS

From the repository root, run `cargo run --locked -- openai`. Use `claude` as the last argument for Claude Code. The default executable is `claude`. Set `CLAUDE_CODE_EXECUTABLE` to select a signed-in CLI profile.

Keep the process open. Type `/new` to start another session with fresh context or `/exit` to quit. Ctrl+C during generation requests cancellation and exits. Each live request consumes subscription usage.

- OpenAI uses the [direct probe's registration](../experiments/openai-direct/README.md), the first visible model and streamed Responses with storage disabled. History stays in memory. Valid access tokens are cached within this process across messages and sessions until 90 seconds before expiry. A new executable may prompt for Keychain access. Run one OpenAI experiment at a time to avoid competing refreshes.
- Claude Code runs with tools disabled and streams JSON. The first call specifies a session ID. Subsequent processes resume that ID. Claude manages its own local transcript. Multiple input messages become one prompt separated by blank lines on this adapter.

## Check

Run `cargo test --locked --offline --workspace` after dependencies are cached. The offline CLI fixture checks the session ID and resume flags without contacting a provider.

Append `--check` after the provider name for a live check. The client asks for a random UUID twice, checks that the second prompt can omit it, compares the streamed text with both final answers and replays the second reply from the first reply's cursor.

## Scope

`subscribe(after)` returns an error for a cursor outside the session. Both replay and live reads use the same in-memory event vector. A notification only tells readers to check the vector. The log grows for the lifetime of the session. No cursor survives a restart. Replaying events does not issue network requests. The client serializes submissions and the adapters reject overlapping sends. Local cancellation does not guarantee that upstream inference stopped.
