# DialogSegment CLI experiment

This standalone client uses the [Machine libraries](../../machine/README.md). The original prototype is archived in commit `5b06edb`.

## Try it on macOS

From the repository root, run `cargo run --locked --manifest-path experiments/agent-session/Cargo.toml -- openai`. Use `claude` as the last argument for Claude Code. The default executable is `claude`. Set `CLAUDE_CODE_EXECUTABLE` to select a signed-in CLI profile.

Keep the process open. Type `/new` to start another segment with fresh context or `/exit` to quit. Ctrl+C during generation requests cancellation and exits. Each live request consumes subscription usage.

## Check

Run `cargo test --locked --offline --manifest-path experiments/agent-session/Cargo.toml` after dependencies are cached. The offline CLI test runs the installed Claude Code against a temporary local Messages endpoint. It checks conversation continuity and a fresh segment without contacting a provider.

Append `--check` after the provider name for a live check. The client asks for a random UUID twice, checks that the second prompt can omit it, compares the streamed text with both final answers and replays the second reply from the first reply's cursor.

## Results

On 2026-12-21 the OpenAI adapter's live test passed. The model acknowledged a fresh UUID with READY and repeated it on the next turn. The access cache was added afterward and tested offline. The personal Claude profile reached its weekly usage limit. The live CLI check passed with the Pachca profile in an empty working directory. Two Claude processes produced four text deltas each. The second resumed the first session and recalled the UUID. In-memory replay after the first reply matched the second reply.

The Claude backfill check passed with a separate two-turn transcript. The input UUIDs supplied over stream-json and the assistant UUIDs from stdout matched the local JSONL records. The final result envelope had a different ID. To repeat the read-only test, set `MEISSA_TEST_TRANSCRIPT` to a synthetic two-turn transcript and run `cargo test --manifest-path experiments/agent-session/Cargo.toml --test claude backfill -- --ignored`. This drops the first adapter, restores a second one and checks the suffix after the first answer. It does not simulate a concurrent external writer.
