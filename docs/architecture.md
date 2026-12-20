# Meissa architecture

Status: working proposal. Nothing is built yet. For now this file covers only user dialogs with the agent: who takes part, where the data lives, and how it syncs. Experiments and longer-term intent are at the end.

Terms are in [glossary.md](glossary.md).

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

Signing in is pairing. A new Remote logs in as the same user and receives the same dialogs.

## Stack

- **Rust** for the shared core (log, schema checks, rules, views), the Machine and the Server. Rules and nudges run on device offline through UniFFI bindings.
- **Kotlin and Compose** for the Android Remote. The PowerSync Kotlin SDK owns the device SQLite, so the Rust core on the phone does no IO: Kotlin passes records in and gets views and nudges back.
- **Swift and SwiftUI** for iOS, later. Whether KMP keeps a role once shared logic lives in Rust is open.
- **JSON Schema** is the source format for record types. Rust, Kotlin and Swift types are generated from it.
- **PowerSync** for sync, Postgres on the Server.

## Decided rules

**Remotes only add.** A Remote never edits anything in place. It only writes new records, such as a message. The record appears on screen at once and uploads when the network is back, so the app works offline and without any Machine running.

**Each dialog belongs to one Machine.** The dialog stores its `machine_id`, and only that Machine answers. Machines are not interchangeable (a laptop and a home server have different files and tools), and one owner means two Machines never race for the same message. If the owner is off, new messages wait and the Remote says so. Moving a dialog to another Machine is left for later.

**Nothing is edited, everything is appended.** Dialogs, messages and run status are records in an append-only log. A correction is a new record.

**Tokens are not data.** While the agent answers, the text streams to the Remote over SSE. Only the finished answer is written to the log. Writing every token through sync would rewrite a row per token and multiply sync traffic. If the stream breaks, the answer still arrives through sync.

## How a message travels

1. The user types on the phone. The phone writes the message into its copy and shows it.
2. The message uploads to the Server and syncs to every device of the user.
3. The Machine that owns the dialog sees it and writes a run record (`streaming`) with the id the answer will get. Retrying the upload is safe because the message id is unique.
4. The Machine sends the tokens to the Server. Every Remote that sees a `streaming` run opens `GET /runs/{id}/stream` on the Server and shows the live text. Devices never talk directly, so the stream goes through the Server too. A dropped stream resumes with `Last-Event-ID`.
5. At the end the Machine writes the answer and sets the run to `done` (or `failed`) in one go, and it syncs to every device.
6. The Remote shows the synced answer once it arrives, and the stream text until then. The id is the same, so nothing duplicates or flickers.

## Where data lives

Only the log is synced. What the Remote shows, like the dialog list, a dialog's messages and search, is built from the log on each device and is never synced.

```mermaid
C4Component
  Container_Boundary(server, "Server") {
    ComponentDb(slog, "Log", "Postgres", "Dialogs, messages, runs")
    Component(upload, "Upload", "Server API", "Checks the author, skips records it already has")
  }
  Container_Boundary(machine, "Machine copy") {
    ComponentDb(mlog, "Log", "SQLite, synced", "The user's records")
    ComponentDb(mviews, "Views", "SQLite, local only", "Dialog list, messages, search")
    Component(agent, "Agent", "Rust", "Reads views, appends answers")
  }
  Container_Boundary(remote, "Remote copy (phone)") {
    ComponentDb(rlog, "Log", "SQLite, synced", "Same records")
    ComponentDb(rviews, "Views", "SQLite, local only", "Built the same way")
  }

  Rel(agent, mviews, "Reads")
  Rel(agent, mlog, "Appends")
  Rel(mlog, mviews, "Builds")
  Rel(rlog, rviews, "Builds")
  Rel(mlog, upload, "Uploads")
  Rel(rlog, upload, "Uploads")
  Rel(upload, slog, "Inserts")
  Rel(slog, mlog, "Syncs")
  Rel(slog, rlog, "Syncs")
```

A record has `id` (UUIDv7, made on the device), `author_id`, `type`, `data` (JSON) and `created_at`. A message is a record of type `message`. There is no separate chat table.

Records reach each device in a different order, and an offline phone can upload an old message late. Views must come out the same whatever the order, so a late record needs no rebuild.

## Sync today and later

PowerSync does the sync for now. It is a stopgap. Later we want sync to be optional and replaceable by our own. To keep that cheap:

- The apps and the agent read and write only their local SQLite. They never call PowerSync directly.
- PowerSync moves only log records. They are append-only with ids made on the device, so any other transport can deliver them.
- Nothing PowerSync specific (bucket names, stream parameters, its client schema) shows up in record types, views or queries.
- The Server numbers records in the order they arrive. PowerSync does not need this number. Our own sync later will: "send me the records after number N".
- Upload is one statement: insert the record, skip it if the id already exists. Sending twice is harmless.
- Cleanup is our policy, not a timer. The user's own data is always subscribed, so PowerSync never deletes it by age.

## What this costs

Dialogs now sit in the Server's Postgres, not only on the user's devices. For the prototype this is fine: it is the owner's own project and own data. Before anyone else uses Meissa, either self-host the Server at home, or encrypt `data` with a key only the user's devices have, so the Server stores ciphertext.

## Risks

- An append-only log has no way to erase. Solve before any public release.
- The PowerSync Rust SDK is beta, and the Machine depends on it for its copy. If it breaks, the fallback is our own sync for the Machine, not Postgres access.
- PowerSync Cloud may not reach Supabase's IPv6-only database host. Check at the first deploy.

## Experiments

Each one has a pass condition written before it starts.

1. **A dialog end to end.** A phone and a Machine on `meissa-dev`. Pass: a message shows up on the other device within one second at p95, 200 offline messages sync with no duplicates, nothing is deleted after a day offline, and the first deploy reaches the database.
2. **Same-computer attach.** A desktop or terminal Remote connects to a Machine over a local socket. Pass: it shows the dialog live from the Machine's copy, and its messages sync like any other.
3. **Machine on the Rust SDK.** The Machine keeps its copy with the PowerSync Rust SDK. Pass: one run reads the dialog from the local copy, writes the answer, and the answer shows up on a Remote.

## Intent

Directions, not designs. Each needs its own design before it is built. Earlier research for them is in [research.md](research.md).

- **OpenUI inside messages.** Certain. An answer can contain an interactive view (a chart, a form, buttons), and the Remote renders it in the dialog.
- **One tool: code.** The agent has a single tool, `code`, with libraries for everything it needs. No other tools.
- **User data and user apps.** The agent collects the user's data into tables it can create itself. Users build their own small apps on that data.
- **Sharing.** Share as much as possible: data, and access to the agent, so several people can talk in one dialog on one Machine. Nothing is decided.
