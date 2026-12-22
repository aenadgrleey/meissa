# Scheduling dialogs from projections

The [orchestrator](../machine/orchestrator/src/orchestrator.rs) schedules work from [SQLite projections](../machine/orchestrator/src/store/projections.rs) in the Machine database. The [interactive app](../remote/README.md) owns terminal state.

**Work must remain discoverable until handled.** A notification wakes the orchestrator. The database tells it what still needs attention. A blocked queue keeps its inputs. A started request keeps its identity until its outcome is known. Closing the last UI subscription has no effect on either.

## What the orchestrator needs

One orchestrator holds the store's dispatch lock. It schedules only dialogs owned by this Machine. Live task handles and cancellation tokens belong to the process. The projection reconstructs cancellation IDs from the journal. A task owns its dialog even while opening a provider, before any start event exists.

## One scheduling loop

The [orchestrator](../machine/orchestrator/src/orchestrator.rs) receives input, reads a [scheduling snapshot](../machine/orchestrator/src/scheduling.rs), calls one pure [decision function](../machine/orchestrator/src/decide.rs) and executes its effects.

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
| `JournalChanged { last_seq }` | Local journal subscription | A page of projected dialog states and current provider pauses. The committed revision may already exceed `last_seq`. |
| `Tick(timestamp)` | Machine clock | Current time and provider deadlines in memory |

`State` is a snapshot for one pass. On a journal change it borrows pending command references for affected dialogs and combines them with task ownership, startup and provider availability. On a tick the changed dialog list is empty. Both paths supply the nearest deadline and the clock reading to `decide`.

The [executor](../machine/orchestrator/src/executor.rs) owns tasks and their cancellation tokens. Each worker writes its own result to the journal. Joining workers reports storage errors and panics to the loop. Workers share the dispatch lock so a replacement loop cannot start while a previous worker can still write.

## Reading and acknowledging work

Two positions have different lifetimes. SQLite stores the last projected journal sequence in `projection_progress`. Each write advances it in the same transaction as the events, their private data and the derived rows. Only a successful commit wakes subscribers. The orchestrator keeps its last completed scan position in memory. Dropping a wake leaves the work discoverable.

Queue membership is a separate fact. Only applying a committed outcome can consume a pending message. There is no dequeue effect. For example, suppose A was selected, B arrived during setup and the driver then recorded the start.

| Applied record | Pending messages | Unfinished selection |
| --- | --- | --- |
| `Message(A)` | A | None |
| `Message(B)` | A, B | None |
| `AnswerStarted([A])` | A, B | A |
| `Answer` for that start | B | None |

Before the start is durable the driver cannot send. After the start, a crash requires reconciliation. A failed outcome commit leaves the journal unchanged. Committing an answer moves only the selected input references out of the queue and into the active segment history. A restart sees the same selection or its committed outcome.

[`Projection::pending`](../machine/orchestrator/src/projection.rs) supplies message IDs and switch targets in journal order. `decide_dialog` selects a batch without copying text or exposing local sequence numbers.

| DialogState field | Source |
| --- | --- |
| `pending_cancels` | Ordered IDs of cancellation commands awaiting feedback. |
| `accepted_cancel` | A cancellation accepted by Machine and awaiting a terminal result. |
| `active` | A task is running or the scheduling snapshot predates its final transaction. |
| `blocked` | The projection records a failure or uncertain outcome that requires attention. |
| `unfinished` | The projection still holds an answer or summary start awaiting a result. |
| `startup` | This is the initial scan of pending work. |
| `has_answer` | The active segment has a last answer UUID. A switch clears it. |
| `provider_paused` | The segment uses a profile with a shared pause. |

The Machine reads each page and its queue references under the exclusive connection lock. It releases that lock before inspecting live tasks. The executor loads message text and completed turns for the selected segment on demand.

## How effects feed back into the loop

`decide` checks for an expired provider pause and selects actions for each changed dialog. Within a dialog, `decide_cancellation` runs before `decide_dispatch`. It preserves all requests in order, for example `[Cancel(A), Cancel(B)]`. The executor checks the live task when handling each request. The decision function selects at most one batch, switch or recovery action using the first matching rule below. Different dialogs can progress concurrently.

| Condition | Additional effects |
| --- | --- |
| A task owns the dialog, even before a start record exists | `[]` |
| An unfinished attempt exists and this is startup or the dialog is unblocked | `[Reconcile]` |
| The dialog is blocked or the queue is empty | `[]` |
| The first command is a switch and the segment has no answer | `[Switch(command_id)]` |
| The profile is missing, needs sign-in or has exhausted its allowance | `[Stop]` |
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

