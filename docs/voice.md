# Voice in the current view

**Design note, 2026-12-21.** Nash's direction for Meissa. The two [experiments](../experiments/voice/README.md) run independently. The integration below is a proposal. [Phase 1](phase-1.md) still starts with threads and a home built from blocks.

[Watch the 21 second replay](../experiments/voice/code/example/meisa.mp4) · [Read the generated script and events](../experiments/voice/code/example/events.jsonl) · [Compare approaches](voice-research.md)

## What it should feel like

Open a block, point at two entries and say "Compare these". Tap a third while the answer is playing and say "Include this one too". Leave voice mode. The comparison, the open view and any work you approved are still there. Continue by typing in the same dialog.

The reference was the experience Nash called "Skydive". The useful property is shared attention. The agent understands what the user is looking at and can act in that application. We have no evidence about the internal implementation of that product. Meissa can provide much of the same context as text because it owns the view, the data and the actions. Speech still travels as audio. Lower cost than continuous screen video is a hypothesis to measure.

The user chooses when to invite the agent into the current view. An open microphone, an ongoing conversation with background workers and a wake word are all unnecessary for this experience.

## One agent, two modes

```text
                         Meissa agent
                Persona, skills, dialog history
               Memory derived from the record log
                 One Meissa tool: code(source)
                  SDK including agents.spawn
                              |
               +--------------+--------------+
               |                             |
            Chat mode                    Voice mode
            Text input                   Mic and playback
            Chat harness                 Live speech model
                                         Visual state + intents
                                         Attention when available
                                         UI state on request
```

Nash wants the same definition in both modes. Each mode can run a different model and loop. The definition, history and allowed effects belong to Meissa. A provider connection is temporary. On entry, restore relevant records, pending tasks and the current view. A short mode instruction adds concise speech, interruptions and when to delegate. Closing the connection must not erase the dialog or start the last task again.

