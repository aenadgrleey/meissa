# Scheduling dialogs from projections

Design decision, 2026-12-22. The [current orchestrator](../machine/orchestrator/src/orchestrator.rs) still replays the journal and holds every dialog in memory. The first step is implemented in memory. SQLite projections are planned. The [interactive app](../remote/README.md) now owns terminal state.

**Work must remain discoverable until handled.** A notification wakes the orchestrator. The database tells it what still needs attention. A blocked queue keeps its inputs. A started request keeps its identity until its outcome is known. Closing the last UI subscription has no effect on either.

## What the orchestrator needs

One orchestrator holds the store's dispatch lock. It schedules only dialogs owned by this Machine. Live task handles and cancellation tokens belong to the process. The projection reconstructs cancellation IDs from the journal. A task owns its dialog even while opening a provider, before any start event exists.

## One scheduling loop

The [orchestrator](../machine/orchestrator/src/orchestrator.rs) receives input, updates the [Machine projections](../machine/orchestrator/src/projections.rs), calls one pure [decision function](../machine/orchestrator/src/decide.rs) and executes its effects.

```rust
let mut ticks = clock::ticks();
while let Some(input) = self.next_input(&shutdown, &mut ticks).await? {
    let state = self.update(input)?;
    for effect in decide(state) {
        self.execute(effect)?;
    }
}
```

`next_input` has two inputs. Startup produces a journal boundary even for an empty database. Shutdown ends the loop once the executor is idle and the projection has caught up.

| Input | Source | What the projection reads |
| --- | --- | --- |
| `JournalChanged { last_seq }` | Local journal subscription | Committed records after the applied sequence through `last_seq`, including worker results |
| `Tick(timestamp)` | Machine clock | Current time and provider deadlines in memory |

`State` is a snapshot for one pass. On a journal change it borrows the pending envelopes of affected dialogs and combines them with task ownership, startup and provider availability. On a tick the changed dialog list is empty. Both paths supply the nearest deadline and the clock reading to `decide`.

The [executor](../machine/orchestrator/src/executor.rs) owns tasks and their cancellation tokens. Each worker writes its own result to the journal. Joining workers reports storage errors and panics to the loop. Workers share the dispatch lock so a replacement loop cannot start while a previous worker can still write.

## Reading and acknowledging work

`Projections` keeps its journal subscription and applied sequence together. Dropping a notification leaves the same records available. The replay position advances only after applying the observed prefix. It is currently in memory and resets on restart.

Queue membership is a separate fact. Only applying a committed outcome can consume a pending message. There is no dequeue effect. For example, suppose A was selected, B arrived during setup and the driver then recorded the start.

| Applied record | Pending messages | Unfinished selection |
| --- | --- | --- |
| `Message(A)` | A | None |
| `Message(B)` | A, B | None |
| `AnswerStarted([A])` | A, B | A |
| `Answer` for that start | B | None |

Before the start is durable the driver cannot send. After the start, a crash requires reconciliation. A failed outcome commit leaves the journal unchanged. If the commit succeeds but the process exits before projection, replay applies that outcome on restart. The planned SQLite queue will remove the same selected references in the transaction that advances the projection cursor.

[`Projection::pending`](../machine/orchestrator/src/projection.rs) supplies `Message` and `Switch` envelopes in journal order. `decide_dialog` selects a batch without copying text or exposing local sequence numbers.

| DialogState field | Source |
| --- | --- |
| `pending_cancels` | Ordered IDs of cancellation commands awaiting feedback. |
| `accepted_cancel` | A cancellation accepted by Machine and awaiting a terminal result. |
| `active` | A task is running or its final transaction has yet to reach the projection. |
| `blocked` | The projection records a failure or uncertain outcome that requires attention. |
| `unfinished` | The projection still holds an answer or summary start awaiting a result. |
| `startup` | This is the first scheduling pass after journal replay. |
| `has_answer` | The active segment has a last answer UUID. A switch clears it. |
| `provider_paused` | The active agent uses a provider instance with a shared pause. |

The future SQLite implementation should read all durable facts in one snapshot. Task ownership and startup belong to the running process. The current projection keeps the attempt, answer UUID and message texts in memory. The executor can fetch these on demand after the SQLite migration.

## How effects feed back into the loop

`decide` checks for an expired provider pause and selects actions for each changed dialog. Within a dialog, `decide_cancellation` runs before `decide_dispatch`. It preserves all requests in order, for example `[Cancel(A), Cancel(B)]`. The executor checks the live task when handling each request. The decision function selects at most one batch, switch or recovery action using the first matching rule below. Different dialogs can progress concurrently.

| Condition | Additional effects |
| --- | --- |
| A task owns the dialog, even before a start record exists | `[]` |
| An unfinished attempt exists and this is startup or the dialog is unblocked | `[Reconcile]` |
| The dialog is blocked or the queue is empty | `[]` |
| The first command is a switch and the segment has no answer | `[Switch(command_id)]` |
| The provider is paused | `[]` |
| The first command is a switch | `[Summarize(command_id)]` |
| The first command is a message | `[Send(message_ids)]` |

