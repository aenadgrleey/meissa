# Meissa CLI

Build from the repository root with `cargo build --locked -p meissa`. Start `target/debug/meissa --machine` in one terminal. Open `target/debug/meissa` in another. See [modes and JSON Lines](../docs/cli.md) for automation.

Machine opens `~/.meissa/machine.db` and listens on `~/.meissa/default.sock`. It does not import experimental databases automatically. Launch it in a trusted working directory. Opening an existing database can resume pending requests and launch configured executables. Dialogs, summaries, imported context and instructions are plaintext. Live sends and summarization consume provider usage.

## Local macOS signing

For a personal development checkout, run `scripts/macos/setup-signing` once, then rebuild with Cargo from the workspace. This opt-in [setup](../scripts/macos/setup-signing) creates a non-extractable code signing key named "Meissa Local Development" in the login keychain. It writes a gitignored Cargo configuration for this checkout. No root trust or distribution certificate is required.

The [linker wrapper](../scripts/macos/meissa-linker) signs the local Meissa executable with identifier `dev.meissa.local`. The generated configuration disables post-link stripping for the release binary because stripping replaces the signature. Only enable signing in a checkout whose code you trust. Do not distribute these builds.

On macOS 26, the OpenAI Keychain item recorded individual binary hashes even after "Always Allow". Setup therefore installs a separate, signed `.cargo/meissa-auth` in the checkout. When prompted, choose "Always Allow" for `meissa-auth` accessing `meissa.openai.codex`. Each account can prompt separately. The helper stays in place across Cargo builds and cleans.

When Machine needs a fresh access token, it checks the helper's signature and starts it with a private socket pair. The [helper](../machine/openai-auth/src/local.rs) checks the socket creator's macOS audit token against the Meissa identifier and local signing certificate before accessing Keychain. It handles explicit sign-in, sign-out and noninteractive access. Its private reply can include short-lived access, expiry and account identity. It has no listening port or token output on stdout. A failed check stops authentication. Builds without the local configuration continue to use Keychain directly.

For an existing signed development setup, run `scripts/macos/setup-signing --update-auth` once after upgrading. Older helpers reject the new request format before reading Keychain. Replacing the helper may require a fresh Keychain approval. Anyone who can sign code with this key can create a trusted Meissa build. Keep the key private.

## First conversation

At the prompt, enter one command per line:

```text
/provider personal claude
/agent writer personal Write short answers.
/agent reviewer personal Look for unsupported claims.
/new writer
Remember that I chose SQLite.
/switch reviewer
What did I choose?
/quit
```

Reconnect with `meissa`. Use `/list`, `/use DIALOG_ID` and `/history`. Plain text queues a message. `/cancel` targets the selected dialog's current generation. EOF and `/quit` disconnect this client. `/retry` rechecks uncertain delivery or unblocks failed setup. It never resends an in-flight batch with unknown delivery. Use `/help` for command syntax.

- `/provider NAME claude [EXECUTABLE [CLAUDE_HOME]]` uses the installed Claude Code by default. The home argument locates transcripts only. For a custom profile supply a trusted launcher that selects the same home. Paths must be single tokens. Claude resumes from a completed text transcript with its native ID and the saved cursor. Compaction, branches, external writers and tool records are unsupported.
- `/provider NAME openai [ACCOUNT]` selects the default or named Codex OAuth registration. The driver only reads existing credentials. The auth library exposes explicit sign-in and sign-out. Older Platform entries remain separate. All OpenAI inference uses [Responses WebSocket](../machine/openai/src/websocket/mod.rs) with `gpt-6.3-astra`. Each provider instance owns up to four connections. Idle connections expire after 60 seconds. The driver rebuilds message roles on a cold start. Native reasoning items are not persisted. Instructions are user text. Only an explicitly enabled [one-shot request](../docs/cli.md#one-shot-exec) can request local execution.
- Switching from a segment with answers asks its current provider for a summary. The next segment receives only this context plus its own instructions and new messages. A switch can therefore share sensitive information across provider instances. The summary prompt cannot guarantee redaction. An empty segment passes the previous summary through without another call.

## How the CLI talks to Machine

The [host](src/host.rs) starts one [MachineOrchestrator](../machine/orchestrator/src/orchestrator.rs). Each terminal starts its own [interactive app](../remote/README.md). [PlainTerminal](src/terminal.rs) translates lines into intents and renders the resulting changes. A [socket session](src/session.rs) handles requests and observes the shared `MachineStore`. Each client has an independent cursor.

| Input or output | Path |
| --- | --- |
| `/provider`, `/agent` | Write directly through the local registries. |
| `/new`, plain text, `/switch`, `/cancel`, `/retry`, `/resume` | Append a durable command. The orchestrator projects the new journal records and selects effects. |
| Streaming text | The driver emits `AnswerDelta` on `live()`. The CLI checks its cause against the current answer start before printing. |
| Final answer and feedback | The executor commits the outcome to SQLite. The CLI follows its own sequence and prints any missing answer suffix or feedback. |
| `/list` | Scan the journal once in pages for dialog creation and provider availability. |
| `/use` | Check the dialog index. Selection affects input only. |
| `/history` | Read pages for the selected dialog and print its entire history. Show agent changes when switches take effect. |
| `/quit` or EOF | Disconnect this client. Ctrl+C in the terminal also disconnects. Use `/cancel` to stop a generation. |

A local one-second tick checks provider deadlines in memory. The CLI sees a committed `ResumeProvider` when a pause expires. Ticks never enter the journal or the live text stream. See [dialog scheduling](../docs/dialog-scheduling.md) for cancellation races and restart behavior.

## Failure handling

The [store](../machine/orchestrator/src/store/projections.rs) saves provider pauses, dialog state and queue references with each journal write. The first launch after upgrading builds these projections from existing events. Later launches read pending work directly from SQLite. [Policy](../machine/orchestrator/src/policy.rs) distinguishes provider-wide failures from dialog-specific failures. Queued messages stay in order during a pause. A pause applies to one registered provider name. Aliases for the same account are not linked. Already active requests can finish. There is no implicit switch to another account.

- A sign-in failure, exhausted quota, throttling or an unavailable provider pauses new sends across its dialogs. A future reset timestamp or positive retry delay schedules resumption. Otherwise `/resume NAME` explicitly releases all queues on that instance. A plain HTTP 429 carries no reset information here.
- Context overflow and unclassified errors block that dialog until `/retry`. A queued switch stays behind earlier messages. Manual intervention may be necessary if the current agent cannot summarize.
- Uncertain delivery retains the dispatch checkpoint. Restart and `/retry` only reconcile it. The orchestrator can recover Claude text transcripts but cannot prove delivery after a lost OpenAI response.
- OpenAI WebSocket and Claude Code emit [typed failures](../machine/dialog-segment/src/error.rs) on the segment stream. Queue policy consumes the event directly. The original [fixture suite](../experiments/provider-failures/README.md) is independent of this CLI.

## Verification

Run `cargo test --workspace --locked --offline` with cached dependencies and Claude Code on PATH. The [process tests](tests/processes.rs) use temporary homes and a loopback provider. They cover all modes, conflicting flags, socket ownership, interleaved answers, cancellation, agent switches and recovery after killing Machine. Tests that require live accounts or an external transcript stay opt-in in [provider-tests](../machine/provider-tests/README.md).