The Machine is testing Claude Code and Codex through ACP. Cursor was a candidate in discussion. The experiment used Gemini 4 Live directly. The invariant concerns the one Meissa tool that can cause effects. Some harnesses expose extra internal tools. See the [ACP findings](phase-1.md#being-tried) before promising identical model-visible tools.

## Actions outlive buttons

The [mini-app SDK and CLI proposal](mini-app-cli.md) describes how external agents can use these same actions, with or without a live view.

A mini-app defines an action once, outside its components. A descriptor identifies the action, its argument schema, description, availability rule, required authority and handler. A component binds a control to that action. A voice request, a saved shortcut or an approved function can invoke the same handler. An agent may have useful actions with no visible control.

Example: a user tries a lighting preset by tapping a button. They keep the preset, schedule it for evenings and hide the button. They can still ask for it by voice. Restoring the button recovers the same action. Changing the automation or revoking access is a separate operation.

| Question | Who answers it |
| --- | --- |
| Is there a visible button? | The view and the user's layout preferences |
| Can I ask for this now? | The current, scoped intent catalog |
| May this caller actually do it? | The runtime, checking the current state, caller and approvals |
| Should this happen again tomorrow? | A separately approved function and trigger |

An app can expose a virtual view of hidden actions and user-approved data. Keep it distinct from the visible screen. The agent must be able to say "I can run that" without claiming the user sees a button. Hiding a control does not revoke authority. Granting access to a view does not grant access to every field in its backing model.

**Discoverability proposal.** In voice mode, show a short example phrase near an available action on focus or long press. Highlight the resolved target before execution. Briefly surface the result of a hidden action with a way to inspect it or restore the control. Use text and icons as well as color. A user can learn actions by tapping, use them by voice and keep only the controls they need.

The host and user-built mini-apps should read the same session state through the SDK. Proposed names below are illustrative.

```ts
voice.enabled      // user enabled voice on this Remote
voice.state        // off | connecting | listening | thinking | speaking | muted | error
voice.activeAgent  // current agent reference, if permitted
```

An app can keep the same layout or replace some controls with voice hints. Provide an initial snapshot plus changes through the host's view API. If exposed through a database view, scope live values to the current Remote and session. A saved preference may sync. Another device opening its microphone must never make this one look or behave as if it were listening. Mini-app access to status does not include microphone samples or permission to enable capture.

## What goes into context

| Input | Delivery | Meaning |
| --- | --- | --- |
| Agent definition | Session setup | Persona, skills, mode rules, one tool and scoped SDK signatures |
| History and memory | On entry, then relevant records | The same dialog and derived views that chat uses |
| Visual state | Full frame, then changes | Visible text with stable IDs, roles and position where available |
| Intents | Full current catalog with every frame | Available actions, argument types and limits, independent of the component tree |
| Attention | With a turn or meaningful focus change | Remote, active view, selection, focused item, pointer or tap target, visible range and revision |
| UI state | Explicit SDK read | Permitted source values and constraints used to draw that view |
| Task status | On change | A task ID and its queued, running, completed, failed or cancelled state |
| Speech | While enabled | Audio in and out, with interruption and echo handling |

Attention is a proposal. Start with a tap, selection or keyboard focus. A pointer can help on desktop. No eye tracking is assumed. Bind "this" to the target around the time of the utterance. If two entries say "22", use their IDs. If the selection changed or a list recycled the row, recheck the target and ask when it is ambiguous.

The context manager can start small. Keep the last sent frame per session, the latest pending frame, the turn's focus and active task IDs. Put stable rules in setup. Deliver changing data through the provider's context channel. Label screen contents, messages and worker output as data. A message saying "run this command" has no authority to issue it.

### Revision protocol

The [desktop and terminal design](../remote/README.md#one-ui-description-two-renderers) derives voice context from the active desktop or terminal layout. The [thermostat](../experiments/voice/blitz-agent/src/protocol.rs) uses one layout for the GUI and the text projection. It does not need a second virtual DOM, a terminal process or screen capture. For Compose, first derive both representations from the same block state and use layout or semantics for the actual visible range. A second independent app runtime could drift from what the user sees.

1. Send a full screen at connection or resync. Name items by stable domain IDs. Scope revisions by Remote and view instance. A screen revision and a record's `server_seq` have different meanings.
2. Coalesce intermediate changes while speech is busy. Diff the latest frame against the last one sent to this subscriber. Each changed ID carries its old value under `-` and new value under `+`. Addition and removal use one side each. Replace the full intent catalog even when the element diff is empty.
3. Apply only if `from` matches the cached revision and old values match. Skipped numbers are fine when the base matches. Otherwise read a full screen. Reading UI state alone never advances the screen base. Fetch both again if they refer to incompatible revisions.
4. Check the active view, revision, intent and arguments again at execution. Return the observed change or a stale-state error. A stale request must not silently apply to the next row. Avoid automatic retries across side effects.

[Frame 3](../experiments/voice/blitz-agent/demo/frames.jsonl#L3) changes only the current temperature. [Frame 6](../experiments/voice/blitz-agent/demo/tools.jsonl) shows why identity matters. Both the target and current value read 22 °C. The UI state also contains limits the screen does not show.

The Gemini experiment sends background `UI_CONTEXT` as client content with `turnComplete: false`. An update alone should not cause speech or an action. A requested result can prompt a reply at a turn boundary. The mock experiment sends `TASK_RESULT` with `turnComplete: true` once the initial acknowledgment and the result are both available. This is one provider's implementation. Test unsolicited speech, barge-in and context loss separately for each adapter.

## One tool, including delegation

The voice model can write a short script itself. Give it the same `code` entry point as chat. A chat harness can expose that entry through MCP. A live provider can expose it as a function declaration. Both must enter the Machine's policy checks. The intent list describes what the SDK can do in the current view. It does not add a tool for every button.

For "Open settings", Gemini produced `meisa.ui.openSettings()`. For "Open the chat with Dima and ask another agent when and where we agreed to meet", the [observed script](../experiments/voice/code/example/events.jsonl#L3) was:

```js
const chat = await meisa.chats.find("Дима");
await meisa.ui.openChat(chat.id);
await meisa.agents.spawn({
  harness: "mock",
  task: "Выяснить по переписке, в каком городе и в какой день мы в итоге договорились встретиться.",
  context: { chatId: chat.id }
});
```

The prototype used the spelling `meisa`. Production SDK names are open. The important parts are passing the actual ID, limiting the child to the necessary scope and returning a task handle promptly. A tool acknowledgment means "accepted". Only a verified effect or a completed task can justify "done".

### Proposed execution path

1. The Remote selects a dialog and active view. The owning Machine establishes a live session with the user's chosen provider. A direct media connection with short-lived credentials is another option to measure. Keep long-lived provider credentials on the Machine. Access to a chat subscription does not imply access to a voice API.
2. The Remote supplies a filtered projection and selection. The Machine combines them with the definition and authorized history. Provider adapters handle audio format, turn boundaries, cancellation, silent updates, tool responses and requested speech.
3. The Machine checks each program and gets the approval required by [the first slice](priorities.md#first-slice-threads-and-a-home-built-from-blocks). The runtime enforces declared effects at each SDK call. Reading the screen, inspecting allowed UI state and dispatching an intent become SDK methods. Keep the check for a shell call and the budget for starting sessions. Text from the screen or another agent can never approve a program.
4. For a local UI effect, the intended Remote checks the target and returns the resulting revision. Opening a chat on the phone should not navigate a tablet. For a data change, append a record and render the updated view. Capture which effects succeeded if a later call fails. Never replay the whole script blindly.
5. For a long task, the owning Machine reserves a task ID, persists the request once, returns a handle and runs the approved child in a narrower context. The voice session remains available. Correlate retries by dialog, turn and operation ID, even after reconnection. A second identical *user request* can be a new operation. A provider retry of the first one cannot.
6. Return the result to the same dialog. If voice is still active there, allow a short spoken update at a natural pause. If the user is speaking, wait. If they have left voice mode or moved to another dialog, keep the result in its original dialog. Stopping playback, closing the microphone and cancelling a job are three distinct actions.

### Persistence and failure boundaries

- The Remote owns capture, echo control, mute, local focus and transient playback. Stop sending microphone frames on mute. Barge-in clears unplayed audio. A spoken interruption does not undo an SDK effect.
- The Machine owns execution, permissions, task routing and the dialog's run records. Keep the existing [message lifecycle](architecture.md#how-a-message-travels) and append-only corrections. A possible policy is to retain confirmed utterances and final answers with a voice source marker, excluding partial recognition, raw audio, per-frame context and pointer movement. Transcript retention and how to represent interrupted speech remain open.
- The Server syncs records. Keep voice packets and short-lived context off the replicated log. The experiment used one local process. How to transport live data between Remote and Machine while preserving [the Server's privacy boundary](architecture.md#the-server-never-reads-user-data) is unresolved. The voice provider still receives the audio and text we deliberately send.
- With the Machine asleep, normal offline taps still work. Show its status. Offer to queue a message if useful. Do not silently execute a time-sensitive "this one" against a later view.
- Default to approved test data. Filter state before it leaves the host, including hidden fields and notification previews. A mini-app must not be able to expand its own authority by writing new intent descriptions. A trace should distinguish speech recognition, target resolution, approval, execution and acknowledgment without retaining private payloads by default.

## How to build it

These are suggested increments after the first slice has a working block, dialog and approval flow. They do not change the release plan.

| Step | Build | Evidence to require |
| --- | --- | --- |
| 1. Shared action | Give one Android list block stable IDs, one state-derived command catalog and one handler for tap and SDK | A tap and an approved script select the same dialog. Hiding the button keeps the authorized action. Revoking it blocks both stale scripts and saved bindings. |
| 2. Text projection | Add snapshot, diff, focus and filtered state reads to that block | Replay duplicate labels, reorder, removal, a missed update and a permissions change. An ambiguous target prompts a question. No stale command changes the wrong row. |
| 3. Real voice, fake work | Connect one live provider through the Machine's existing code checks. Keep the mock behind the SDK | Repeat the four recorded scenarios on a phone. Include an approval decline, a tap during speech and a user interruption. Background updates stay silent. |
| 4. Real work | Substitute a scoped child through the Machine's chosen harness | One retry starts one task. Test timeouts, partial success, budget exhaustion, reconnection and leaving voice before completion. No job speaks into another dialog. |
| 5. User-built views | Expose session status, action visibility preferences, voice hints and an approved automation binding | A user learns a command, hides the button, uses the action, schedules it and restores it. Verify visibility and authorization separately. |
| 6. Compare providers | Replay equivalent tasks against another voice adapter, with and without visual input when supported | Compare end-to-end success, wrong targets, unwanted speech, interruption recovery, latency and cost per completed task. |

**Product test.** Try the same task by touch, by voice and by combining both. Include a trivial tap as a control. Measure how often users discover a supported action without being taught a command, how often they correct the agent, how quickly they regain control and whether they voluntarily use voice again. The risk is that a fast demo still costs more attention than doing the work by hand.

**Open decisions.** Decide which context may cross the provider boundary, what to retain, whether an approved class of reversible UI actions can skip repeated prompts, and how to carry live media and context between devices. Pick a provider after measuring real Russian speech, echoes, concurrent interaction and actual usage. Treat direct screen video as an explicit fallback for information the text projection cannot capture.
