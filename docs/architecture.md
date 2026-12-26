# Meissa architecture

Status: working proposal. The [Machine library](../machine/README.md) supports local text segments. The [interactive app](../remote/README.md) connects to Machine over a Unix socket. A direct connection between devices and graphical rendering are planned. For now this file covers only user dialogs with the agent: who takes part, where the data lives, and how it syncs. Experiments and longer-term intent are at the end.

Terms are in [glossary.md](glossary.md).

See the [first local Machine milestone](machine.md) for the C4 design and acceptance demo. It explores direct provider access before the phone connection and Android.

## Machine and Remotes

**There is no data server.** Decided 2026-12-25. Machine holds the user's data and a Remote connects to it directly. This replaces the earlier plan with Postgres, PowerSync, `POST /append` and Supabase Auth.

Each running client is a [node](glossary.md#parts-of-the-system). Machine executes commands for the dialogs it owns. A Remote receives rows from Machine and sends commands back. Several nodes on one computer share local storage through [Shared Core](../core/README.md).

The first desktop deployment groups two responsibilities in one process. The host starts Shared Core and a Machine node. A second TUI adds a node without adding another database or dispatcher.

```mermaid
C4Container
  Person(user, "User")
  Container(phone, "Phone Remote", "Kotlin, Compose, SQLite", "Node with a copy of the rows it subscribed to")
  Container(local, "Local Remote", "TUI or headless process", "One node per client instance")
  Container(host, "meissa --machine", "Rust, SQLite", "Shared Core and one Machine node")
  Container_Ext(relay, "Relay", "Iroh, planned", "Helps devices find each other, forwards encrypted traffic, stores nothing")
  System_Ext(llm, "LLM provider", "Model inference")

  Rel(user, phone, "Uses")
  Rel(user, local, "Uses")
  Rel(phone, host, "Commands up, rows down", "Direct encrypted connection")
  Rel(phone, relay, "When no direct path exists")
  Rel(relay, host, "Forwards")
  Rel(local, host, "MeissaClient", "Unix domain socket")
  Rel(host, llm, "Submits eligible work", "Provider adapter")
```

The [default socket](cli.md#local-startup) selects a local store. The dialog's stable `MachineId` selects its executor, and only that Machine may run a command for it. A user with several Machines connects a Remote to each of them. How a terminal on one computer reaches a Machine on another is not designed yet.

## Shared Core and stateful clients

This section describes the clients that run today over the local socket. [Shared Core](../core/README.md) delivers authorized events and tracks an independent position for each consumer. A stateful client builds and owns its projections. A connection can ask for [rows](#rows-down-commands-up) instead, as the terminal does, so a phone needs no reducer of its own. Effects stay local to the client that selected them. Only the owner Machine can execute a dialog command.

The [Machine implementation](dialog-scheduling.md) projects pending work and uses pure functions to select effects. A Remote can project a timeline, add local selection state, render it and decide whether to notify the user. A custom client can use a different architecture. The terminal and both programmatic modes share a socket client. Projection storage and execution stay with each client.

## Stack

- **Rust** for the Machine.
- **Kotlin and Compose** for the Android Remote. The device has its own SQLite. Whether the sync client reaches the phone as Rust through UniFFI or is written again in Kotlin is open, see [priorities.md](priorities.md).
- **Swift and SwiftUI** for iOS, later. Whether KMP keeps a role once shared logic lives in Rust is open.
- **JSON Schema** is the source format for record types. Whether code is generated from it is open, see [priorities.md](priorities.md).
- **SQLite** on Machine and on every Remote with a local store.
- **[Iroh](https://docs.iroh.computer/concepts/relays)** for the direct connection. Chosen by Nash on 2026-12-26, not tried yet. It has a relay we can host ourselves.

## Decided rules

**Every Remote works through one client.** Decided by Nash on 2026-12-26. [MeissaClient](../remote/client/README.md) has a `storage` that shows data and an `actor` that asks Machine to change it. Holes, versions and the connection are hidden inside. An answer of the storage only says whether everything asked for is here. Mini-apps will get raw access to both. The terminal uses it. Android will too if a trial shows a good Kotlin API.

**One schema describes tables and events.** Decided by Nash on 2026-12-26. Code for Machine and every client is generated from [meissa.yaml](../schema/README.md). Mini-apps will describe themselves in the same format.

**A Remote only sends commands.** Machine is the only writer of shared data. A Remote with a local store saves a command, shows its expected result at once and sends it when Machine is reachable. The first terminal Remote requires a running local host even when offline.

**Both sides must be online at the same time.** If Machine sleeps, a command waits on the phone. Android and iOS may not let the app send it in the background, so it can wait until the user opens the app again. Nash accepted this in exchange for having no data server.

**The Machine is almost always on.** It runs on your own computer, because a personal agent works with your own files and tools instead of a copy of them. When the computer sleeps, the Machine is unavailable and its dialogs wait. Keeping it available is the user's choice, not something we hide.

**Each dialog belongs to one Machine.** The dialog stores its `machine_id`, and only that Machine answers. Machines are not interchangeable (a laptop and a home server have different files and tools), and one owner means two Machines never race for the same message. If the owner is off, new messages wait on the Remote, which says so. Moving a dialog to another Machine is left for later.

**Segment ownership.** Decided 2026-12-21. The [DialogSegment contract](machine.md#dialog-segment-contract) exposes one stream for replay and live events. A run is the interval between lifecycle events within a segment. It has no separate identity.

**Dialog events are append-only.** They form Machine's local journal and are not copied to other devices. The [event contract](../contracts/README.md) distinguishes durable records from live updates. A local sequence orders reads on one device. Each reader advances independently.

**The committed answer is authoritative.** `AnswerDelta` is ephemeral. The executor commits the full `Answer` and any private checkpoint together. Local subscribers can show live text. A Remote that receives rows gets each new piece of the text once, see [sync](#rows-down-commands-up).

**Machine decides who the caller is.** Identity comes from the authenticated connection and never from the contents of a command. Only the Machine that owns a dialog writes the records of its runs.

**Presence is the connection.** A Remote knows that Machine is reachable because it is connected. There are no presence records and no heartbeat table.

**The agent runs on the user's own subscription, through the official binaries.** Decided 2026-12-20. The Machine starts the user's installed, unmodified `claude` or `codex` under the user's own login, the way BB and T3 Code do. It never reads, stores or forwards their tokens. Anthropic's terms allow an end user to sign in to the unmodified Claude Code binary with their own subscription. A product that offers Claude login, or routes requests through subscription credentials on behalf of users, is not allowed, and distributing Meissa as a product needs a fresh look at both providers' terms.

**The Machine talks to agents through ACP.** Being tested, not yet decided: the Machine is an ACP client, and Claude Code and Codex come in through their ACP adapters (`claude-agent-acp`, `codex-acp`), which drive the official binaries. The `code` tool is an MCP server the Machine passes to each session. Experiment `experiments/acp-one-tool/` showed that both agents can be limited to `code` alone. Cost: Node on the Machine's computer for the adapters.

## How a message travels

The following path from a phone is planned. A local TUI can use the same journal without a network round trip.

1. The phone saves the message as a command in its own SQLite and displays it as unsent.
2. When it reaches Machine, it sends the command with its ID. Machine runs each ID once, so sending twice is harmless.
3. Machine commits the message, and the batch that confirms the command also carries the new row. The phone replaces its expected result with that row in one transaction.
4. Machine records `AnswerStarted` before calling the provider and commits an `Answer` on success. Every connected Remote subscribed to the dialog receives the changed rows. Private provider data stays on Machine.

## Where data lives

Machine holds everything. A Remote holds the part it subscribed to and the commands it has not delivered yet.

```mermaid
C4Component
  Container_Boundary(machine, "Computer running Shared Core and Machine") {
    ComponentDb(mlog, "Journal", "SQLite, local", "Durable dialog events")
    ComponentDb(mviews, "Tables", "SQLite, local", "Dialogs, messages, mini-app data, counters")
    Component(agent, "Agent", "Rust", "Reads tables, commits answers")
    Component(subs, "Subscriptions", "Rust", "Sends each Remote what changed in its queries")
  }
  Container_Boundary(remote, "Remote (phone)") {
    ComponentDb(rrows, "Rows", "SQLite", "Results of its subscriptions, with their version")
    ComponentDb(rcmds, "Unsent commands", "SQLite", "Applied on top of rows when reading")
  }

  Rel(agent, mviews, "Reads")
  Rel(agent, mlog, "Appends")
  Rel(mlog, mviews, "Builds")
  Rel(mviews, subs, "Changed rows")
  Rel(subs, rrows, "Rows down")
  Rel(rcmds, mlog, "Commands up")
```

The history has no second copy. If Machine's disk dies, everything the phones do not hold is lost, so a backup is needed before anyone relies on Meissa. It is not designed yet.

## Rows down, commands up

Decided 2026-12-25 as the direction. The [query sync spike](../experiments/query-sync/README.md) runs it over a local Unix socket. Machine and the terminal use the downward half since 2026-12-26: rows, versions, holes and growing answers. They have two fixed subscriptions, the list of dialogs and one dialog, and not the query language of the spike. Commands are not saved on the Remote yet. None of it has run on a phone, over a network or with encryption.

- **A Remote subscribes to a query**, for example the last 50 messages of a dialog. Machine sends the rows, then only what changed. One batch moves every subscribed query to the same version in one transaction, so related data never comes from different moments.
- **After a break** the Remote names the version it has and gets the difference. If it is too far behind, it gets a fresh result.
- **Commands work offline.** A read applies unsent commands on top of the rows. A command can check that the data has not changed since. If it has, Machine refuses the command with a reason. An action with arbitrary code waits for Machine, and its result is not predicted.
- **Mini-apps need no code on the Remote.** Their tables are copied whole, and their actions are descriptions both sides can run.
- **Long lists load in parts.** The Remote remembers which stretches of a dialog it has. Whatever lies between them is a hole. The [storage](../remote/client/README.md#storage) returns only the rows after it, says that the answer is not complete and loads the rest. A closed dialog stays on the device and opens offline.
- **Search and totals run on Machine**, because a Remote does not hold all the data. A search is a query with a limit. A counter is an ordinary row that Machine updates in the same transaction as the data it counts. Without a connection, search covers only what is loaded, and the screen says so.
- **The protocol does not carry SQL.** Rows, versions and queries travel as data, so the database can change later.

Proposed limits, not confirmed: a query without a limit is allowed only on a table with a maximum size, about 20 MB for a mini-app. Long tool output is cut and loaded on request.

Open:

- Changing a table while a phone holds commands written for the old one. Proposed: refuse them with a reason.
- Totals that both sides compute, without counting a change twice.
- Access rules. In the spike any Remote can read any table.

State that belongs to one window, such as a draft or an open panel, stays in that window. The [state sync spike](../experiments/state-sync/README.md) compares ways to show it to an agent.

## Repository layout

```
contracts/
  remote/         Events visible to Remotes and compatibility proposal
  records/        Planned JSON Schema of record types
cli/              Local host, interactive terminal and JSON Lines clients
core/             Shared client operations and socket protocol
machine/          Rust, the agent
remote/
  android/        Kotlin, Compose
  interactive/    Optional Rust interaction logic for desktop and terminal
experiments/
docs/
```

Every boundary between parts has a contract in `contracts/`. Whether code is generated from contracts, and how `core` reaches the Remote, is open (see [priorities.md](priorities.md)). Cargo workspace at the root, Gradle inside `remote/`.

Desktop and terminal will share [one set of Dioxus components](../remote/README.md#one-ui-description-two-renderers). Each renderer lays out its own view. The current TUI uses a temporary line-oriented terminal.

## Nobody in between reads user data

Decided. Data travels encrypted between the user's own devices, and no service stores it. A relay sees which devices talk and how much, but not what they say.

What follows from it:

- Pairing means the two devices learn each other's keys. Proposed: the phone scans a QR code shown by Machine. No account is needed. See [priorities.md](priorities.md#pairing).
- Erasing data means deleting it on Machine. Connected Remotes remove their rows, and an offline one does so when it returns.
- Push notifications still need a small service that sends them. It should carry no message text.
- Forks do not depend on a server of ours. They can use their own relay.

Data on disk is not encrypted by Meissa.

## Risks

- One copy of the data until there is a backup.
- An append-only journal has no way to erase yet, see [priorities.md](priorities.md#erasing-data).
- A sleeping Machine cannot answer. Old dialogs that are not on the phone do not open.
- Direct connections from mobile networks are untested. If too many go through the relay, its cost and delay matter.
- Mobile systems suspend the app, so reconnecting has to be fast and reliable.

If reading fresh data while Machine sleeps turns out to be necessary, a service that stores encrypted commands and rows can be added behind the same protocol.

## Experiments

Next is the same protocol between a phone and Machine over Iroh. It should measure how often a direct path works from a mobile network, the time to reconnect and the delivery delay.

Finished:

1. **[Query sync](../experiments/query-sync/README.md).** One Machine and several Remotes over a real Unix socket, with random breaks, restarts and offline work. Data stayed consistent in 800 random stories.
2. **Same-computer attach.** Two terminal nodes connect to Shared Core through the default socket. The [CLI process test](../cli/tests/processes.rs) verifies that when one disconnects mid-answer, the other receives the result.
3. **PowerSync, superseded.** Two desktop clients synced through PowerSync Cloud with p50 of about 205 ms. The code is in git history at commit `9c54ae3`, `experiments/sync/`.

### Voice experiments

Two [standalone experiments](../experiments/voice/README.md) tested a shared graphical and textual view, then a voice model writing scripts against an SDK with a simulated worker. See [the recording](../experiments/voice/code/example/meisa.mp4) and [the proposed integration](voice.md). Neither prototype is part of the Android Remote or the Machine yet.

## Intent

Directions, not designs. Each needs its own design before it is built. Earlier research for them is in [research.md](research.md).

- **OpenUI inside messages.** Certain. An answer can contain an interactive view (a chart, a form, buttons), and the Remote renders it in the dialog.
- **One tool: code.** The agent has a single tool, `code`, with libraries for everything it needs. No other tools.
- **[Voice in the current view](voice.md).** Enter voice on demand in an existing dialog. Share the agent definition, record history and SDK with chat. The Remote supplies the current screen, available actions and focus. A short script can act directly or delegate work through the SDK.
- **[Mini-app SDK and CLI](mini-app-cli.md).** Declare state and actions once. Authorized external agents can use the same actions through a generic CLI, including data operations with the app closed and interactions with a specific live view.
- **User data and user apps.** The agent collects the user's data into tables it can create itself. Users build their own small apps on that data.
- **Sharing.** Share as much as possible: data, and access to the agent, so several people can talk in one dialog on one Machine. Nothing is decided.
