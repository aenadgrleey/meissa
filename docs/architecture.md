# Meissa architecture

Status: working proposal. The [Machine library](../machine/README.md) supports local text segments. The [interactive app](../remote/README.md) connects to Machine over a Unix socket. Server sync and graphical rendering are planned. For now this file covers only user dialogs with the agent: who takes part, where the data lives, and how it syncs. Experiments and longer-term intent are at the end.

Terms are in [glossary.md](glossary.md).

See the [first local Machine milestone](machine.md) for the C4 design and acceptance demo. It explores direct provider access before sync and Android.

## Server and client nodes

Each running client is a [node](glossary.md#parts-of-the-system). Machine executes commands for dialogs it owns. Remotes build their own projections of [published events](../contracts/remote/README.md) and can submit commands. Multiple nodes on a device share local storage and sync through [Shared Core](../core/README.md). The Server relays authorized records between devices.

The first desktop deployment groups two responsibilities in one process. The host starts Shared Core and a Machine node. A second TUI adds a node without adding another database, sync connection or dispatcher.

```mermaid
C4Container
  Person(user, "User")
  Container(phone, "Phone Remote", "Kotlin, Compose, SQLite", "Node with a local copy of authorized data")
  Container(local, "Local Remote", "TUI or headless process", "One node per client instance")
  Container(host, "meissa --machine", "Rust, SQLite", "Shared Core and one Machine node")
  Container_Ext(server, "Server", "Postgres and PowerSync", "Sync hub")
  Container_Ext(auth, "Login", "Supabase Auth for now", "Issues the JWT")
  System_Ext(llm, "LLM provider", "Model inference")

  Rel(user, phone, "Uses")
  Rel(user, local, "Uses")
  Rel(phone, server, "Sync", "Server API and PowerSync")
  Rel(local, host, "MeissaClient", "Unix domain socket")
  Rel(host, server, "Sync", "Server API and PowerSync")
  Rel(phone, auth, "Sign in")
  Rel(host, llm, "Submits eligible work", "Provider adapter")
```

The [default socket](cli.md#local-startup) selects a local store. The dialog's stable `MachineId` selects its executor. A terminal on a laptop can write to a dialog owned by a home computer. The laptop records the command locally. Once sync is available, the home Machine receives the command through its own journal. Only that Machine may run it.

Signing in plus receiving the key is pairing. A new Remote logs in as the same user, gets the key from a device that has it, and receives the same dialogs.

## Shared Core and stateful clients

[Shared Core](../core/README.md) will deliver authorized events and track an independent position for each consumer. A stateful client builds and owns its projections. Two clients can read the same message and derive different state, even on the same computer. Effects stay local to the client that selected them. Only the owner Machine can execute a dialog command.

The [Machine implementation](dialog-scheduling.md) projects pending work and uses pure functions to select effects. A Remote can project a timeline, add local selection state, render it and decide whether to notify the user. A custom client can use a different architecture. The terminal and both programmatic modes share a socket client. Projection storage and execution stay with each client.

## Stack

- **Rust** for the Machine and the Server.
- **Kotlin and Compose** for the Android Remote. The PowerSync Kotlin SDK owns the device SQLite. Whether shared logic reaches the phone as Rust through UniFFI or as shared SQL is open, see [priorities.md](priorities.md).
- **Swift and SwiftUI** for iOS, later. Whether KMP keeps a role once shared logic lives in Rust is open.
- **JSON Schema** is the source format for record types. Whether code is generated from it is open, see [priorities.md](priorities.md).
- **PowerSync** for sync, Postgres on the Server.

## Decided rules

**Remotes only add.** A Remote never edits anything in place. It only writes new records, such as a message. A Remote with a local store can show the record immediately and sync when the network returns. The first terminal Remote requires a running local host even when offline.

**The Machine is almost always on.** It runs on your own computer, because a personal agent works with your own files and tools instead of a copy of them. When the computer sleeps, the Machine is unavailable and its dialogs wait. Keeping it available is the user's choice, not something we hide.

**Each dialog belongs to one Machine.** The dialog stores its `machine_id`, and only that Machine answers. Machines are not interchangeable (a laptop and a home server have different files and tools), and one owner means two Machines never race for the same message. If the owner is off, new messages wait and the Remote says so. Moving a dialog to another Machine is left for later.

**Segment ownership.** Decided 2026-12-21. The [DialogSegment contract](machine.md#dialog-segment-contract) exposes one stream for replay and live events. A run is the interval between lifecycle events within a segment. It has no separate identity.

**Dialog events are append-only.** The [event contract](../contracts/README.md) distinguishes durable records from live updates. A local sequence orders reads on one device. Each reader advances independently.

**The committed answer is authoritative.** `AnswerDelta` is ephemeral. The executor commits the full `Answer` and any private checkpoint together. Local subscribers can show live text. How to show an in-flight answer on another device is open. The earlier synchronized chunk proposal is historical.

**Owner and actor come from the token.** Decided 2026-12-20. `owner_id` is the sync key, `author_id` stays for attribution. The Server sets `owner_id`, `actor_kind` (`remote`, `machine` or `server`) and `actor_id` from the token on every write and never takes them from the client. Each actor kind has an explicit list of record types it may write, with no wildcards such as `run_*`. Records of a run in a dialog may be written only by the Machine that owns the dialog.

**Machine presence is events in the log.** Decided 2026-12-20. The Machine keeps one WebSocket open to the Server. The Server appends `machine_online` and `machine_offline` (reason `closed` or `timeout`) with `actor_kind = server` when that connection changes state, with a short delay so a flapping network does not flood the log. No heartbeat records, no timer on the Remote, and no mutable synced table for status, so the rule that sync moves only log records holds. PowerSync knows when clients connect, but only shows it in its dashboard logs, with no API or webhook, so it cannot be the source.

**The agent runs on the user's own subscription, through the official binaries.** Decided 2026-12-20. The Machine starts the user's installed, unmodified `claude` or `codex` under the user's own login, the way BB and T3 Code do. It never reads, stores or forwards their tokens. Anthropic's terms allow an end user to sign in to the unmodified Claude Code binary with their own subscription. A product that offers Claude login, or routes requests through subscription credentials on behalf of users, is not allowed, and distributing Meissa as a product needs a fresh look at both providers' terms.

**The Machine talks to agents through ACP.** Being tested, not yet decided: the Machine is an ACP client, and Claude Code and Codex come in through their ACP adapters (`claude-agent-acp`, `codex-acp`), which drive the official binaries. The `code` tool is an MCP server the Machine passes to each session. Experiment `experiments/acp-one-tool/` showed that both agents can be limited to `code` alone. Cost: Node on the Machine's computer for the adapters.

**Only the log syncs.** Decided 2026-12-20. What the Server needs for itself, such as Machine public keys for checking tokens, lives in its own tables that are never synced. Facts users should see, such as a Machine being paired, go into the log as records.

## How a message travels

The following cross-device path is planned. A local TUI can use the same journal without a network round trip.

1. The phone Remote appends a `Message` to its local store and displays it.
2. The sync adapter uploads the command through `POST /append`. PowerSync delivers authorized records to the computer hosting the owner Machine.
3. The owner Machine processes the journal change. It records `AnswerStarted` before submission and commits an `Answer` on success. Other nodes can observe the dialog independently.
4. The sync adapter publishes the permitted outcome through the Server. The phone displays it from its own store. Private provider data stays on the owner computer.

The Remote never opens a direct network connection to the owner Machine. Any provider WebSocket or proposed presence connection serves a different purpose.

## Where data lives

Only the log is synced. What the Remote shows, like the dialog list, a dialog's messages and search, is built from the log on each device and is never synced.

```mermaid
C4Component
  Container_Boundary(server, "Server") {
    ComponentDb(slog, "Log", "Postgres", "Dialogs, messages, runs")
    Component(append, "POST /append", "Server API", "Sets owner and actor from the token, checks the type, skips records it already has")
  }
  Container_Boundary(machine, "Computer running Shared Core and Machine") {
    ComponentDb(mlog, "Log", "SQLite, synced", "The user's records")
    ComponentDb(mviews, "Machine projections", "Local", "Active segment, pending work, provider pauses")
    Component(agent, "Agent", "Rust", "Reads views, appends answers")
  }
  Container_Boundary(remote, "Remote copy (phone)") {
    ComponentDb(rlog, "Log", "SQLite, synced", "Authorized records")
    ComponentDb(rviews, "Remote projections", "Local", "Timeline, unread counts, search")
  }

  Rel(agent, mviews, "Reads")
  Rel(agent, mlog, "Appends")
  Rel(mlog, mviews, "Builds")
  Rel(rlog, rviews, "Builds")
  Rel(mlog, append, "Appends")
  Rel(rlog, append, "Appends")
  Rel(append, slog, "Inserts")
  Rel(slog, mlog, "Syncs")
  Rel(slog, rlog, "Syncs")
```

A record has `id` (UUIDv7, made on the device), `author_id`, `type`, `data` (JSON) and `created_at`. A message is a record of type `message`. There is no separate chat table.

Records reach each device in a different order, and an offline phone can upload an old message late. Each client defines how its projections incorporate late records. Replicas of the same projection over the same authorized records must converge regardless of delivery order. How the agent treats a late message (one written before its last answer) is open.

## Sync today and later

PowerSync is planned for the first sync integration. The [draft Remote stream](../server/powersync/remote.example.yaml) selects durable events by type and recipient. The [Remote contract](../contracts/remote/README.md) proposes how different client versions read them. The publication table and stream are not deployed.

- Nodes access the local store through MeissaClient. Only the sync adapter interacts with PowerSync.
- PowerSync moves only log records. They are append-only with ids made on the device, so any other transport can deliver them.
- Nothing PowerSync specific (bucket names, stream parameters, its client schema) shows up in record types, views or queries.
- The Server numbers records in the order they arrive. PowerSync does not need this number. Our own sync later will: "send me the records after number N".
- Writing is one Server API method, `POST /append` (name decided 2026-12-20): insert the records, skip any whose id already exists. Sending twice is harmless.
- Cleanup is our policy, not a timer. The user's own data is always subscribed, so PowerSync never deletes it by age.

## Repository layout

```
contracts/
  remote/         Events visible to Remotes and compatibility proposal
  records/        Planned JSON Schema of record types
  server-api/     OpenAPI of the Server
cli/              Local host, interactive terminal and JSON Lines clients
core/             Shared client operations and socket protocol
machine/          Rust, the agent
server/           Rust backend, supabase/, powersync/
remote/
  android/        Kotlin, Compose
  interactive/    Optional Rust interaction logic for desktop and terminal
experiments/
docs/
```

Every boundary between parts has a contract in `contracts/`. Whether code is generated from contracts, and how `core` reaches the Remote, is open (see [priorities.md](priorities.md)). Cargo workspace at the root, Gradle inside `remote/`.

Desktop and terminal will share [one set of Dioxus components](../remote/README.md#one-ui-description-two-renderers). Each renderer lays out its own view. The current TUI uses a temporary line-oriented terminal.

## The Server never reads user data

Decided. `data` is encrypted on the device with a key only the user's devices have, and the Server stores ciphertext. Whoever needs to read data holds the key: the user's Machines and Remotes, or a hosted Machine if the user chooses one.

What follows from it:

- The Server checks only plain metadata on append: `id`, `owner_id`, author, actor kind, `type`, `created_at`. It cannot validate the contents.
- Sync can filter only on those plain columns.
- Erasure on the Server means deleting ciphertext, which it can do without reading it.
- Forks can use our Server safely. It sees nothing, so any client that speaks the Server contract can connect.
- Signing in is no longer enough to pair a device: a new device also needs the key. Key transfer is open, see [priorities.md](priorities.md).

The prototype still stores plaintext. Encryption comes before anyone else uses Meissa.

## Risks

- An append-only log has no way to erase. Being designed now, see [priorities.md](priorities.md).
- The PowerSync Rust SDK is beta, and the Machine depends on it for its copy. If it breaks, the fallback is our own sync for the Machine, not Postgres access.

## Experiments

Each one has a pass condition written before it starts.

1. **A dialog end to end.** A phone and a Machine on `meissa-dev`. Pass: a message shows up on the other device within one second at p95, 200 offline messages sync with no duplicates, nothing is deleted after a day offline, and the first deploy reaches the database.
   Confirmed on desktop. First run (two desktop clients, Rust SDK and Kotlin SDK, through an axum stand-in for the Server API): p50 about 205 ms, p95 243 to 342 ms in three of four runs, one run with a 5.7 s stall of unknown cause. Offline test passed in both directions. PowerSync Cloud reached the IPv6-only database host. Not yet checked: a day offline, a real phone. The code was removed after the run, along with its table and sync stream on `meissa-dev`. It is in git history at commit `9c54ae3`, `experiments/sync/`.
2. **Same-computer attach.** Two terminal nodes connect to Shared Core through the default socket. The [CLI process test](../cli/tests/processes.rs) verifies that when one disconnects mid-answer, the other receives the result.
3. **Machine on the Rust SDK.** The Machine keeps its copy with the PowerSync Rust SDK. Pass: one run reads the dialog from the local copy, writes the answer, and the answer shows up on a Remote.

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
