# Meissa Remotes

A Remote is a [node](../docs/glossary.md#parts-of-the-system) that reads authorized events and may submit commands. The [Remote contract](../contracts/remote/README.md) defines which events can arrive and what they mean. Each client chooses its projections, UI and local behavior. A headless client can stream a single answer without maintaining a screen. [Android](android/) can build its own timeline.

## Interactive app

[meissa-interactive](interactive/src/lib.rs) is an optional Rust implementation of the interaction logic for desktop and terminal. Its MVI loop, intents, effects and view interface are private to those applications. Each window has its own selection, subscriptions and drafts, even when two windows share a dialog.

The [lab host](../experiments/machine/src/main.rs) gives each `InteractiveApp` a trusted [in-process client](../experiments/machine/src/client.rs) and a temporary [PlainTerminal](../experiments/machine/src/terminal.rs). The terminal owns slash commands and formatting. The app owns [selection, answer drafts and history projection](interactive/src/state.rs). Machine owns execution.

```mermaid
flowchart LR
    view["PlainTerminal"] -->|Intent| decide["State.decide"]
    decide -->|Effect| client["LocalClient"]
    client <-->|Read and append| store[("DialogStore")]
    client -->|Results and observed events| reduce["State.reduce"]
    reduce -->|State and change| view
```

For example, typing `/switch reviewer` produces `Intent::SwitchAgent`. The app resolves the selected dialog before issuing an effect. The client appends a switch command. History shows the new agent when `Switched` or `SummaryFinished` arrives. A future button can emit the same intent.

A view returns intents and renders accepted changes. The change argument lets a line-oriented terminal print just the new output. The app tracks the answer start UUID and discards late deltas. A committed answer supplies the full text even when the display missed a fragment.

Closing a view ends that app's input loop. The lab binary still chooses to drain its embedded Machine on exit. The [two-client test](../experiments/machine/src/terminal.rs) keeps the host alive when one view disconnects. The [separate-process launch modes](../docs/cli.md) and the shared socket client are planned.

## One UI description, two renderers

The next UI experiment will describe a dialog once with Dioxus components. Each app instance builds its own component tree from its own state. Desktop and terminal renderers can choose different layout, focus navigation and input handling. Both send the same typed intents to the same Rust logic. A terminal with 80 columns can collapse a sidebar while a desktop window keeps it visible.

```mermaid
flowchart TD
    state["InteractiveApp state"] --> ui["Shared Dioxus components"]
    ui --> desktop["Desktop layout and renderer"]
    ui --> tui["Terminal layout and renderer"]
    desktop -->|Visible elements and focus| voice["Voice projection of the active view"]
    tui -->|Visible elements and focus| voice
```

Only the active view supplies a [voice snapshot and diffs](../docs/voice.md). Use its actual visible range, stable element IDs, focus and revision. The [Blitz experiment](../experiments/voice/blitz-agent/README.md) already projects one rendered layout into text. It does not establish that every desktop widget will work in a terminal.

Test one dialog with text entry, scrolling, streamed answers and cancellation in both renderers. Verify that keyboard and pointer actions generate the same intents, resizing preserves the draft, and the voice snapshot matches the visible controls. Dioxus, the two renderers and voice integration are future work. Headless clients need no UI tree.
