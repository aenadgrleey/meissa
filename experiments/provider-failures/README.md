# Provider failure classification experiment

This is the original classifier experiment. The [shared error type](../../machine/dialog-segment/src/error.rs) and the [OpenAI](../../machine/openai/src/error.rs) and [Claude](../../machine/claude/src/error.rs) classifiers now live in Machine. The WebSocket experiment uses the OpenAI classifier. The text bridge below remains only for historical fixtures.

This standalone crate maps synthetic OpenAI HTTP, SSE, WebSocket and Claude Code failure examples to one serializable `ProviderError`. It does not connect to providers, run a CLI, read credentials, change the adapters or decide when to retry.

Run `cargo test --offline --locked --manifest-path experiments/provider-failures/Cargo.toml` from the repository root with cached dependencies. [Driver fixtures](tests/drivers.rs) exercise decoded responses and the current adapters' reduced diagnostics in memory. Only the ChatGPT plan error code and missing status reproduce a previously observed live limit. Timing hints and other synthetic fields exercise the parser and do not establish wire guarantees.

## Where to classify

- Call `classify_openai(status, retry_after, payload)` inside the adapter while the HTTP error body or decoded event is still available. Pass the parsed Retry-After delay in seconds. The function checks nested `error`, `response.error` and top-level error fields. A recognized code can distinguish quota exhaustion from temporary throttling even when both use 429. With only 429, return `RateLimited` without claiming to know the reset time or quota scope.
- Call `classify_claude(payload)` on a failed CLI result, an API error record or an error envelope. It does not inspect ordinary successful model replies for phrases such as “not logged in”. English string matching is a fallback for known CLI diagnostics.
- `classify_message(message)` bridges existing `Event::Failed(String)` messages and sanitized probe diagnostics. It returns a fixed label for unknown cases. The classifiers never copy arbitrary provider messages into `Other`. Its public String payload should only hold application-authored descriptions.

Treat `resets_at` as Unix seconds and `retry_after` as relative seconds. Leave missing or malformed values absent. A class describes the failure and cannot by itself prove that a request was never executed. Reconcile interrupted submissions before resending. Do not retry solely because a server returned 5xx. Keep cancellation separate from errors.

## Information lost before migration

| Adapter | Information missing after reduction |
| --- | --- |
| [OpenAI HTTP](../../machine/openai/src/lib.rs) | `error_for_status()` discards the error body and response headers before classification. A 429 display string cannot distinguish plan exhaustion from throttling. |
| [OpenAI SSE](../../machine/openai/src/lib.rs) | Terminal errors retain the event type. The nested error code and message are gone. |
| [WebSocket](../openai-websocket/src/transport.rs) | The lab used to read a separate `Segment::last_failure`. Older reduced messages such as `Responses error: error` remain unclassified. Transport interruptions can also obscure the server cause. |
| [Claude Code](../../machine/claude/src/lib.rs) | Two groups of English strings survive as authentication and usage failures. Other failed results become generic. A transcript's synthetic API-error record is excluded from model answers, leaving the pending request unresolved. |

The Machine orchestrator now consumes typed stream events directly. A provider error category alone cannot establish whether a remote action ran.
