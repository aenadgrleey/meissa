# OpenAI Responses WebSocket experiment

Standalone Rust implementation of Machine's [DialogSegment](../../machine/dialog-segment/src/lib.rs) for text-only turns. The optional experimental-profiles feature of the shared OAuth helper supports named accounts. A Tokio runtime must be active when creating a provider.

## What was verified

Five offline tests use a real loopback WebSocket handshake and scripted Responses events. They cover disposable segment handles, cursor replay, incremental requests, interleaved streams, late output after cancellation, cache loss, structured recovery after disconnection and avoiding duplicate sends. Three additional pool tests cover instance and cursor isolation, capacity, idle eviction and expiration. The [Machine test](../machine/src/tests.rs) alternates A, B, A, B over two loopback sockets and verifies a cold restart. The offline tests use only dummy credentials.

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

- `Provider::chatgpt("gpt-6.3-astra", None)` creates one [pool](src/pool.rs) per registered provider instance. The second argument can select a named account. Connections open lazily using the existing [auth helper](../../machine/openai-auth/src/lib.rs). The loopback test endpoint uses dummy credentials.
- `Provider::open` reserves a slot for the logical segment. A warm continuation requires the saved native segment ID and answer cursor to match the cached entry. A miss rebuilds user and assistant messages from the supplied history. Only a successful, reusable turn returns to the pool. Dropping an unfinished lease releases capacity and discards the connection.
- The experiment allows four slots per instance and expires idle entries after 60 seconds. These are local choices. When full, the pool evicts the least recently used idle entry. If every slot is active, the caller waits before staging a request. The pool never evicts an active segment.
- The low-level `Transport` supports single-connection probes. Its segment log, accepted message IDs, structured model history and connection-specific continuation link live in memory. After eviction or restart Machine can restore only committed text pairs.
- Each successful turn appends the exact user items and returned output items to history, including encrypted reasoning if returned. The next create frame includes only new input, the prior response ID and the same lane. Server storage is disabled throughout.
- The driver reconstructs full input for the next explicit send on a new connection. It retries a request once only when the server rejects the parent ID with `previous_response_not_found` before any output or progress. A dropped socket or failed write fails in-flight turns as uncertain. The driver never automatically resends those inputs. Acceptance is local, not proof of delivery.
- Same-segment sends are serialized. The default ChatGPT transport uses one unnamed stream per connection. The pool assigns concurrent segments distinct transports. A single raw transport rejects a second concurrent segment. Use `Transport::chatgpt_named` only for experiments with named streams. That variant supports up to 32 streams and has passed multiplexing tests only on loopback. Local cancellation and timeout retire that stream, suppressing late output without closing other lanes. This does not guarantee the provider stops generation or billing. Opening and writing the socket can delay cancellation.
