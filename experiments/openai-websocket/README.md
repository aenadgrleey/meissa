# OpenAI Responses WebSocket experiment

This crate retains the single-connection probes and named stream experiments. The [production provider](../../machine/openai/src/lib.rs) now owns the [connection pool](../../machine/openai/src/websocket/pool.rs). Machine and both CLIs use the production driver.

## What was verified

Five offline tests use a real loopback WebSocket handshake and scripted Responses events. They cover disposable segment handles, cursor replay, incremental requests, interleaved streams, late output after cancellation, cache loss, structured recovery after disconnection and avoiding duplicate sends. Three pool tests in the production workspace cover instance and cursor isolation, capacity, idle eviction and expiration. The [Machine test](../../machine/orchestrator/src/tests.rs) alternates A, B, A, B over two loopback sockets and verifies a cold restart. The offline tests use only dummy credentials.

On 2026-12-21 the live two-turn test passed with ChatGPT plan OAuth and `gpt-6.3-astra` on the public Responses WebSocket. The first request used `store: false`. A new handle recalled the UUID using only the follow-up input and `previous_response_id` on the same connection. Live reconnection remains untested.

### ChatGPT account and beta header comparison

The original registration hit `subscription_sharing_usage_limit_exceeded` during the first comparison. A separate validated registration completed the comparison. Two authenticated sockets were open at the same time on that second account. Both completed the untagged control and both rejected `stream_id: "main"` with HTTP 400 in an error event. One socket sent `OpenAI-Beta: responses_websockets=2026-02-06`, the other omitted it. The header did not enable named streams. The service's reason for this capability difference remains unknown. These observations do not establish a global connection limit.

For an explicit live comparison use `MEISSA_WS_PROFILE=second MEISSA_ALLOW_KEYCHAIN_PROMPT=1 cargo test --offline --locked --manifest-path experiments/openai-websocket/Cargo.toml live_beta_comparison -- --ignored --nocapture`. Read both diagnostic lines. A controlled rejection is a valid experimental outcome. Omit the profile variable to select the original registration. The experiment uses one process per comparison. Do not run concurrent refreshes for the same registration across processes.

Each named registration has its own Keychain entry and in-process token cache. The existing `account` and shared `host` entries retain their names. A missing named profile starts OAuth in Zen. Labels are lowercase ASCII letters, digits and hyphens, up to 48 characters. The app never switches profiles automatically. The helper checks a newly registered subject against the original account. It does not enumerate other named registrations or manage logout.

### Raw socket probes, 2026-12-21

The [probes](src/transport/probes.rs) use the same account flow, model, endpoint and `store: false`. They bypass client-side scheduling and automatic history reconstruction.

- Named streams. Three fresh connections sent identical requests except for the optional field. Omitting it returned READY. Both `stream_id: "main"` and a valid UUID produced a 400 `invalid_request_error` event identifying `stream_id` as an unsupported parameter. The WebSocket handshake succeeded in each case.
- Alternating dialogs. A and B each acknowledged a different UUID on the same unnamed connection. Continuing A after B returned `previous_response_not_found`. Continuing B returned its exact UUID. Do not depend on arbitrary earlier parents remaining available.
- Concurrent submission. Both requests were written before reading any events. The first response was created at 458 ms and completed at 3903 ms. The second was created at 4610 ms and completed at 5792 ms. Both outputs matched. One response was active at a time. These are observations of one run, not latency guarantees.

Run explicitly with `MEISSA_ALLOW_KEYCHAIN_PROMPT=1 cargo test --offline --locked --manifest-path experiments/openai-websocket/Cargo.toml live_socket_probes -- --ignored --nocapture`. This consumes ChatGPT usage. Inspect the individual outcomes in the log. Negative API responses are diagnostic results. No API-key account was tested.

The [ChatGPT integration guide](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference) documents the HTTP endpoint. The [Responses WebSocket guide](https://developers.openai.com/api/docs/guides/websocket-mode) documents named streams and incremental continuation.

## Running

From the repository root, after dependencies are cached:

- Offline: `cargo test --offline --locked --manifest-path experiments/openai-websocket/Cargo.toml`.
- Live, with a previously authorized test binary: `cargo test --offline --locked --manifest-path experiments/openai-websocket/Cargo.toml live_recall -- --ignored --nocapture`.
- To explicitly allow a macOS Keychain prompt for the live test, prefix that command with `MEISSA_ALLOW_KEYCHAIN_PROMPT=1`.

The ignored test uses the existing Meissa registration, may refresh the token through the shared helper, and consumes ChatGPT plan usage if authorized. Run only one Meissa OpenAI process during the test. It sends a random UUID, expects READY, releases the segment handle, opens another handle for the same segment and asks for the UUID without resending it. It checks that both turns streamed, used the same socket and stream, and completed without a full-history fallback. No model outputs or credentials are printed.

## Boundaries

`Transport` exposes a single raw connection for diagnostics. Named stream multiplexing remains experimental and has passed only on loopback. Production uses one unnamed channel per connection. See the [Machine notes](../../machine/README.md#replay-and-recovery) for the active recovery policy.
