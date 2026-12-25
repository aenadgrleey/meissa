# Remote event contract

This contract describes the events that clients receive today over the local socket. A phone will subscribe to queries and receive rows, see [the planned protocol](../../docs/architecture.md#rows-down-commands-up). That protocol has no contract here yet.

A Remote reads authorized events and may submit commands. It chooses which projections to build, how to store them and whether to render a UI. The [interactive app](../../remote/README.md#interactive-app) is one possible implementation. Its intents, effects, view and state are local to that app.

## Delivery

The [SDK session](../../machine/sdk/src/session.rs) filters journal and live events before delivery to each client.

- Send only authorized events. A narrower recipient list still applies. Use trusted routing data and the [publication rules](../README.md#routing).
- Deduplicate by event UUID. The local journal sequence and other recipients stay private.
- Rebuilding a projection must never submit commands. Opening old pages is safe. Referenced events can arrive later or be outside the recipient's scope. Keep unresolved references by UUID.

## Durable events

Commands describe requests. Seeing a command in history does not prove that Machine accepted or completed it. Submission requires separate authorization. Only the owner Machine executes commands and reports outcomes.

| Command | Payload and meaning |
| --- | --- |
| `Created` | Initial segment UUID and agent name. |
| `Switch` | Fresh segment UUID and agent name. Wait for activation before changing the active agent. |
| `Message` | Message UUID and text. The message UUID differs from the event UUID. |
| `Cancel` | Request cancellation. Binding delayed requests to the right attempt is [still open](../../docs/dialog-scheduling.md). |
| `Retry` | Request another attempt. An unknown delivery outcome requires reconciliation. |
| `ResumeProvider` | Provider name. The current journal uses the nil dialog UUID for this global command. |

| Fact | Payload and meaning |
| --- | --- |
| `AnswerStarted` | Segment UUID and ordered message UUIDs selected for this answer. Later messages can already be in the journal. |
| `Answer` | Full answer text. Replace the draft for the referenced start event. |
| `SummaryStarted` | Segment UUID and `covers_up_to`, the last covered answer event UUID. |
| `SummaryFinished` | Same coverage reference. The new segment becomes active. Summary text stays private. |
| `Switched` | The new segment became active without a summary. |
| `Cancelled` | Execution stopped. Keep the dialog and its history. |
| `DeliveryUncertain` | Segment UUID. Do not assume failure or resend automatically. |
| `ProviderFailed` | Provider name, error category and optional `retry_at` in Unix seconds. |

Provider categories are `AuthenticationRequired`, `UsageLimitReached` with optional `resets_at` in Unix seconds, `RateLimited` with optional `retry_after` in seconds, `Unavailable`, `ContextOverflow`, `DeliveryUnknown` and `Other`. Raw provider diagnostics and checkpoints stay private.

Feedback always identifies its command through `caused_by` in the same dialog.

| Feedback | Meaning |
| --- | --- |
| `CommandAccepted` | Machine accepted the command. Execution may still be in progress. |
| `CommandRejected` | Reason is `NoActiveGeneration` or `AlreadyCancelling`. |
| `CommandFailed` | Reason is `CancellationNotConfirmed`. |

## Live events

A live channel may deliver `AnswerDelta` with text for an answer start, `ToolCallStarted` with a call UUID, name and description, and `ToolCallFinished` with the call UUID. These updates can be missed. Discard late fragments. Durable history must work without them. How a growing answer reaches a phone is undecided.

## Compatibility proposal

Version each payload independently, starting at 1. App releases and local projection revisions have separate lifetimes.

1. Add an optional field only when ignoring it preserves meaning. For example, an older reader can still render an `Answer` with its original `text` and an optional language hint.
2. A change that removes `text` in favor of content blocks needs `Answer` version 2. Ship readers first. Keep writing version 1 while older readers must fully understand new answers. Never publish two answers for one outcome. Keep a version 1 reader for saved history.
3. Deliver authorized events regardless of payload version. If a reader encounters an unknown type or version, keep the opaque event. Mark affected projections incomplete and suppress dependent actions. Other dialogs remain usable. After upgrade, rebuild from the retained events without replaying commands.
4. Never execute an unsupported command or silently reinterpret its payload. Only submit new commands to a Machine known to support them. Capability discovery is open.

The current Rust journal decodes known variants directly. A client that stores events must retain unknown ones before typed decoding.
