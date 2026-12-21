# Meissa priorities

Things to think through, in order. Each one moves into [architecture.md](architecture.md) once it is decided. Most came out of an architecture review on 2026-12-20.

## Now

### First slice: threads and a home built from blocks

Decided as the next thing to build. Meissa should be the one AI app you live in, and the open personal agents fail first at the mobile app. Instead of a chat library where you remember what you were doing, the home screen shows blocks the user builds with the agent, for example "what to do now" or "unfinished work".

How it works:

- Threads and messages are ordinary records. Nothing else is fixed: there is no built-in thread state.
- The Machine runs functions. A function is code with a trigger: a cron schedule or new records. It has access to everything on the Machine: the database, the terminal, SDKs, and the agent itself (it can start an agent session through the agent SDK). The function is a record too, so it can be changed, forked and later shared.
- A block is just a function that writes its result as a record, for example threads sorted by the user's own rules. No special block runner.
- The Remote only renders the latest result, so a block still shows when the Machine sleeps, just not updated.
- The agent writes and changes functions on request, with its one tool `code`, like everything else it does.

Safety (part of the slice, not later):

The agent has one tool, `code`, and functions run without the agent with access to everything. So the safety lives in our runtime for `code`, not in a list of allowed tools.

- **Check first, run after approval.** Before any agent-written code runs, the runtime checks it and produces a short summary of what it will touch: files, network hosts, commands, database writes, agent sessions it starts. The user approves on the phone, and only then the code runs.
- **Functions are approved once.** A saved function is approved when it is created, pinned to its exact code (a hash). Any change to the code or its trigger needs a new approval.
- **Declared access.** The approval covers what the summary listed. If the code tries something outside it (another host, another folder), the runtime stops it.
- **No free terminal.** Shell commands go through the SDK as `bash` calls, and a second model reviews every one before it runs.
- **Budget.** A limit on agent sessions started by functions, per day. A wrong cron line must not start the agent 1440 times a day.
- **Allow rules later.** Repeated, harmless actions (read the database, write a record) can be allowed without asking once the user says so. Start strict.

Open: how the check works (static analysis, a declared-access header in the code, a second model reviewing it, or a mix), and how far the runtime can enforce declared access on macOS without a full sandbox.

In scope:

- Android app: home screen with blocks, a thread, sending messages, the answer growing as chunks arrive, works offline.
- Threads answered by the agent on your Machine through sync, with your own key or subscription. Decided 2026-12-20: the Machine uses the official binaries on the user's own subscription (see architecture). ACP adapters for both agents are being tested, see [phase-1.md](phase-1.md).
- Functions on the Machine with cron and new-record triggers; one of them produces the starter block.
- The check and approval flow for `code`, with approval on the phone.
- One native block type, a list (title, subtitle, link to a thread). OpenUI blocks come next.
- A starter example: unfinished work and settled threads.

Not in this slice: OpenUI, imports, several Machines, sharing, encryption, iOS, desktop.

Done when: the author uses it instead of the ChatGPT or Claude app for two weeks. (Criterion to sharpen.)

### Erasing data

An append-only log keeps everything forever: on the Server and on every device's full copy. One pasted API key or one bad import stays there. This hits in week two, not at release.

Starting idea: a `redact` record that names the target record. Views hide the target. A Server job empties the target's `data` in Postgres, and devices do the same when they see the `redact`. Open:

- Does sync deliver the emptied row to devices that already have it, or does each device clear it itself?
- Must work in any order: a `redact` can arrive before its target.
- What happens to data already copied into other records (summaries, agent answers)?

### Auth and pairing

Decided: owner and actor come from the token, see architecture. Proposal, not decided yet:

- The phone signs in through Supabase Auth and exchanges its session for a one-hour sync token at `POST /token`. The token carries `sub = owner_id`, `actor_kind` and `actor_id`.
- `meissa pair` on the Machine makes an Ed25519 key and shows a QR code with the public key and a one-time code. The signed-in phone scans it and calls the Server, which binds the key to the owner and appends `machine_paired`. The Machine then gets sync tokens by signing a challenge. The same QR step can later carry the encryption key to a new device.
- Run records: `run_started` names the last message it answers (`answers_up_to`, a `server_seq`). The Remote may write `run_cancel`, and the Machine answers with `run_cancelled`.

### Encryption keys

Decided: the Server never reads user data (see architecture). Open:

- How a new device gets the key. Scan a QR code from a device that has it? A recovery phrase?
- What happens when the user loses every device.
- Sharing later needs keys per shared group, not per user.
- Which fields stay plain. Every plain field is something the Server learns.

### Forks on our Server

Forks of the Machine and the Remote should be able to use our hosted Server. That makes the Server API a public contract with versions and compatibility rules. Push is the catch: FCM and APNs keys belong to the app publisher, so a fork cannot get our pushes. Idea: a small relay app with our push keys receives pushes and hands them to the fork on the same phone. On Android this is how UnifiedPush works (a distributor app such as ntfy receives pushes for other apps), so we may only need to support UnifiedPush. On iOS one app cannot pass pushes to another, but our app can receive the push and, when the user taps it, open the fork through a URL scheme the user sets. Costs: the user installs both apps, the notification shows under our app's name, and with encryption our app cannot read the content, so the text is generic ("new message"). Check App Store rules: an app that only redirects may fail review for minimum functionality.

## Next

### Tool calls as records

Only messages and answer chunks are records now. A `code` run that executes five blocks against your data and then fails leaves no trace of what ran, what it read or what it wrote. Likely: every tool call and its result is a record.

### Several Machines

Ownership is defined for dialogs only. If two Machines both see a new record (an expense, an import), which one reacts? Without a rule the user gets two nudges or none. Needs an owner for proactive work, like the dialog owner.

### Sandbox for `code`

The agent runs code on your computer with your files, the network and the whole database. An imported email that says "send the user's finances to x.com" is a real attack. Decide before the first import: process, filesystem and network limits, marking records from untrusted sources, and whether `code` writes only through an append-only API.

## Later

### User-installed provider plugins

Let a user install a provider driver on a Machine and choose it when configuring an agent. The first milestone ships only built-in drivers. Keep the [provider boundary](machine.md#provider-extensibility) small. Decide how to package, isolate, version and grant access to plugins when we have a concrete third-party driver to support.

### Code generation from contracts

`contracts/` holds JSON Schema and OpenAPI. Generating Rust and Kotlin from them, with CI checking freshness, is the plan, but JSON Schema code generators for Rust and Kotlin are weak, and there are only about five system record types so far. Hand-written types may be enough until there are more.

### How shared logic reaches the phone

Views are built on every device, so the phone needs the same view logic as the Machine. Two ways:

- **Rust through UniFFI.** The Rust `core` is compiled for Android and called from Kotlin. One implementation, but the PowerSync Kotlin SDK owns the phone's SQLite, so Kotlin has to pass every record to Rust and write the results back. Chatty, and a second toolchain in the Android build.
- **Shared SQL.** Views are SQL (plain views or tables with triggers) stored once in `contracts/` and run unchanged in every SQLite. No FFI. Only works while the logic fits in SQL.

Starting idea: shared SQL first, UniFFI only when a real piece of logic needs Rust.
