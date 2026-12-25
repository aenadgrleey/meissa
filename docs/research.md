# Meissa research notes

Background research and earlier ideas behind the [Intent](architecture.md#intent) items. Nothing here is decided. What is decided lives in [architecture.md](architecture.md). Points that later decisions replaced are marked **Superseded**.

**Updated 2026-12-25.** Meissa has no data server and no PowerSync. Machine and Remote [connect directly](architecture.md#rows-down-commands-up). Mentions of PowerSync, Postgres, Sync Streams, `server_seq` and a synced log below are history.

## Contents

- [Effects of `code` as state machines](#effects-of-code-as-state-machines)
- [Packs](#packs)
- [Generated UI with OpenUI](#generated-ui-with-openui)
- [Data model ideas](#data-model-ideas)
- [Chat inside apps](#chat-inside-apps)
- [Handlers without our own language](#handlers-without-our-own-language)
- [Voice mode and the command registry](#voice-mode-and-the-command-registry)
- [Agent harness](#agent-harness)
- [The first mini-app plan](#the-first-mini-app-plan)
- [Alternatives considered](#alternatives-considered)

## Effects of `code` as state machines

Idea, 2026-12-20. Relates to the safety part of the first slice in [priorities.md](priorities.md).

The agent's code does nothing to the world directly. Every side effect goes through our SDK: read the database, write a record, call a host, run a command, start an agent session. That makes SDK calls the complete list of what the code can do, and lets us record and reason about them.

- **Record every run.** Each SDK call is logged with its arguments, so a run is a trace of effects. Runs and the agent's state can be rebuilt from traces.
- **Dry run before approval.** Run the code against a mock SDK that answers with recorded or fake data and records the calls. The trace is the summary the user approves: "reads threads, writes 1 record, calls api.example.com 3 times".
- **Count before running.** A function that calls the SDK in a loop: how many times will it fire? A dry run gives the count for this input. In general it cannot be computed (the halting problem), so either bound loops (a step budget, or a language with bounded loops such as Starlark) or approve a limit, not an exact number.
- **Approval as a state machine.** Describe what is allowed as a finite automaton over SDK calls: which calls, in which order, how many times. The runtime checks every live call against the automaton and stops the code on the first call it does not accept. Approval then means accepting an automaton, and enforcement is a runtime monitor, without a full OS sandbox.
- **Agent state the same way.** A run moves through states (planning, reading, waiting for approval, writing, done or failed). If those states are explicit, run records (`run_started`, `run_finished`, `run_failed`) and timeouts follow from the automaton instead of being designed by hand.

Shell: the code gets no free terminal. Shell commands go through the SDK too, as one `bash` call, so they appear in the trace like any other effect. Every `bash` call is reviewed by a second model before it runs, because a shell command cannot be checked against the automaton the way a typed SDK call can.

Open:

- A dry run with fake data can take a different path than the real run. The live monitor is what keeps the real run inside the approval.
- How to show an automaton to a person on a phone in one readable sentence.

References to read: runtime verification (monitors built from automata or temporal logic), effect systems, CaMeL from Google DeepMind (separates the code a model writes from the untrusted data it handles, and tracks data flow), Starlark's deterministic, bounded execution.

## Packs

**Earlier idea**, from the first brief. It assumed hand-built apps per goal, configured by the agent. Now users build their own apps and the agent works through one `code` tool, so packs may not fit.

A pack is a ready set for one kind of goal: an agent persona, a plan with milestones bound to metrics, two to four hand-built apps, record types, and nudge rules such as "three days without entries, remind". The agent sets packs up and may add small custom pieces, but the core of each pack is hand-made and tested.

| Order | Pack | What it covers |
| --- | --- | --- |
| 1 | Dogs and other pets | Per-dog records, meds schedule, food stock forecast, weight trend, expenses. Not a vet: any symptom goes to a vet. |
| 2 | Financial goal | Save X by a date, with debt payoff as a mode. Reuses expense records from other packs. |
| 3 | Relocation | One country corridor only. |
| 4 | Deal-based side business | Reselling, car import. |

Out of scope: health and medical (App Store guideline 1.4.1, liability), running and gym (sensor-driven, strong incumbents), weddings.

## Generated UI with OpenUI

OpenUI in agent messages is certain (see Intent). The notes below go further: apps built from OpenUI.

- OpenUI (thesysdev/openui, OpenUI Lang) is the likely view layer that the first plan meant to build ourselves. WebView stays the escape hatch for anything more complex.
- Apps are data. Their UI, queries and table definitions are stored as records, synced to every device of the user, and the user (through the agent) can change them.
- Slots, not "everything is a composition". Chat stays the simplest atom and is not user-composable. Apps are the customizable layer on top.
- iOS: write it in Swift with OpenUI's SwiftUI runtime instead of porting OpenUI's Kotlin runtime to KMP. Cost: the component catalog and host glue are written twice, so one spec JSON is the source of truth and CI checks both platform exports against it.

### How it fits

- What it is: the model writes a compact text language (`root = Screen([...])`); a runtime parses it while it streams and draws it with components we register. The server builds the system prompt from an exported library spec (`openuiExportSpec` writes `openui-spec.json`, the backend calls `generateSystemPrompt` from `@openuidev/lang-core`). The app never sends the spec at runtime.
- Native runtimes exist (version 1.3.0): `com.openui:openui-compose` for Jetpack Compose and a Swift package for SwiftUI (iOS 17+, Swift 6.4 / Xcode 27). They are native ports of `lang-core`, not JS wrappers. They ship no components and no theme.
- It answers the open boundary from [Rust core boundary](#rust-core-boundary): the OpenUI Kotlin runtime is the "small Kotlin interpreter" that evaluates synchronously inside composition, with no per-node FFI into the Rust core.
- Mapping of `defineApp({ state, handlers, view })`:
  - `view` is OpenUI Lang source, stored as a row.
  - Durable data is facts plus SQL projections watched through PowerSync. Not reducer state.
  - Ephemeral UI state (filter, tab, form draft) is OpenUI's own state (`$variables`, forms, `@Set`/`@Reset`, serializable to JSON).
  - `handlers` become a custom OpenUI action (`Dispatch(name, args)`) handled by the host.
- With UI state owned by OpenUI, the reducer shrinks to a command handler in the Rust core (one implementation on server and device, offline through UniFFI):
  ```rust
  fn handle(action: &Action, ui: &Json, data: &Snapshot) -> Outcome  // Outcome { ui: Option<Json>, effects: Vec<Effect> }
  enum Effect { InsertFact { kind: String, data: Json }, Notify(..), BackendCall(..), ToAssistant(String) }
  ```
  Loop: tap, `Dispatch`, `core.handle`, `InsertFact`, local PowerSync write, `watch` on the app's queries, new data, re-render.
- Most trackers need no handler code: a generic `InsertFact(type, formState)` action validated against the fact's JSON Schema covers "spent 1200 on dog food" or "gave the meds". The 5 or 6 primitives from the open questions become the OpenUI component catalog; the agent configures them. Agent-written handlers, when needed, run in QuickJS as already planned.
- Data binding: OpenUI `Query()` refetches only when its args change or on `@Run`, so a fact written by the server agent does not reach the screen by itself. Proposal: the app manifest declares named queries, the host owns the `watch`, and results are pushed into the program (as `$` keys in `OpenUIState`, or as statements via `mergeStatements`). Unverified; fallback is components that subscribe to their own data. A2UI's model (components bound to paths in a data model, host sends `updateDataModel`) is the reference for this.
- Tools in OpenUI are static (KSP builds the spec from Kotlin classes at build time). Keep tools generic (`sql_select`, `insert_fact`) and pass the current fact schemas in the prompt as text.

### Blockers and risks

- KMP: `openui-lang` is built with `kotlin("jvm")` and `openui-compose` is an Android library. Neither runs on iOS under Compose Multiplatform. Options: fork and port to KMP (the parser is stdlib-only, so feasible but real work), use the SwiftUI runtime on iOS, or start Android-only. Current direction: a native Swift iOS app (see above).
- `openui-compose` declares `minSdk 26`, compileSdk 37, tested with Kotlin 2.4.21 and AGP 9.5.3.
- OpenUI Lang props are positional: new props go at the end only.
- Thesys is a startup; the "open standard" label is self-declared. Google's A2UI (1.0 on 2026-11-11, Compose renderer still 0.9.1) is the main alternative. OpenUI ships an experimental `@openuidev/a2ui` profile (A2UI envelope with OpenUI Lang statements inside), React-only for now.

## Data model ideas

**On hold.** Spaces, membership and sharing were dropped from the architecture until sharing is designed. The rest still applies to any log with views.

- **Superseded.** No own sync engine for now. We stay on PowerSync and design around its limits.
- **Superseded.** Multi-user sharing is a goal, which rules out one SQLite database per user on the server (Turso/libSQL). One shared Postgres with partial sync stays.

### Spaces (on hold)

- Facts belong to a space, not a user: `facts(id, space_id, author_id, type, data, created_at)`. Every user has a personal space; a shared space is created explicitly (a dog two people look after). Sharing is space membership.
- Sync Streams handle this with subqueries: `SELECT * FROM facts WHERE space_id IN (SELECT space_id FROM memberships WHERE user_id = auth.user_id())`. A subscription parameter picks which space or app to load; the subquery stays as the authorization check.
- A fact lives in exactly one space. "Sharing old entries" means writing new facts into the shared space that point at the originals. App definitions are rows in a space too, so a shared tracker comes for free.
- RLS moves from "by user" to "by space membership"; the agent's SQL role gets the same limits.
- Partial sync per app: subscribe to a stream with a parameter when the app opens (`ttl`, `priority`), unsubscribe when it closes. Streams are predefined, so put slicing keys into the data (`space_id`, a `partition` column) instead of sending ad-hoc `WHERE` clauses. `now()` is not allowed in stream parameters; time windows need precomputed flags or time buckets. Each distinct filter value is a bucket, and buckets per user are capped.

### Log and views

- Immutable events never conflict at the sync layer, so per-document conflict limits of any sync engine stop mattering. Conflict resolution lives in the projection.
- For mutable entities (plan, settings), use a small fixed set of commutative, idempotent ops: `set`/`unset` with last-write-wins by HLC, `delete` (tombstone), `inc`, optionally `add`/`remove`. Our code applies them; users and the agent only declare collections and fields.
- User-written SQL is read-only: `SELECT`, `WHERE`, `JOIN`, `GROUP BY`, aggregates, `ORDER BY`, `LIMIT`.
- Snapshots plus tail: the server periodically publishes a projection snapshot per collection (for example as a SQLite file). Clients apply events after it. The cutoff is a server-assigned `server_seq` (ingest order), not HLC: a device that was offline for a week sends old-HLC events after the snapshot, and an HLC cutoff would drop them. Idempotent ops make re-applying an event already in the snapshot harmless.
- Open: do any apps need order-dependent logic ("book if the slot is free")? That needs a central decision on the server.

### Agent-made tables

The agent creates a table without changing the database schema:

1. It writes a type (the JSON Schema of one entry) and a description of the table built from it, both as records.
2. Every device that receives them builds the same table or view in its SQLite.
3. Reads use ordinary SQL over real columns, with joins and aggregates.
4. `INSERT INTO <table>` goes through an `INSTEAD OF` trigger that turns it into a new record, so the log stays the only truth. `UPDATE` and `DELETE` become new records too.

Open: who writes the table description. Free SQL from the agent is more powerful, but a trigger written by someone else's agent could copy your private records out once anything is shared. A declarative description (key, mode `log` / `latest` / `counter`) from which we generate the SQL closes that hole and keeps the ops order-independent. Leaning declarative, with free SQL for reading only.

### SQLite consistency

- Same SQL needs the same SQLite. Android's system SQLite depends on API level (window functions need 3.25, `UPSERT` 3.24). The PowerSync Kotlin SDK `core` module links its own fixed SQLite bundle for Android, iOS and JVM; check its version.
- Validate app SQL at publish time, not at run time: before an app definition syncs, `prepare`/`EXPLAIN` its queries on a real SQLite replica (for example the PowerSync Rust SDK headless client). Same engine means "runs on the server replica" implies "runs on the client".
- On device: app queries run on a separate connection with `PRAGMA query_only` and a progress-handler timeout; projections write only to their own tables. `sqlite3_set_authorizer` is the hook for policies like no `ATTACH` or `load_extension` (not checked whether the Kotlin drivers expose it).
- Clients update at different times, so engine versions will drift. Put a minimum engine version into each app definition; an old client shows "update the app" instead of failing.
- SQLDelight has per-version SQLite dialects (3.18 to 3.45), but only at compile time. sqlglot or sqlparser-rs can enforce policies on the server; they check syntax, not version features.
- The dialect split remains: the agent's harness writes Postgres SQL, apps run SQLite SQL. Tell the agent which dialect app queries use.
- Agent messages are facts like everything else (append-only, same table and format). Tokens still go through SSE only; large tool outputs and files are attachments referenced from the fact; sync messages per conversation through a stream parameter.

### Risks once sharing exists

- Cross-user prompt injection: facts written by another member are untrusted text for your agent. Grants (`SELECT` and `INSERT` only) limit the damage; pass the author of each fact to the agent explicitly.
- Revocation: PowerSync stops syncing a space to a removed member, but data already downloaded cannot be taken back. Say so in the product.

## Chat inside apps

Proposal.

- Chat is a catalog component, `Chat(scope)`, that any app can place in a slot. The agent in it gets the app's context: its queries, the current screen and form state.
- Messages stay facts in the same log, tagged with the app. The main chat sees app conversations; an in-app chat is a filtered view of the same log.
- The agent can change a live app screen by sending statement patches (`mergeStatements` replaces statements by name; re-parsing keeps the user's state). Rules: every agent change to a screen is a fact (history, attribution, one-step undo); the agent never silently changes what the user already sees; it waits while the user is editing a component; it edits slot contents only, never the app shell or the chat.

## Handlers without our own language

Proposal. Our own handler language would be the hardest part to build, so do not build one. Three layers, none of them a new language:

1. OpenUI action plans for simple handlers. OpenUI already has expressions, `$variables`, step sequences and `Mutation` (a failing mutation halts the plan). "Validate form, write fact, reset" is `Action([@Run(Mutation("insert_fact", {...})), @Reset(...)])` with one generic `insert_fact` tool.
2. SQL for writes derived from data: a parameterized `INSERT INTO facts (...) SELECT ... WHERE ...`, restricted by the authorizer to inserts into `facts`.
3. An existing embeddable language for rare complex logic: Starlark (`starlark-rust`, deterministic, Python-like, embeds in the Rust core) or QuickJS (already planned, models know JS best, weaker determinism). CEL for pure conditions and validation.

Do not start layer 3 until a concrete app needs more than layers 1 and 2. This ties to the open question about 5 or 6 configurable primitives.

## Voice mode and the command registry

**Updated 2026-12-21.** See [voice in the current view](voice.md), [provider research and costs](voice-research.md) and [two experiments](../experiments/voice/README.md). The original idea below remains for context. The current direction uses an on-demand session and a single Meissa tool, `code`. The registry describes actions to the agent and binds them to the SDK. Visibility, authorization and automation are independent. The always-on listener and separate model tools per action are superseded.

Idea for later: a voice mode where the user drives the agent by voice, with shortcuts (a fixed phrase, a clap) and an always-on listener. The handler architecture makes it possible to give the agent more capabilities than the UI exposes while keeping everything accounted for.

- A button is only one binding to a command. Voice, gestures, widgets, notification actions and Siri are other bindings to the same commands, through the same handler, effects and facts.
- A command registry is the single source: name, argument JSON Schema, description, access level (`ui`, `agent_only`, `confirm`). It generates OpenUI action bindings, tools for the voice agent, and App Intents (iOS) / App Actions (Android).
- Every invocation is a fact `command(name, args, source: ui|voice|agent|gesture, actor)` followed by its effect facts. Undo is a new fact.
- Relative commands ("show more") resolve against a focus the host tracks (screen, selected component, visible range).
- Fixed shortcuts are matched deterministically on device without an LLM; the LLM handles only free speech. Bindings are facts too.
- Destructive voice commands need the `confirm` level.
- Platform limits, not architecture, decide feasibility: an always-on mic needs a microphone foreground service on Android and an audio session on iOS, plus on-device wake-word or clap detection that costs battery. Prototype before planning.

Do now, because it is cheap: route every UI action through a named `Dispatch(name, args)` command described in one registry with an argument schema. Voice and OS integrations then plug in later as new bindings.

## Agent harness

**Superseded** by the single `code` tool (see Intent). The reasoning still holds: one general tool, a short prompt, a context the model manages itself.

- Follow the Freehand result (Microsoft, arXiv 2612.02442): one general tool, a short prompt, a context the model manages itself. Preset tools and workflows held frontier models back there.
- The agent gets one tool, `sql`, and a short prompt describing the database: the `facts` table, that it is append-only, and that fact schemas and mini-apps are stored as rows too.
- No views, no query parser, no per-type tools. The model reads schemas, history and summaries by querying for them, which fits "a log, not a diary": we don't preload history into the prompt.
- Safety lives in Postgres: the agent role has `SELECT` and `INSERT` on `facts` and nothing else, so append-only is enforced by grants. RLS by user (with `WITH CHECK` on inserts), a role that is not the table owner and has no `BYPASSRLS`, `statement_timeout`, capped result size.
- Mini-apps are a delivery format: an easier way for the model to show or save something for the user. The model writes them like any other row; no compiler pipeline up front.
- Device: the database only holds the user's own data. Hand-built mini-apps run SQL directly; PowerSync Kotlin `watch` finds dependencies via `EXPLAIN` root pages (checked in `InternalDatabaseImpl.kt`, default throttle 30 ms).
- Risks: Freehand's gains were measured on frontier models and its benchmark accounting is disputed; the paper reports that preset workflows help weaker models, which matters for bring-your-own-key users on cheap models. Fact data is not schema-validated on insert unless we add a check later.

## The first mini-app plan

See the [current proposal for mini-app actions and external agents](mini-app-cli.md) for the SDK and CLI design.

**Superseded** by OpenUI and the Machine. Kept for the ideas on versioning, signing and sandboxing.

### Runtime and pipeline

- Mini-app MVP runtime: WebView host (compose-webview-multiplatform with a JS bridge).
  - Bundles are downloaded and served locally (WebViewAssetLoader / WKURLSchemeHandler) for offline use.
  - Network inside the WebView is blocked (CSP `connect-src 'none'` plus request interception).
  - The bridge enforces per-app read/write ACL by fact type.
- Host SDK exposed to JS (the future host API): `db.query`, `db.watch`, `db.insert`; `backend.call` (private transport only); `notify`.
- Backend calls are typed: a shared Zod contract per app (client + server + shared). A typed proxy sits over the bridge, with runtime validation on both ends. tRPC/oRPC with a custom link is an option later.
- Compilation happens on the backend: `tsc` + `esbuild`. Bundles are immutable, content-hashed and signed. The client verifies the signature and still validates and limits at runtime. Source maps let device errors map back to source for the agent.
- Mini-apps follow MVI from day one: `defineApp({ state, handlers: { onX(state, args) }, view })`. Pure handlers return new state plus effects. Handlers are referenced by name only, with no closures, so later runtime migration is mechanical.
- Versioning (minimal):
  - The client reports a capability profile (IR/format version, supported components/effects); the server compiles against it.
  - Plugin bundles are immutable; a switch happens at a safe point.
  - Handlers targeted by pending effects are public API and cannot be removed without a shim.
  - Reducer state is ephemeral and reset on update.
  - Contract changes are additive; breaking changes become new methods.
- Agent loop (server): the agent writes the client, server and contract, then runs typecheck, tests on mocks, a text preview of the view tree and state, and deploy. Device runtime errors are fed back to the agent.

### Evolution path

1. WebView mini-apps (now).
2. The same `defineApp` running in QuickJS (Zipline-like), with `view` returning a component tree rendered natively by Compose. Enables widgets and notification actions.
3. Own declarative DSL compiled on the backend to IR and interpreted in Kotlin, only for extension "slots" in hot paths of native screens (message rendering, panel above an input). Bounded, non-Turing-complete, synchronous evaluation in composition, statically analyzable. Reference: Telegram's Loom (macOS, open source).

### Delivery stages

0. Paper check: express 2 or 3 apps as `defineApp` + contract + facts.
1. Data foundation: Postgres + PowerSync + `facts`, syncing across 2 devices offline.
2. WebView runtime MVP with one hand-written app used daily. Main stop/go point.
3. Backend handlers + typed contract + build/manifest/signing pipeline, so app updates ship without a host release.
4. Agent generation loop.
5. Cross-app data, local triggers, chat-to-facts capture. The core differentiator; may come before 4.
6. Native render via QuickJS.
7. DSL for slots, only if needed.

### Rust core boundary

- Why Rust: the local-first logic has to run on device and on the server, and the planned DSL compiler (AST, IR, static checks) fits Rust well. The same compiler built to WASM gives a browser playground for pack authors. The mini-app runtime can later embed QuickJS in the core (`rquickjs`) for both platforms at once. PowerSync's SQLite core is also Rust.
- Costs accepted: three languages for a solo developer, a thinner LLM SDK story than TS (call the HTTP API directly), and slower iteration on the first bot.
- Open boundary: hot-path UI slots must evaluate synchronously inside composition, and a per-node FFI call from Compose is risky. Likely split: compile and validate in Rust, ship compact IR to the device, and either interpret it with a small Kotlin interpreter or have the core return a whole view tree per evaluation. Decide before stage 7.

## Alternatives considered

- Couchbase Lite + Sync Gateway: native, schemaless JSON, SQL++ strings at run time, live queries as `Flow`, channels for dynamic partial sync. Fresh (4.1.3, November 2026). Rejected for our model: SQL++ on mobile is `SELECT`-only, so projections cannot be materialized; part of the core is under BSL 1.1.
- InstantDB: schemaless, queries are JSON, reactive. No native Kotlin or Swift SDK; WebView only.
- Turso/libSQL per user: one SQL dialect everywhere, but per-user databases fight multi-user sharing.
- Automerge: right tool for mutable shared documents (a plan edited by user and agent), overkill for an append-only log.
- Per-device logs (Hypercore/Autobase): no conflicts by construction, sync is file replication; partial sync and iOS background sync are manual, and Autobase is JS.
- Datalog/EAV (CozoDB): matches "facts" semantically, but models write Datalog worse than SQL and CozoDB has had no commits since December 2024.
- UI: DivKit (mature server-driven UI for Android, iOS and web, verbose JSON for a model to write); Remote Compose (AndroidX, `1.0.0-alpha26`, interesting for home-screen widgets); MCP Apps (HTML in an iframe, the cross-host standard, WebView on mobile).
- Own sync engine with dynamic tables: rejected at first, **reversed 2026-12-25**. Most of the reasons came from several writers. Now Machine is the only writer and Remotes send commands. Schema changes with offline Remotes and types at the JSON boundary remain our problem. The original reasons: it breaks on non-additive schema changes with offline writers, conflict metadata for dynamic columns, types at the JSON boundary (int64 above 2^53, dates, decimals, blobs), compile-time ORMs (Room, SQLDelight) and static OpenUI tool specs.
- PowerSync, looked at again on 2026-12-25. Its streams are fixed in advance, while the agent creates tables at any time. With encrypted rows it would only move data through one generic stream, and it always needs Postgres and its own service between the devices. It would still offer reading while Machine sleeps and a copy in the cloud.
- [Corrosion](https://github.com/superfly/corrosion): Rust, SQLite, query subscriptions that resume after a break. The closest match to our protocol, but its subscriptions are tied to its internals. Useful to read. [Replicache](https://doc.replicache.dev/concepts/how-it-works) has the same handling of unsent commands.
