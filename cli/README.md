# Meissa CLI

Build from the repository root with `cargo build --locked -p meissa`. Start `target/debug/meissa machine serve` in one terminal. Open `target/debug/meissa` in another. See [modes and JSON Lines](../docs/cli.md) for automation.

Use `meissa --local` to embed Machine in the terminal, or add `--oneshot` or `--keep-alive` after `--local`. This uses the [SDK](../machine/sdk/README.md) in process and takes the same database lock as the socket host. Only one owner can run at a time.

The socket host opens `~/.meissa/meissa.db` and listens on `~/.meissa/default.sock`. It does not import other databases. An earlier `machine.db` in the same directory is ignored. Launch it in a trusted working directory. Opening an existing database can resume pending requests and launch configured executables. Dialogs, summaries, imported context and instructions are plaintext. Live sends and summarization consume provider usage.

## Development builds

The workspace disables incremental compilation for development and tests. Backtraces retain file names and line numbers. Rebuilding a changed crate can take longer. To inspect local variables in a debugger, run `CARGO_PROFILE_DEV_DEBUG=2 cargo build --locked -p meissa` for that build.

These settings do not cap the size of `target/`. The standalone projects under `experiments/` have separate build directories. For a disposable experiment, set `CARGO_TARGET_DIR` to a dedicated scratch directory and remove it after the run.

## Local macOS signing

For a personal development checkout, run `scripts/macos/setup-signing` once, then rebuild with Cargo from the workspace. This opt-in [setup](../scripts/macos/setup-signing) creates a non-extractable code signing key named "Meissa Local Development" in the login keychain. It writes a gitignored Cargo configuration for this checkout. No root trust or distribution certificate is required.

The [linker wrapper](../scripts/macos/meissa-linker) signs the local Meissa executable with identifier `dev.meissa.local`. The generated configuration disables post-link stripping for the release binary because stripping replaces the signature. Only enable signing in a checkout whose code you trust. Do not distribute these builds.

On macOS 26, the OpenAI Keychain item recorded individual binary hashes even after "Always Allow". Setup therefore installs a separate, signed `.cargo/meissa-auth` in the checkout. When prompted, choose "Always Allow" for `meissa-auth` accessing `meissa.openai.codex`. Each account can prompt separately. The helper stays in place across Cargo builds and cleans.

When Machine needs a fresh access token, it checks the helper's signature and starts it with a private socket pair. The [helper](../machine/openai-auth/src/local.rs) checks the socket creator's macOS audit token against the Meissa identifier and local signing certificate before accessing Keychain. It handles explicit sign-in, sign-out and noninteractive access. Its private reply can include short-lived access, expiry and account identity. It has no listening port or token output on stdout. A failed check stops authentication. Builds without the local configuration continue to use Keychain directly.

For an existing signed development setup, run `scripts/macos/setup-signing --update-auth` once after upgrading. Older helpers reject the new request format before reading Keychain. Replacing the helper may require a fresh Keychain approval. Anyone who can sign code with this key can create a trusted Meissa build. Keep the key private.

## First conversation

At the prompt, enter one command per line:

```text
/profile personal claude
/agent writer personal Write short answers.
/agent reviewer personal Look for unsupported claims.
/new writer
Remember that I chose SQLite.
/switch reviewer
What did I choose?
/quit
```

Reconnect with `meissa`. Use `/list`, `/use DIALOG_ID` and `/history`. Plain text queues a message. `/cancel` targets the selected dialog's current generation. EOF and `/quit` disconnect this client. `/retry` rechecks uncertain delivery or unblocks failed setup. It never resends an in-flight batch with unknown delivery. Use `/help` for command syntax.

## Auth profiles

Use `/profile personal openai` and `/profile work openai` to register two independent ChatGPT logins. The spelling `/profile NAME codex` selects the same login method. Run `/sign-in personal` and finish the browser flow before starting `/sign-in work`. Meissa opens Zen and listens on loopback port 1455 for up to 15 minutes. Only explicit sign-in opens a browser. A sign-in for an existing login must match the saved user and workspace.

Meissa implements [Codex OAuth](../machine/openai-auth/src/lib.rs) with PKCE and identifies itself as `meissa`. It does not launch Codex or read its home directory. Each login has an immutable Keychain label. The legacy `/provider NAME openai [ACCOUNT]` and `ws` commands still select the default or a named label. Registrations for the same label share one profile. Existing agents and dialogs keep their bindings. Run `/sign-in NAME` once after upgrading from the Platform grant. The old `meissa.openai.direct` entries remain separate and are never sent to the Codex backend.

- `/profile NAME claude [EXECUTABLE [CLAUDE_HOME [ANTHROPIC_PROFILE]]]` sets the same configuration directory and optional Anthropic profile for authentication, inference and transcript recovery. Use trusted executables and single-token paths. Claude Code owns the credentials.
- `/profile NAME api-key WORK` reads `MEISSA_OPENAI_API_KEY_WORK` from Machine's environment. Only supply the suffix in the command. Signing out disables the profile locally. Remove or rotate the actual key at its source.
- `/list` shows status, known usage windows, reset times and the last successful check. `/refresh` requests all eligible profiles. `/refresh work` requests one. Checks run asynchronously and the reply shows the current snapshot. The terminal subscribes to changes and prints updated profiles automatically.
- `/rename-profile OLD NEW` preserves the ID and credentials. `/sign-out NAME` removes local ChatGPT credentials or calls Claude Code logout. `/delete-profile NAME` removes the profile and its aliases from active use while retaining credentials and dialog history. Sign out first if you also want to remove the login.
- `/set-profile AGENT PROFILE` changes the default for future segments and explicitly repairs missing bindings for that agent. Existing valid segments keep their original profile. Reusing a deleted name never repairs bindings automatically.

