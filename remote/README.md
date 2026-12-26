# Meissa Remotes

A Remote is a [node](../docs/glossary.md#parts-of-the-system) that reads [rows](../contracts/events/src/rows.rs) or authorized events and may submit commands. The [Remote contract](../contracts/remote/README.md) defines which events can arrive and what they mean. Each client chooses its projections, UI and local behavior. A headless client can stream a single answer without maintaining a screen. [Android](android/) will receive rows.

## Interactive app

[meissa-interactive](interactive/src/lib.rs) is an optional Rust implementation of the interaction logic for desktop and terminal. Its MVI loop, intents, effects and view interface are private to those applications. Each window has its own selection, subscriptions and drafts, even when two windows share a dialog.

The [terminal process](../cli/src/main.rs) gives each `InteractiveApp` a [MeissaClient](client/README.md) and a temporary [PlainTerminal](../cli/src/terminal.rs). The terminal owns slash commands and formatting. The app owns the selection and the dialogs opened in this window. The client shows data through its `storage`, changes it through its `actor` and hides everything about delivery. Machine owns execution.

```mermaid
flowchart LR
    view["PlainTerminal"] -->|Intent| app["InteractiveApp"]
    app -->|Actions and queries| client["MeissaClient"]
    client <-->|Unix socket| host["Machine host"]
    host <--> store[("MachineStore")]
    client -->|Current rows| news["news"]
    news -->|What to add to the screen| view
```

`/use ID` asks for the newest 50 rows of that dialog and keeps them current. An unknown ID leaves the previous selection in place. A terminal cannot repaint what it has printed, so [news](interactive/src/news.rs) compares two answers of the storage and returns only what is new. A graphical view can draw the value as it is.

For example, typing `/switch reviewer` produces `Intent::SwitchAgent`. The app adds the selected dialog and calls `switch_agent`. Machine queues the switch, and its row shows whether it waits, runs or is done. A future button can emit the same intent.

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
