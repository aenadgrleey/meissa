# Meissa Remotes

A Remote is a [node](../docs/glossary.md#parts-of-the-system) that reads [rows](../contracts/events/src/rows.rs) or authorized events and may submit commands. The [Remote contract](../contracts/remote/README.md) defines which events can arrive and what they mean. Each client chooses its projections, UI and local behavior. A headless client can stream a single answer without maintaining a screen. [Android](android/) will receive rows.

## Interactive app

[meissa-interactive](interactive/src/lib.rs) is an optional Rust implementation of the interaction logic for desktop and terminal. Its MVI loop, intents, effects and view interface are private to those applications. Each window has its own selection, subscriptions and drafts, even when two windows share a dialog.

The [terminal process](../cli/src/main.rs) gives each `InteractiveApp` a [MeissaClient](../core/src/socket.rs) and a temporary [PlainTerminal](../cli/src/terminal.rs). The terminal owns slash commands and formatting. The app owns [selection and unfinished answers](interactive/src/state.rs). A [store](store/src/lib.rs) keeps the rows, in memory for the terminal. A Remote on another device can keep it in a file and open dialogs offline. Machine owns execution.

```mermaid
flowchart LR
    view["PlainTerminal"] -->|Intent| decide["State.decide"]
    decide -->|Machine interaction| client["MeissaClient"]
    decide -->|Local selection| view
    client <-->|Unix socket| host["Machine host"]
    host <--> store[("MachineStore")]
    client -->|Rows| rows[("Row store")]
    rows -->|What is new| view
    client -->|Replies| view
    decide -->|History| rows
```

The Remote turns rows on, names the version it has and receives what changed in the list of dialogs. `/use ID` also follows that dialog. Machine sends the changes in the loaded parts and the newest page. If the two do not meet, a hole stays between them until `/history` fills it. An unknown ID leaves the previous selection in place.

For example, typing `/switch reviewer` produces `Intent::SwitchAgent`. The app resolves the selected dialog before issuing an effect. Machine queues the switch, and its row shows whether it waits, runs or is done. A future button can emit the same intent.

A view returns intents and renders changes. The change argument lets a line-oriented terminal print just the new output. The app works out nothing from events. It drops a piece of an answer whose attempt has ended, and the finished answer arrives as a row.

Closing a view disconnects that client. The [two-terminal test](../cli/tests/processes.rs) verifies that another process receives the final answer and can retrieve it from history. Both [programmatic clients](../docs/cli.md#programmatic-clients) use the same socket without loading a view.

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
