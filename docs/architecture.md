# Meissa architecture

Status: working proposal. The [Machine library](../machine/README.md) supports local text segments. Server sync and Remote are planned. For now this file covers only user dialogs with the agent: who takes part, where the data lives, and how it syncs. Experiments and longer-term intent are at the end.

Terms are in [glossary.md](glossary.md).

See the [first local Machine milestone](machine.md) for the C4 design and acceptance demo. It explores direct provider access before sync and Android.

## The three parts

- **Server.** Our backend with Postgres. Every device syncs through it. Today this is the `meissa-dev` Supabase project plus PowerSync Cloud.
- **Machine.** The process that runs the agent. It holds the LLM key and answers in dialogs. It lives on the user's computer. A user can have several Machines, for example a laptop and a home server.
- **Remote.** The remote control: the phone, tablet, desktop or terminal app the user looks at. It has every dialog on the device, so it works offline.

```mermaid
C4Container
  Person(user, "User")
  Container(phone, "Remote (phone)", "Kotlin, Compose, SQLite", "UI and a full local copy")
  Container(local, "Remote (same computer)", "Desktop or terminal app", "No copy of its own, attaches to the Machine")
  Container(machine, "Machine", "Rust, SQLite", "Agent, LLM key, a full local copy")
  Container_Ext(server, "Server", "Postgres and PowerSync", "Sync hub")
  Container_Ext(auth, "Login", "Supabase Auth for now", "Issues the JWT")
  System_Ext(llm, "LLM provider", "HTTPS streaming API")

  Rel(user, phone, "Uses")
  Rel(user, local, "Uses")
  Rel(phone, server, "Sync", "PowerSync")
  Rel(local, machine, "Attach", "local socket")
  Rel(machine, server, "Sync", "PowerSync")
  Rel(phone, auth, "Sign in")
  Rel(machine, llm, "Prompts", "HTTPS")
```

Every Machine and every Remote keeps its own SQLite copy of the user's dialogs, and they all sync through the Server. Devices never talk to each other directly. The Machine works on its local copy too, not on the Server's Postgres: the agent reads and writes the same SQLite as every other client.

One exception. A Remote on the same computer as a Machine does not keep a second copy. It connects to the Machine over a local socket and reads and writes through it, live queries included. Rule: one copy per computer.

Signing in plus receiving the key is pairing. A new Remote logs in as the same user, gets the key from a device that has it, and receives the same dialogs.

## Shared Core and stateful clients

[Shared Core](../core/README.md) will deliver authorized events and track an independent position for each consumer. A stateful client builds and owns its projections. Two clients can read the same message and derive different state, even on the same computer. Effects stay local to the client that selected them. Only the owner Machine can execute a dialog command.

The [Machine implementation](dialog-scheduling.md) projects pending work and uses pure functions to select effects. A Remote can project a timeline, add local selection state, render it and decide whether to notify the user. A custom client can use a different architecture. The first shared component will be the journal reader. Projection storage and execution stay with each client.

## Stack

- **Rust** for the Machine and the Server.
- **Kotlin and Compose** for the Android Remote. The PowerSync Kotlin SDK owns the device SQLite. Whether shared logic reaches the phone as Rust through UniFFI or as shared SQL is open, see [priorities.md](priorities.md).
- **Swift and SwiftUI** for iOS, later. Whether KMP keeps a role once shared logic lives in Rust is open.
- **JSON Schema** is the source format for record types. Whether code is generated from it is open, see [priorities.md](priorities.md).
- **PowerSync** for sync, Postgres on the Server.

## Decided rules

**Remotes only add.** A Remote never edits anything in place. It only writes new records, such as a message. The record appears on screen at once and uploads when the network is back, so the app works offline and without any Machine running.

**The Machine is almost always on.** It runs on your own computer, because a personal agent works with your own files and tools instead of a copy of them. When the computer sleeps, the Machine is unavailable and its dialogs wait. Keeping it available is the user's choice, not something we hide.

**Each dialog belongs to one Machine.** The dialog stores its `machine_id`, and only that Machine answers. Machines are not interchangeable (a laptop and a home server have different files and tools), and one owner means two Machines never race for the same message. If the owner is off, new messages wait and the Remote says so. Moving a dialog to another Machine is left for later.

