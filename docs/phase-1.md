# Phase 1: threads and a home built from blocks

The first slice of Meissa. What it is, what has been decided, what is being tried, and what nobody has discussed yet. The spec is in [priorities.md](priorities.md), section "First slice". Decided rules live in [architecture.md](architecture.md). This page tracks the phase.

Every item says who decided it. "Nash" means a decision Nash made. "Proposal" means an idea from the agent that Nash has not confirmed.

## Goal

Meissa as the one AI app you live in. The Android home screen shows blocks the user builds with the agent ("what to do now", "unfinished work") instead of a chat list. Threads are answered by the agent on the user's own Machine, over a direct connection, with the user's own subscription. Agent-written code runs only after the user approves it on the phone.

See the [first local Machine milestone](machine.md) for the C4 design and acceptance demo. It explores direct provider access before the phone connection and Android.

## Done

- **Machine text segments** (2026-12-21). OpenAI and Claude Code implement one segment interface. The [provider suite](../machine/provider-tests/README.md) retains the direct tests. The [CLI](../cli/README.md) uses persistent dialogs.

- **Repo layout** (Nash, 2026-12-20). `contracts/`, `core/`, `machine/`, `remote/android/`, `experiments/`, `docs/`.
- **PowerSync experiment closed** (Nash, 2026-12-20). It met its targets on desktop. The plan was dropped on 2026-12-25. The code is in git history at `9c54ae3`, the Supabase and PowerSync config at `8bab945`. Shared projects may need a server again.
- **Query sync spike** (2026-12-25). Machine and Remotes exchange rows and commands over a local socket, offline work included. Details in [experiments/query-sync](../experiments/query-sync/README.md).
- **One tool through ACP** (experiment, 2026-12-20). Claude Code and Codex, driven through ACP on the user's own subscription, ran zero tools other than `code` in 120 task runs. Details in [experiments/acp-one-tool](../experiments/acp-one-tool/README.md).

## Decided

All by Nash, written into architecture.

2026-12-26:

- Iroh for the direct connection. Not tried yet.
- One [YAML schema](../schema/README.md) for tables and events. Rust is generated from it, and later the other clients.
- One [MeissaClient](../remote/client/README.md) for every Remote. Its `storage` shows data, its `actor` asks for changes. It hides the holes and the connection, and mini-apps will get raw access. In Rust on Android as well, if the Kotlin API turns out well.

2026-12-25:

- No data server. Machine and Remote connect directly. This replaces `POST /append`, `owner_id` from a token, presence records and "only the log syncs", all decided on 2026-12-20.
- Rows go down and commands go up. A Remote subscribes to queries and shows its own commands before Machine confirms them.
- A message written while Machine sleeps may wait until the user opens the app again.
- Long dialogs load in parts, and the Remote tracks the holes.

2026-12-20:

- A finished run ends with the full answer text in one record.
- The agent runs on the user's own subscription through the official, unmodified `claude` and `codex` binaries, the way BB and T3 Code do.

## Being tried

- **ACP as the Machine's interface to agents** (Nash chose to try it). The Machine is an ACP client. Claude comes in through `claude-agent-acp` with `CLAUDE_CODE_EXECUTABLE` pointing at the user's `claude`. Codex comes in through `codex-acp` with `CODEX_PATH` pointing at the user's `codex`. `code` is an MCP server the Machine hands to every session.
- **Keeping the agent to one tool** (Nash's idea: hooks plus an explicit rule). The experiment backs layering it: built-in tools off where the adapter allows it, a PreToolUse hook that denies everything except `code`, the rule in the system prompt, and the Machine rejecting every permission request not for `code`. Codex with its built-in tools on used `code` in only 11 of 20 tasks, so its tools stay off. Codex can never be cut to one tool: its models are `code_mode_only`, so the model always sees Codex's own sandboxed `exec` plus subagent tools, and our `code` is called from inside `exec`. The hook denies the rest.

## Proposals, not decided

- **Pairing.** The phone scans a QR code shown by Machine, and the two remember each other's keys. No account. Details in [priorities](priorities.md#pairing).
- **Our own relay** for Iroh.
- **Interrupted runs.** If the phone loses the connection, the run continues on Machine and the phone catches up later.
- **Approval waits inside `code`.** The `code` MCP server checks the code, asks the phone for approval and only then answers the tool call. The agent just sees a slow tool call. Open: MCP tool timeouts in each agent (Codex has a per-server `tool_timeout_sec`; Claude Code reads `MCP_TOOL_TIMEOUT`), and what the agent should see if the user declines or never answers.
- **`code` runtime.** JavaScript in embedded QuickJS, where the only globals are our SDK (`db`, `records`, `http`, `bash`, `agent`). The SDK is then the complete list of effects, which makes the dry run, the trace and the runtime monitor from research possible without an OS sandbox.
- **Check and approval, minimal version.** The code declares its access in a header (hosts, paths, record types it writes, agent sessions). The phone shows a summary built from that declaration, not written by a model. A runtime monitor stops the first SDK call outside it. An `approval` record pins `sha256(code + trigger + access)`. Only `bash` calls get a second-model review.
- **Read-only calls without approval.** If every agent turn that reads the database needs a tap on the phone, the chat is unusable. Allow read-only `db` queries and writes to the agent's own thread from day one, and keep everything else strict.
- **Sharper "done".** 14 days in a row in which every new question to an AI starts in Meissa, with exceptions logged; a thread opened from a home block at least once a day; at least three agent-written functions running on a trigger; no code ever run without approval.

## Order of work (proposal)

1. The row and command protocol in Machine, first over the local socket. Rows work in the terminal since 2026-12-26. The terminal saves nothing on disk (Nash). Saving rows and commands comes with the first Remote on another device.
2. The same protocol to a phone over a direct connection, with pairing.
3. Android: thread list, a thread, sending, the answer growing, offline, holes.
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
- Erasure and compaction of the journal. Deferred until after the slice.
- Backup of Machine's data.
- Push notifications: who sends them and what they contain.
- Records the home blocks read and write, and how the phone renders a list block.
- Node on the user's computer as a Machine dependency for the ACP adapters.
- Multi-step `code` work: the experiment never ran code, so behavior after real results is unknown.
- Prompt injection from data the agent reads (imports, web pages).