Reserve the dialog before starting a task. As in the [driver](../machine/orchestrator/src/driver.rs), commit the start and checkpoint together before sending. A confirmed answer consumes only the recorded selection. If A and B were selected and C arrived before `AnswerStarted([A, B])`, C remains queued. The worker records the final sequence of its result transaction under the task lock. A snapshot behind that sequence still sees the dialog as busy. The first scan that sees the result releases the task even when the queue has become empty. If the commit fails, stop dispatch and recover from durable state.

## Cancellation and completion

The projection tracks `Cancel` independently of messages and switches. Acknowledgments match the command UUID. Legacy commands with unknown timestamps have no causal feedback and are ignored during replay. An idle request gets `NoActiveGeneration` before any queued work starts. A second request against a cancelling task gets `AlreadyCancelling`.

The executor serializes cancellation and completion with one lock per task. The lock covers the journal write and the change of task state. Provider I/O runs outside it.

- If cancellation wins, the executor commits `CommandAccepted`, signals the token and remembers the command ID. The worker can finish before that acceptance reaches the projection. The pure `decide_completion` function links a confirmed `Cancelled` to the accepted command. If the provider returned an answer anyway, the worker commits the original answer, checkpoint and `CancellationNotConfirmed` feedback in one transaction.
- If completion wins, the executor rejects a late cancellation with `NoActiveGeneration` even if the projection still shows a busy dialog.

After a crash an acceptance without a terminal result gets `CancellationNotConfirmed` once. Any unfinished provider attempt still requires reconciliation.

The current command targets the live task when Machine handles it, including while a segment opens. Remote delivery is still planned. Before accepting delayed remote cancellation, define how to bind it to the intended task so it cannot stop a later generation.

## Local ticks and provider deadlines

The [Machine clock](../machine/orchestrator/src/clock.rs) emits a local tick every second. The loop polls one Tokio interval with `MissedTickBehavior::Delay`. After a slow pass it samples the current Unix time once and waits a full second before ticking again. Ticks never enter SQLite, publication or replay. They leave the journal cursor unchanged.

The projection converts the tick timestamp from milliseconds to the seconds used by provider deadlines. The loop prioritizes committed journal changes over ticks and checks deadlines on journal updates too. When a temporary throttle expires, `decide` selects `ResumeProvider`. The store checks that the deadline still matches before appending the command. A later or indefinite pause invalidates the old timer. An indefinite pause requires an explicit resume.

## SQLite storage and recovery

[`MachineStore::insert`](../machine/orchestrator/src/store.rs) passes the transaction to [EventStore](../machine/orchestrator/src/store/events.rs), then passes the returned record to [ProjectionStore](../machine/orchestrator/src/store/projections.rs). Normal writes and rebuilds use the same [dialog reducer](../machine/orchestrator/src/projection.rs). The [snapshot query](../machine/orchestrator/src/store/snapshot.rs) returns a cursor for the next page. Each scheduler owns its cursor.

- `dialog_states` stores the active segment, selected attempt, cancellation state, blocking flag and journal references. It indexes work at startup and changes after each scan.
- `pending_commands` stores ordered message and switch references. `dialog_history` groups completed inputs with their answer. A switch clears those history references. The journal retains the original content.
- `provider_pauses` keeps the strongest current pause per profile. `pause_sources` retains source references so the CLI can apply recipient checks before combining failures. A public resume clears the corresponding references.

Opening a current database reads the projection version and sequence. Missing or incompatible projections rebuild from the journal in transactions of up to 256 records. Opening an interrupted build resumes after the last committed page. Dispatch starts only after the projections catch up.

On startup the scheduler scans dialogs with outstanding work in creation order. Subsequent scans use the last update sequence and dialog ID. Each scan fixes an upper bound and reads up to 128 dialogs at a time. The ID breaks ties when a provider resume wakes several dialogs at the same revision. A write during a scan triggers another pass, even if the notification arrives before the scheduler waits.


## Auth checks

The same Machine loop checks each projected profile on ticks, journal changes and explicit requests. A profile becomes due five minutes after the last attempt or at the first reported reset after that attempt. A request in progress owns the profile until its result commits. The runtime reservation disappears on restart. The next pass catches overdue windows. A failed check records a safe category and preserves the last successful values.

The local journal stores profile facts with their own profile ID. A provider rejection updates both the dialog and the profile in one transaction. SQLite stores credential locators separately. Segment bindings capture the profile and instructions when a dialog or switch command is accepted. A reset never generates a dialog retry. If an allowance runs out during an answer, the selected batch can finish and unsent input stays stopped until an explicit retry.