**Segment ownership.** Decided 2026-12-21. The [DialogSegment contract](machine.md#dialog-segment-contract) exposes one stream for replay and live events. A run is the interval between lifecycle events within a segment. It has no separate identity.

**Nothing is edited, everything is appended.** Dialogs, messages and run status are records in an append-only log. A correction is a new record. A run's state is a series of records (`run_started`, then `run_finished` or `run_failed`), never an updated row. Inside a dialog, records are ordered by `server_seq`, not by device clocks.

**The answer arrives in chunks.** While the agent answers, it appends an `answer_chunk` record about every 500 ms. The Remote's view joins the chunks into one message. This stays append-only and needs no second channel next to sync. Experiment 1 measured about 200 ms from write to the other device at p50, so chunks feel live. SSE is added only if this turns out too slow.

**A finished run ends with one `answer` record.** Decided 2026-12-20. At the end of a run the Machine appends `answer` with the full text, then `run_finished`. Views show `answer` when it exists and the joined chunks until then. This lets chunks be compacted away later without changing what any device shows.

**Owner and actor come from the token.** Decided 2026-12-20. `owner_id` is the sync key, `author_id` stays for attribution. The Server sets `owner_id`, `actor_kind` (`remote`, `machine` or `server`) and `actor_id` from the token on every write and never takes them from the client. Each actor kind has an explicit list of record types it may write, with no wildcards such as `run_*`. Records of a run in a dialog may be written only by the Machine that owns the dialog.

**Machine presence is events in the log.** Decided 2026-12-20. The Machine keeps one WebSocket open to the Server. The Server appends `machine_online` and `machine_offline` (reason `closed` or `timeout`) with `actor_kind = server` when that connection changes state, with a short delay so a flapping network does not flood the log. No heartbeat records, no timer on the Remote, and no mutable synced table for status, so the rule that sync moves only log records holds. PowerSync knows when clients connect, but only shows it in its dashboard logs, with no API or webhook, so it cannot be the source.

**The agent runs on the user's own subscription, through the official binaries.** Decided 2026-12-20. The Machine starts the user's installed, unmodified `claude` or `codex` under the user's own login, the way BB and T3 Code do. It never reads, stores or forwards their tokens. Anthropic's terms allow an end user to sign in to the unmodified Claude Code binary with their own subscription. A product that offers Claude login, or routes requests through subscription credentials on behalf of users, is not allowed, and distributing Meissa as a product needs a fresh look at both providers' terms.

**The Machine talks to agents through ACP.** Being tested, not yet decided: the Machine is an ACP client, and Claude Code and Codex come in through their ACP adapters (`claude-agent-acp`, `codex-acp`), which drive the official binaries. The `code` tool is an MCP server the Machine passes to each session. Experiment `experiments/acp-one-tool/` showed that both agents can be limited to `code` alone. Cost: Node on the Machine's computer for the adapters.

**Only the log syncs.** Decided 2026-12-20. What the Server needs for itself, such as Machine public keys for checking tokens, lives in its own tables that are never synced. Facts users should see, such as a Machine being paired, go into the log as records.

## How a message travels

1. The user types on the phone. The phone writes the message into its copy and shows it.
2. The message uploads to the Server and syncs to every device of the user.
3. The Machine that owns the dialog sees it and appends `run_started`.
4. While it works, it appends `answer_chunk` records. Every device shows the answer growing.
5. At the end it appends `answer` with the full text and `run_finished`, or `run_failed` on error.
6. If the Machine dies or loses the network mid-run, its WebSocket to the Server drops and the Server appends `machine_offline`. A run with `run_started` before `machine_offline` (by `server_seq`) and no `run_finished` shows as interrupted on every device.

## Where data lives

Only the log is synced. What the Remote shows, like the dialog list, a dialog's messages and search, is built from the log on each device and is never synced.

```mermaid
C4Component
  Container_Boundary(server, "Server") {
    ComponentDb(slog, "Log", "Postgres", "Dialogs, messages, runs")
    Component(append, "POST /append", "Server API", "Sets owner and actor from the token, checks the type, skips records it already has")
  }
  Container_Boundary(machine, "Machine copy") {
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

PowerSync does the sync for now. It is a stopgap. Later we want sync to be optional and replaceable by our own. To keep that cheap:

- The apps and the agent read and write only their local SQLite. They never call PowerSync directly.
- PowerSync moves only log records. They are append-only with ids made on the device, so any other transport can deliver them.
- Nothing PowerSync specific (bucket names, stream parameters, its client schema) shows up in record types, views or queries.
- The Server numbers records in the order they arrive. PowerSync does not need this number. Our own sync later will: "send me the records after number N".
- Writing is one Server API method, `POST /append` (name decided 2026-12-20): insert the records, skip any whose id already exists. Sending twice is harmless.
- Cleanup is our policy, not a timer. The user's own data is always subscribed, so PowerSync never deletes it by age.

## Repository layout

```
contracts/
  records/        JSON Schema of record types
  server-api/     OpenAPI of the Server
core/             Shared Core design, local event delivery for clients
machine/          Rust, the agent
server/           Rust backend, supabase/, powersync/
remote/
  android/        Kotlin, Compose
experiments/
docs/
```

Every boundary between parts has a contract in `contracts/`. Whether code is generated from contracts, and how `core` reaches the Remote, is open (see [priorities.md](priorities.md)). Cargo workspace at the root, Gradle inside `remote/`.

Later: a desktop Remote in Rust on GPUI, in the same process as the Machine or next to it. Running in process needs no socket and no attach contract. Open: OpenUI has no GPUI runtime, so the desktop needs its own renderer.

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
2. **Same-computer attach.** A desktop or terminal Remote connects to a Machine over a local socket. Pass: it shows the dialog live from the Machine's copy, and its messages sync like any other.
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
