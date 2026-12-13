# Meissa product brief

## Decisions since the original brief (2026-12-08)

- Codename: Meissa.
- Direction: my tool first, product if it earns it. Built in public with the community.
- Fully open source. Possible later monetization through a hosted deploy. License to be chosen before the first outside contribution.
- English-first community.
- First public artifact: an idea post, "Your assistant should keep a log, not a diary."
- Memory exists, but as a derived view. Repeatable things live in the facts database. Summaries are generated from many facts at a point in time instead of persistently editing one memory note, which is more concrete and more accurate.
- First audience is builders, so bring-your-own-key and self-hosting are acceptable. Payment validation is deferred.

### Stack: Rust core

- **Rust** for the shared core (facts log, schema validation, rules, projections), the server and the Telegram bot (one self-hostable binary), and the future DSL compiler.
- **Kotlin Multiplatform + Compose** for the client. It reaches the core through UniFFI bindings, so rules and nudges run on device offline.
- **TypeScript** only as the mini-app SDK while mini-apps run in WebView.
- **Fact schemas** use JSON Schema as the canonical format; Rust, Kotlin and TS types are generated from it. No single language owns the schemas.
- Why Rust: the local-first logic has to run on device and on the server, and the planned DSL compiler (AST, IR, static checks) fits Rust well. The same compiler built to WASM gives a browser playground for pack authors. The mini-app runtime can later embed QuickJS in the core (`rquickjs`) for both platforms at once. PowerSync's SQLite core is also Rust.
- Costs accepted: three languages for a solo developer, a thinner LLM SDK story than TS (call the HTTP API directly), and slower iteration on the first bot.
- Open boundary: hot-path UI slots must evaluate synchronously inside composition, and a per-node FFI call from Compose is risky. Likely split: compile and validate in Rust, ship compact IR to the device, and either interpret it with a small Kotlin interpreter or have the core return a whole view tree per evaluation. Decide before stage 7.

### Sync and chat streaming (2026-12-08)

- **PowerSync** carries all durable state: facts, chat messages, run status. Self-hosted PowerSync Service Open Edition (Apache-2.0) replicates from Postgres.
- **SSE** from our server carries live LLM tokens. Tokens never go through sync: rewriting a row per delta grows payloads quadratically and multiplies WAL and bucket operations.
- Mobile uses the **PowerSync Kotlin SDK**, which owns the device SQLite. The Rust core on device therefore has no IO: Kotlin passes facts in and gets projections, rules and nudges back through UniFFI.
- The server writes Postgres directly. It needs no PowerSync SDK; the PowerSync Rust SDK (beta since 2026-09-29, v0.1.0) is a client SDK, useful for desktop, CLI and a headless benchmark client.
- Chat turn flow:
  1. Client inserts the user message locally; a watch query shows it instantly, offline too.
  2. The upload queue calls our write endpoint, which stores the message and creates a `run` row with a pre-assigned assistant message id. A unique constraint on the user message id makes upload retries safe.
  3. The `run` row (`streaming` / `done` / `failed`) syncs down. Any device seeing `streaming` attaches to `GET /runs/{id}/stream`.
  4. The server buffers deltas per run and supports resume via `Last-Event-ID`.
  5. On finish, one transaction writes the final assistant message, the extracted facts and `run.status = done`.
  6. The UI renders the synced row when it exists, else the stream buffer. Same id, so no duplicate or flicker; keep the buffer until the row lands.
- Invariant: the stream is a preview, the log is the truth. If the stream dies, the answer still arrives through sync.
- Fast user edits: every local op lands in the upload queue; the write endpoint applies the latest version instead of replaying each keystroke.
- Open: end-to-end PowerSync latency has no official figure. Measure write-to-visible p50/p95 before relying on it.

### Agent harness: one SQL tool (2026-12-09)

