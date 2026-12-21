# Phase 1: threads and a home built from blocks

The first slice of Meissa. What it is, what has been decided, what is being tried, and what nobody has discussed yet. The spec is in [priorities.md](priorities.md), section "First slice". Decided rules live in [architecture.md](architecture.md). This page tracks the phase.

Every item says who decided it. "Nash" means a decision Nash made. "Proposal" means an idea from the agent that Nash has not confirmed.

## Goal

Meissa as the one AI app you live in. The Android home screen shows blocks the user builds with the agent ("what to do now", "unfinished work") instead of a chat list. Threads are answered by the agent on the user's own Machine, through sync, with the user's own subscription. Agent-written code runs only after the user approves it on the phone.

See the [first local Machine milestone](machine.md) for the C4 design and acceptance demo. It explores direct provider access before sync and Android.

## Done

- **Machine text segments** (2026-12-21). The [experimental CLI](../experiments/agent-session/README.md) uses one segment interface for direct OpenAI and local Claude Code. Both passed the [transport experiment](../experiments/agent-session/README.md). Events are in memory. Tools and database recovery remain open.

- **Repo layout** (Nash, 2026-12-20). `contracts/`, `core/`, `machine/`, `server/` (with `supabase/` and `powersync/`), `remote/android/`, `experiments/`, `docs/`.
- **Sync experiment closed** (Nash, 2026-12-20). PowerSync with Rust and Kotlin clients met its targets on desktop. The code, its table and its sync stream were removed. The result is in architecture, experiment 1, and the code is in git history at `9c54ae3`. `meissa-dev` now has no tables and its PowerSync instance has an empty sync config.
- **One tool through ACP** (experiment, 2026-12-20). Claude Code and Codex, driven through ACP on the user's own subscription, ran zero tools other than `code` in 120 task runs. Details in [experiments/acp-one-tool](../experiments/acp-one-tool/README.md).

## Decided

All by Nash on 2026-12-20, written into architecture:

- Writing to the Server is one method, `POST /append`.
- A finished run ends with one `answer` record with the full text, then `run_finished`. Chunks can be compacted away later.
- `owner_id` is the sync key. The Server sets `owner_id`, `actor_kind` and `actor_id` from the token, never from the client. Each actor kind has an explicit list of record types, with no wildcards. Run records in a dialog come only from the Machine that owns it.
- Machine presence is `machine_online` and `machine_offline` records written by the Server from a WebSocket the Machine keeps open. No heartbeat records, no timer on the phone, no mutable synced table. An interrupted run is computed from the log by `server_seq`.
- Only the log syncs. The Server's own state (Machine public keys) stays in its tables.
- The agent runs on the user's own subscription through the official, unmodified `claude` and `codex` binaries, the way BB and T3 Code do.

## Being tried

- **ACP as the Machine's interface to agents** (Nash chose to try it). The Machine is an ACP client. Claude comes in through `claude-agent-acp` with `CLAUDE_CODE_EXECUTABLE` pointing at the user's `claude`. Codex comes in through `codex-acp` with `CODEX_PATH` pointing at the user's `codex`. `code` is an MCP server the Machine hands to every session.
- **Keeping the agent to one tool** (Nash's idea: hooks plus an explicit rule). The experiment backs layering it: built-in tools off where the adapter allows it, a PreToolUse hook that denies everything except `code`, the rule in the system prompt, and the Machine rejecting every permission request not for `code`. Codex with its built-in tools on used `code` in only 11 of 20 tasks, so its tools stay off. Codex can never be cut to one tool: its models are `code_mode_only`, so the model always sees Codex's own sandboxed `exec` plus subagent tools, and our `code` is called from inside `exec`. The hook denies the rest.

## Proposals, not decided

- **Auth and pairing.** The phone signs in through Supabase Auth and trades its session for a one-hour sync token at `POST /token`. A Machine pairs by showing a QR code with an Ed25519 public key; the phone confirms it, and the Machine then gets tokens by signing a challenge. The same QR step can later carry the encryption key. Details in priorities, "Auth and pairing".
- **Run records.** `run_started` names the last message it answers (`answers_up_to`). The phone writes `run_cancel`, the Machine answers with `run_cancelled`. If the Machine loses its connection mid-run, it stops and writes `run_failed {reason: interrupted}` after it reconnects.
- **Approval waits inside `code`.** The `code` MCP server checks the code, asks the phone for approval and only then answers the tool call. The agent just sees a slow tool call. Open: MCP tool timeouts in each agent (Codex has a per-server `tool_timeout_sec`; Claude Code reads `MCP_TOOL_TIMEOUT`), and what the agent should see if the user declines or never answers.
- **`code` runtime.** JavaScript in embedded QuickJS, where the only globals are our SDK (`db`, `records`, `http`, `bash`, `agent`). The SDK is then the complete list of effects, which makes the dry run, the trace and the runtime monitor from research possible without an OS sandbox.
- **Check and approval, minimal version.** The code declares its access in a header (hosts, paths, record types it writes, agent sessions). The phone shows a summary built from that declaration, not written by a model. A runtime monitor stops the first SDK call outside it. An `approval` record pins `sha256(code + trigger + access)`. Only `bash` calls get a second-model review.
- **Read-only calls without approval.** If every agent turn that reads the database needs a tap on the phone, the chat is unusable. Allow read-only `db` queries and writes to the agent's own thread from day one, and keep everything else strict.
- **Sharper "done".** 14 days in a row in which every new question to an AI starts in Meissa, with exceptions logged; a thread opened from a home block at least once a day; at least three agent-written functions running on a trigger; no code ever run without approval.

## Order of work (proposal)

1. `records` v2 migration in `server/`, `POST /append` and `POST /token` with actors.
2. Machine in Rust: local copy through PowerSync, ACP client, answers in a thread with text only, `answer_chunk`, `answer`, run records, WebSocket presence.
3. Android: thread list, a thread, sending, the answer growing, offline.
4. `code` runtime with the SDK, access declaration, monitor, trace.
5. Approval on the phone, pinned to the hash.
6. Functions with cron and new-record triggers, a daily budget for agent sessions.
7. The list block and the starter function "unfinished work".
8. `bash` with second-model review.

## Not discussed yet

- Glossary: the slice says "thread", the glossary says "Dialog". "Function", "block" and "approval" have no glossary entry.
- The "done" criterion (proposal above, no answer yet).
- Which `code` runtime and SDK (proposal above, no answer yet).
- The approval screen and the summary format on the phone.
- Approval timeouts, and what happens when the phone is offline while code waits.
- Budget numbers: agent sessions per day for functions.
- Erasure (`redact`) and compaction: one mechanism, a deletion that reaches every device. Deferred until after the slice.
- Encryption keys and the QR step.
- Records the home blocks read and write, and how the phone renders a list block.
- Node on the user's computer as a Machine dependency for the ACP adapters.
- Multi-step `code` work: the experiment never ran code, so behavior after real results is unknown.
- Prompt injection from data the agent reads (imports, web pages).