Machine checks every five minutes and at each reported reset time, even with no open dialog. Coincident checks share one operation. Failed checks preserve the previous snapshot. ChatGPT profiles use the same workspace for inference and [usage checks](../machine/orchestrator/src/auth/codex.rs). Machine reads `GET https://chatgpt.com/backend-api/wham/usage`. The main `rate_limit.allowed` flag controls sending. Percentages and additional feature windows are for display. API keys and Claude auth status do not supply usage windows here.

## Agent defaults and active segments

- `/model writer MODEL` and `/instructions writer TEXT` change the defaults for future segments. Use `default` for provider model selection or omit the instruction text to clear it.
- Select a dialog before using `/use-profile work`, `/segment-model MODEL` or `/segment-instructions TEXT`. These commands affect only its active segment. An active request or runnable queue must finish first. A stopped queue stays stopped until `/retry`.
- Changing the segment starts a fresh provider session on the next send. The selected provider receives prior user messages, answers, any summary and the current instructions. This can share history across accounts. No native response ID or Claude transcript crosses that boundary. Check model compatibility when changing providers.
- `/list` shows agent defaults and the active settings for each dialog. [Control requests](../docs/cli.md#control-requests) expose the same operations to JSON Lines clients.

## Sending messages

- All OpenAI inference uses [Responses WebSocket](../machine/openai/src/websocket/mod.rs) with `gpt-6.3-astra`. ChatGPT uses `wss://chatgpt.com/backend-api/codex/responses`. API keys use `wss://api.openai.com/v1/responses`. The driver never retries credentials on a different host. The Codex backend and OAuth flow can change independently of the public Platform API. Each OpenAI profile owns up to four connections. Idle connections expire after 60 seconds. The driver rebuilds message roles on a cold start. Native reasoning items are not persisted. Instructions are user text. Only an explicitly enabled [one-shot request](../docs/cli.md#one-shot-exec) can request local execution.
- Switching from a segment with answers asks its current provider for a summary. The next segment receives only this context plus its own instructions and new messages. A switch can therefore share sensitive information across profiles. The summary prompt cannot guarantee redaction. An empty segment passes the previous summary through without another call.

## How the CLI talks to Machine

The [host](src/host.rs) starts one [MachineOrchestrator](../machine/orchestrator/src/orchestrator.rs). Each terminal starts its own [interactive app](../remote/README.md). [PlainTerminal](src/terminal.rs) translates lines into intents and renders the resulting changes. An [SDK session](../machine/sdk/src/session.rs) handles requests and observes the shared `MachineStore`. Each client has an independent cursor.

| Input or output | Path |
| --- | --- |
| `/provider`, `/agent` | Register profiles or agents locally. |
| `/new`, plain text, `/switch`, `/cancel`, `/retry`, `/resume` | Append a durable command. The orchestrator projects the new journal records and selects effects. |
| Streaming text | Machine keeps the unfinished text in memory and sends each new piece once. A window that opens in the middle gets the text so far. |
| Final answer and feedback | The executor commits the outcome to SQLite. Machine sends the changed rows, and the CLI prints any missing answer suffix or notice. |
| `/list` | Print the dialogs, agents and profiles of the [client](../remote/client/README.md). |
| `/use` | Select a dialog and follow it in this window. The window prints only dialogs it has opened. |
| `/history` | Load the parts of the dialog that are missing here and print all of it. |
| `/quit` or EOF | Disconnect this client. Ctrl+C in the terminal also disconnects. Use `/cancel` to stop a generation. |

A local one-second tick checks provider deadlines in memory. When a pause expires, the CLI prints the updated profile. Ticks never enter the journal or the live text stream. See [dialog scheduling](../docs/dialog-scheduling.md) for cancellation races and restart behavior.

The terminal keeps the rows it has received in memory, and each window loads its own. Nothing is saved, because Machine has the original on the same computer. If Machine stops, the terminal stays open, refuses to send and connects again by itself.

## Failure handling

The [store](../machine/orchestrator/src/store/projections.rs) saves provider pauses, dialogs and messages with each journal write. Every launch reads pending work directly from these tables. [Policy](../machine/orchestrator/src/policy.rs) distinguishes provider-wide failures from dialog-specific failures. Queued messages stay in order during a pause. Aliases share a profile, its connection pool and its pauses. Already active requests can finish. There is no implicit switch to another account.

- A missing login or a usage limit stops new sends. A pending answer can finish. A reset triggers a check. A stopped dialog requires `/retry` even after the profile becomes available. Use `/resume NAME` to clear an indefinite refusal once you know the account is ready.
- Transient throttling with an explicit positive retry delay retains its timer. An unavailable provider or throttling without a delay needs manual resumption.
- Context overflow and unclassified errors block that dialog until `/retry`. A queued switch stays behind earlier messages. Manual intervention may be necessary if the current agent cannot summarize.
- Uncertain delivery retains the dispatch checkpoint. Restart and `/retry` only reconcile it. The orchestrator can recover Claude text transcripts but cannot prove delivery after a lost OpenAI response.
- OpenAI WebSocket and Claude Code emit [typed failures](../machine/dialog-segment/src/error.rs) on the segment stream. Queue policy consumes the event directly. The original [fixture suite](../experiments/provider-failures/README.md) is independent of this CLI.

## Verification

Run `cargo test --workspace --locked --offline` with cached dependencies and Claude Code on PATH. The [process tests](tests/processes.rs) use temporary homes and a loopback provider. They cover all modes, conflicting flags, socket ownership, interleaved answers, cancellation, agent switches and recovery after killing Machine. Tests that require live accounts or an external transcript stay opt-in in [provider-tests](../machine/provider-tests/README.md).
