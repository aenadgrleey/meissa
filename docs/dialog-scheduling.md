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
| `JournalChanged` | Local journal subscription | Every dialog with open work and the current provider pauses. |
| `Tick(timestamp)` | Machine clock | Current time and provider deadlines in memory |

`State` describes one pass. On a journal change it lists every dialog with a waiting message, an unfinished request or an open cancellation, combined with task ownership and startup. On a tick the list is empty. Both paths supply the nearest deadline and the clock reading to `decide`.

The [executor](../machine/orchestrator/src/executor.rs) owns tasks and their cancellation tokens. Each worker writes its own result to the journal. Joining workers reports storage errors and panics to the loop. Workers share the dispatch lock so a replacement loop cannot start while a previous worker can still write.

## Reading and acknowledging work

Each write changes the journal, its private data and the derived tables in one transaction. Only a successful commit wakes subscribers. The orchestrator keeps the last journal position it has read in memory. Every pass reads all open work again, so a dropped wake loses nothing.

Queue membership is a separate fact. Only applying a committed outcome can consume a pending message. There is no dequeue effect. For example, suppose A was selected, B arrived during setup and the driver then recorded the start.

| Applied record | Pending messages | Unfinished selection |
| --- | --- | --- |
| `Message(A)` | A | None |
| `Message(B)` | A, B | None |
| `AnswerStarted([A])` | A, B | A |
| `Answer` for that start | B | None |

Before the start is durable the driver cannot send. After the start, a crash requires reconciliation. A failed outcome commit leaves the journal unchanged. Committing an answer marks only the selected messages as done and links them to that answer. A restart sees the same selection or its committed outcome.

[`Dialog`](../machine/orchestrator/src/dialog.rs) holds what `decide_dialog` needs for one dialog. It has message IDs in journal order but no text.

| Input | Source |
| --- | --- |
| `cancels` | Cancellation commands awaiting feedback, in order. |
| `accepted_cancel` | A cancellation accepted by Machine and awaiting a terminal result. |
| `blocked` | A failure or uncertain outcome requires attention. |
| `attempt` | An answer or summary start awaiting a result. |
| `answer` | The last answer in the active segment. A switch clears it. |
| `queue` | Waiting commands and those taken by the attempt. |
| `profile_paused` | The segment uses a profile with a shared pause. |
| `stop_pending`, `profile_stopped` | The profile closed while something was unsent, or is closed now. |
| `active` | A task is running, or the tables were read before its final transaction. |
| `startup` | This is the first pass after Machine opens. |

Machine reads open work under the exclusive connection lock and releases it before inspecting live tasks. The executor loads message text and completed turns for the selected segment on demand.

## How effects feed back into the loop

`decide` checks for an expired provider pause and selects actions for each dialog with open work. Within a dialog, cancellations come before `decide_dispatch` and keep their order, for example `[Cancel(A), Cancel(B)]`. The executor checks the live task when handling each request. The decision function selects at most one batch, switch or recovery action using the first matching rule below. Different dialogs can progress concurrently.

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

Reserve the dialog before starting a task. As in the [driver](../machine/orchestrator/src/driver.rs), commit the start and checkpoint together before sending. A confirmed answer consumes only the recorded selection. If A and B were selected and C arrived before `AnswerStarted([A, B])`, C remains queued. The worker records the final sequence of its result transaction under the task lock. A snapshot behind that sequence still sees the dialog as busy. The first pass that sees the result releases the task, even when the dialog has no more open work. If the commit fails, stop dispatch and recover from durable state.

## Cancellation and completion

The projection tracks `Cancel` independently of messages and switches. Acknowledgments match the command UUID. An idle request gets `NoActiveGeneration` before any queued work starts. A second request against a cancelling task gets `AlreadyCancelling`.

The executor serializes cancellation and completion with one lock per task. The lock covers the journal write and the change of task state. Provider I/O runs outside it.

- If cancellation wins, the executor commits `CommandAccepted`, signals the token and remembers the command ID. The worker can finish before that acceptance reaches the projection. The pure `decide_completion` function links a confirmed `Cancelled` to the accepted command. If the provider returned an answer anyway, the worker commits the original answer, checkpoint and `CancellationNotConfirmed` feedback in one transaction.
- If completion wins, the executor rejects a late cancellation with `NoActiveGeneration` even if the projection still shows a busy dialog.

After a crash an acceptance without a terminal result gets `CancellationNotConfirmed` once. Any unfinished provider attempt still requires reconciliation.

The current command targets the live task when Machine handles it, including while a segment opens. Remote delivery is still planned. Before accepting delayed remote cancellation, define how to bind it to the intended task so it cannot stop a later generation.

## Local ticks and provider deadlines

The [Machine clock](../machine/orchestrator/src/clock.rs) emits a local tick every second. The loop polls one Tokio interval with `MissedTickBehavior::Delay`. After a slow pass it samples the current Unix time once and waits a full second before ticking again. Ticks never enter SQLite, publication or replay. They leave the journal cursor unchanged.

The projection converts the tick timestamp from milliseconds to the seconds used by provider deadlines. The loop prioritizes committed journal changes over ticks and checks deadlines on journal updates too. When a temporary throttle expires, `decide` selects `ResumeProvider`. The store checks that the deadline still matches before appending the command. A later or indefinite pause invalidates the old timer. An indefinite pause requires an explicit resume.

## SQLite storage and recovery

[`MachineStore::insert`](../machine/orchestrator/src/store.rs) passes the transaction to [EventStore](../machine/orchestrator/src/store/events.rs), then passes the returned record to the [reducer](../machine/orchestrator/src/store/reducer.rs). The reducer turns each event into one or two queries. An event that does not match the tables fails there, and the whole transaction rolls back. [ProjectionStore](../machine/orchestrator/src/store/projections.rs) defines the tables and reads them.

- `dialogs` has a row per dialog with its active segment, current attempt, last answer and blocking flags.
- `messages` has a row per message, answer, agent switch and notice with its text and status. The status is `waiting`, `working`, `done` or `cancelled`. A closed message points to its answer. The queue and the segment history are queries over this table.
- Both tables keep the `version` of each row, the journal sequence of the event that last changed it. The [row reader](../machine/orchestrator/src/store/rows.rs) uses it to send a Remote only what is new. `place` orders a dialog as a conversation. A message takes its place when an agent starts on it, and waiting commands stay at the end.
- `cancels` holds cancellation requests without a result.
- `provider_pauses` keeps the strongest current pause per profile. `pause_sources` retains source references so the CLI can apply recipient checks before combining failures. A public resume clears the corresponding references.

The derived tables have a version. When it changes, Machine rebuilds them from the journal in one transaction before dispatch starts. A failed rebuild leaves the old tables in place. A database from before this layout is refused and left unchanged.

Each pass lists dialogs with open work in creation order through an index that skips closed messages. A write during a pass triggers another one, even if the notification arrives before the scheduler waits.

## Auth checks

The same Machine loop checks each projected profile on ticks, journal changes and explicit requests. A profile becomes due five minutes after the last attempt or at the first reported reset after that attempt. A request in progress owns the profile until its result commits. The runtime reservation disappears on restart. The next pass catches overdue windows. A failed check records a safe category and preserves the last successful values.

The local journal stores profile facts with their own profile ID. A provider rejection updates both the dialog and the profile in one transaction. SQLite stores credential locators separately. Segment bindings capture the profile and instructions when a dialog or switch command is accepted. A reset never generates a dialog retry. If an allowance runs out during an answer, the selected batch can finish and unsent input stays stopped until an explicit retry.
