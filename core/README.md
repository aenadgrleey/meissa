# Shared Core

Design boundary, 2026-12-22. The [event contract](../contracts/events/src/lib.rs) exists today. The journal implementation still lives in [Machine](../machine/orchestrator/src/store.rs). This directory describes the proposed extraction.

## Shared delivery, client-owned state

Machine, Remote and a custom client can consume the same event format. Each receives the events its identity, permissions and scope allow. Each stateful client chooses its projections, local state, decision rules and effects. A client can render state without scheduling any effects.

| One incoming `Message` | Local state | Possible effect |
| --- | --- | --- |
| Owner Machine | Ordered inputs for the active segment | Submit a batch when eligible |
| Phone Remote | Timeline, unread count and current selection | Show a notification if appropriate |
| Custom client | Daily message counts | None |

Each client may combine durable facts with local state such as a visible screen or an active task. Only the owner Machine executes dialog commands. A Remote can request work by appending an authorized command. Rebuilding history on any client must never submit work.

## What to extract first

Start with the local journal reader. The Machine orchestrator and experimental CLI already need the same delivery rules.

1. Subscribe before reading. Capture a high water mark and read bounded pages in local sequence order through that mark. A wake can cover many commits.
2. Give each consumer an independent position. Advance it after applying a page. A durable consumer must commit its position with the derived state it covers. An in-memory consumer can replay on restart.
3. Keep live delivery separate. A missed `AnswerDelta` cannot prevent reconstruction from a committed `Answer`. Local sequences stay on the device.

The shared API can deliver records to several consumers without removing a record when one consumer reads it. Each consumer decides which records require follow-up. Machine's pending messages, switches and cancellation IDs are specific to its [scheduling rules](../docs/dialog-scheduling.md).

Keep SQLite migrations, provider checkpoints, task ownership and dispatch in Machine for now. Its write path commits private data with events. Moving the entire store would impose those dependencies on every client. Extract the reader with tests for two independent readers, a coalesced wake, a write during paging and restart from a committed position. A future sync adapter must distinguish imported history from commands eligible for execution.

The first extraction requires no shared projection schema, client framework or runtime for user code. The choice of language bindings and sync transport remains open.