- Follow the Freehand result (Microsoft, arXiv 2612.02442): one general tool, a short prompt, a context the model manages itself. Preset tools and workflows held frontier models back there.
- The agent gets one tool, `sql`, and a short prompt describing the database: the `facts` table, that it is append-only, and that fact schemas and mini-apps are stored as rows too.
- No views, no query parser, no per-type tools. The model reads schemas, history and summaries by querying for them, which fits "a log, not a diary": we don't preload history into the prompt.
- Safety lives in Postgres: the agent role has `SELECT` and `INSERT` on `facts` and nothing else, so append-only is enforced by grants. RLS by user (with `WITH CHECK` on inserts), a role that is not the table owner and has no `BYPASSRLS`, `statement_timeout`, capped result size.
- Mini-apps are a delivery format: an easier way for the model to show or save something for the user. The model writes them like any other row; no compiler pipeline up front.
- Device: the database only holds the user's own data. Hand-built mini-apps run SQL directly; PowerSync Kotlin `watch` finds dependencies via `EXPLAIN` root pages (checked in `InternalDatabaseImpl.kt`, default throttle 30 ms).
- Risks: Freehand's gains were measured on frontier models and its benchmark accounting is disputed; the paper reports that preset workflows help weaker models, which matters for bring-your-own-key users on cheap models. Fact data is not schema-validated on insert unless we add a check later.

## Original brief

### Owner
Solo Android/Kotlin Multiplatform developer. Side project, early stage. Validate demand before building heavy infrastructure.

### Vision and positioning
A consumer mobile assistant that helps people reach concrete goals. It is proactive: it compares real progress (logged data) against a structured plan and nudges the user. It does not rely on chat memory.

- The user mostly talks to it in chat: "spent 1200 on dog food", "gave the meds", "slept badly".
- Messages become typed facts in a local-first store.
- Mini-apps (trackers, checklists, plans, charts, budgets) are views over those facts.

Differentiators against generic AI coaches and ChatGPT-style assistants:
1. Persistent tools built around the user's goal: offline, native, can be home-screen widgets.
2. One shared data store across all mini-apps, so cross-app views and insights are possible.
3. Proactivity grounded in measured facts rather than conversation memory.

The user never "extends" anything manually. The assistant proposes tools when patterns appear ("you log expenses often, set up a budget?").

### Product unit: the "pack"
A pack is a vertical bundle:
- agent persona;
- structured plan (stages, milestones, metrics bound to fact types);
- 2 to 4 hand-built, preinstalled mini-apps;
- fact schemas;
- proactivity rules, e.g. "metric lags milestone, propose adjustment", "3 days without entries, remind".

The agent configures packs and may generate small custom additions. The core of each pack is hand-made and tested for stability.

Planned order:
1. Dogs / multi-pet care (first, validation-oriented). Per-dog facts, meds schedule, food stock forecast, weight trend, per-dog expenses. Not a vet: escalates any symptom to a vet.
2. Financial goal. Save X by a date, with debt payoff as a mode. Reuses expense facts from other packs.
3. Relocation, one country corridor only.
4. Deal-based side business (reselling, car import).

Avoid health/medical (App Store guideline 1.4.1, liability), running/gym (sensor-driven, strong incumbents) and weddings.

### Architecture decisions
- Client: Kotlin Multiplatform (Android + iOS), Compose.
- Data: PowerSync (SQLite on device, Postgres on server). A single generic append-only table `facts(id, app, type, data JSON, created_at)`, so the client schema never changes. Typed access comes through `defineFact(type, zodSchema)`. Schema evolution is additive only, like protobuf rules: renames become new fact types plus projections.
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

### Validation plan (before the native app)
- Telegram bot writing into the same Postgres `facts` table (reusable as stage 1). Concierge-style test: chat, facts, daily nudge, weekly summary.
- Metrics: logging retention at week 3 (about half of users still logging); nudge reactions (did it / dismissed / annoying); real payment after about 3 weeks.
- First step: the founder uses the dogs bot personally for 2 weeks, then 5 to 10 dog owners from breed clubs try it.

### Known risks
- Crowded positioning: AI goal coaches at about $5 to $13/month, ChatGPT Pulse, Telegram's agent with Loom.
- Manual data entry fatigue, the main product risk.
- Willingness to pay for pet tracking is unproven.
- LLM token costs per user.
- Proactive nudges annoy when wrong.
- App Store rules on downloaded code: interpreted, sandboxed code is acceptable; native executables are not.

### Open questions
- Can 5 or 6 primitives (tracker, checklist, milestone plan, journal, chart, budget) configured by the agent cover most goals, making code generation a second step?
- Does a goal plus pace nudges keep people logging longer than plain tracking?
- Which pack people will actually pay for.