For a queue containing A, B, C, a switch and D, the first result is `[Send([A, B, C])]`. While the task owns the dialog, the result is `[]`. A confirmed answer consumes A, B and C. The next pass returns `[Summarize(switch_id)]`. Once `SummaryFinished` activates the new segment, the result is `[Send([D])]`. A failure or cancellation changes the next snapshot, so the scheduler always computes the next effects afresh.

Startup permits one reconciliation of a previously blocked attempt without clearing its block. An inconclusive check leaves it blocked. An explicit `Retry` allows another check. Reconciliation never authorizes resubmission.

## Executing dialog effects

- **Send.** `decide_dispatch` selects every message UUID before the first switch. The executor verifies that exact prefix against the same queue snapshot and uses the first envelope UUID as the cause. Load text, instructions, private summary and segment history for the selected work on demand. Release the read transaction before provider I/O.
- **Switch.** Commit `Switched` against the switch command. Activate its reserved fresh segment and recheck the queue, even when the next command is another switch.
- **Summarize.** The current agent summarizes through the last answer UUID. `SummaryFinished` consumes the switch and activates the reserved segment. Only the summary passes to the next agent.
- **Reconcile.** Load the original start and private checkpoint. Check provider history for that attempt. Never call `send` on this path.

Reserve the dialog before starting a task. As in the [driver](../machine/orchestrator/src/driver.rs), commit the start and checkpoint together before sending. A confirmed answer consumes only the recorded selection. If A and B were selected and C arrived before `AnswerStarted([A, B])`, C remains queued. The worker records the final sequence of its result transaction under the task lock. A projection behind that sequence still sees the dialog as busy. Applying the whole transaction releases the dialog and checks its queue again on the same pass. If the commit fails, stop dispatch and recover from durable state.

## Cancellation and completion

The projection tracks `Cancel` independently of messages and switches. Acknowledgments match the command UUID. Legacy commands with unknown timestamps have no causal feedback and are ignored during replay. An idle request gets `NoActiveGeneration` before any queued work starts. A second request against a cancelling task gets `AlreadyCancelling`.

The executor serializes cancellation and completion with one lock per task. The lock covers the journal write and the change of task state. Provider I/O runs outside it.

- If cancellation wins, the executor commits `CommandAccepted`, signals the token and remembers the command ID. The worker can finish before that acceptance reaches the projection. The pure `decide_completion` function links a confirmed `Cancelled` to the accepted command. If the provider returned an answer anyway, the worker commits the original answer, checkpoint and `CancellationNotConfirmed` feedback in one transaction.
- If completion wins, the executor rejects a late cancellation with `NoActiveGeneration` even if the projection still shows a busy dialog.

After a crash an acceptance without a terminal result gets `CancellationNotConfirmed` once. Any unfinished provider attempt still requires reconciliation.

The current command targets the live task when Machine handles it, including while a segment opens. Remote delivery is still planned. Before accepting delayed remote cancellation, define how to bind it to the intended task so it cannot stop a later generation.

## Local ticks and provider deadlines

The [Machine clock](../machine/orchestrator/src/clock.rs) emits a local tick every second. The loop polls one Tokio interval with `MissedTickBehavior::Delay`. After a slow pass it samples the current Unix time once and waits a full second before ticking again. Ticks never enter SQLite, publication or replay. They leave the journal cursor unchanged.

The projection converts the tick timestamp from milliseconds to the seconds used by provider deadlines. The loop prioritizes committed journal changes over ticks and checks deadlines on journal updates too. When a pause expires, `decide` selects `ResumeProvider`. The orchestrator appends this command and the next journal update makes the provider available again. An indefinite pause requires an explicit resume.

## Planned SQLite migration

1. In `DialogStore::insert`, update compact dialog state, active segment, queue references and projection progress in the journal transaction. Publish the new sequence after commit. Keep message bodies in the journal. On upgrade, rebuild missing or incompatible projections in sequence order. Resume interrupted builds at the last committed position. Finish catching up before scheduling.
2. Subscribe before the initial read. Use an internal indexed query for bounded pages of candidates, including recoverable attempts. Skip busy and ineligible rows before limiting the result or continue paging past them. Recheck each candidate against current state. Drain eligible work without waiting for another write. Check the watched revision again before sleeping.
3. Keep the journal and local tick inputs. Combine concurrent pauses using the [existing rules](../machine/orchestrator/src/policy.rs). An indefinite pause wins, otherwise use the latest deadline per provider. Recheck a due pause before recording `ResumeProvider`. Expiry must work even when the journal is quiet.

## Implementation order and checks

1. Implemented in memory. Tests cover task ownership, startup, retry and the effect of provider pauses on each action.
2. Build the SQLite projections alongside it. Compare effects and selected IDs after each event and after a rebuild. Test rollback with no notification, restart midway through a rebuild and an up-to-date restart with no history scan.
3. Switch scheduling to the indexed query. Test coalesced wakes, an unobserved dialog behind a page of busy dialogs, a late arrival during dispatch, completion racing a wake, an expired pause and cancellation across restart. Assert one send per selected batch and zero sends during recovery.
4. The CLI uses the dialog index for existence checks and paged history reads. Bound the history shown by the view and replace the remaining journal scan for the dialog list and provider pauses. Keep live text separate. The planned [terminal node](cli.md#local-startup) connects to Shared Core through a socket.
