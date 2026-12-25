# Moving TypeScript programs into Machine

**Migration proposal, 2026-12-23.** Nash chose TypeScript, a separate `tsc` process, programs that can wait for approval across a Machine restart and program files on disk. Named programs are shared by the whole Machine. One-off programs belong to their dialog. The rest is a proposal. The [remote control spike](../experiments/remote-control/README.md) shows the whole path with a stand-in Machine. None of it runs in Meissa yet.

An agent sends one program. Machine checks it against the actions available right now, runs it and returns what each action did. The [current exec](cli.md#one-shot-exec) approves one shell command at a time and gives the model no access to windows.

## What moves

| Spike | Destination | Change on the way |
| --- | --- | --- |
| `Call` and `Reply` frames in both directions | [core/src/socket.rs](../core/src/socket.rs) | Request IDs. Today a reply carries none, so a connection runs one operation at a time. |
| Exact window IDs, catalogs, `remotes.*` | [Machine session](../machine/sdk/src/session.rs) | The window creates its ID and keeps it across reconnects. |
| Result schemas | [core/src/api.rs](../core/src/api.rs) | `describe()` names the reply variant but gives no schema for it. |
| `types.rs`, `exec.rs` | New crate `machine/exec` | Keep two entry points, `check` and `run`, so either engine can be replaced. |
| Saved program | [Machine SQLite](../machine/orchestrator/src/schema.rs) | A row instead of a file, beside `exec_calls`. |
| `setup.sh` | `meissa setup` | One pinned version and checksum file for setup and release packaging. |

The fake draft, translator and MCP server stay behind. The real [interactive app](../remote/interactive/src/lib.rs) has no input draft. The line terminal sends a finished line. Its `State::draft` is an unfinished agent answer.

## Order

Each step works without the next one.

1. **Call a window.** Add request IDs and calls from Machine to a client. Register each window with its catalog. Expose the existing `Intent::SelectDialog` as the first window action. Check: a CLI command switches the dialog in one of two open terminals, and a closed window gives an unknown outcome.
2. **Describe results.** Add reply schemas to `describe()` and generate declarations from Machine and the open windows. Check: `meissa types` changes when a window opens or closes.
3. **Run a program from the CLI.** Add `machine/exec`, the shared program folder, `meissa setup` and the checker lookup order: `MEISSA_TSC`, beside the binary, then `~/.meissa/tools`. Without a checker, refuse to run programs and keep everything else working. Set `rust-version = "1.99.1"`. Check: the spike's exec tests pass against a temporary Machine, with no model involved.
4. **Pause for approval.** Store the program, its API, finished calls and snapshot in one transaction. Claim the row before continuing. Check: stop Machine during a wait, restart it, approve, and see each action once.
5. **Give it to the agent.** Replace the `argv` argument of the OpenAI [exec tool](../machine/openai/src/agent.rs) with a program or an edit of a saved one. Add the dialog folders. Attach the originating window to the message, as [`send_with_exec`](../machine/orchestrator/src/exec.rs) attaches a working directory now. Shell commands become an action that always needs approval. Claude segments still run without tools.

## Program files

```text
~/.meissa/programs/
  meissa.d.ts              generated from the live SDK
  tsconfig.json
  morning-report.ts        named, shared by every dialog on this Machine
  dialogs/<dialog-id>/     one-off programs of one dialog
```

The scopes above are decided. The layout and the rules below are proposed.

- The agent sends a whole file once, then small replacements. One call applies the edit, checks the file and runs it. An error returns its line, so the agent can send just the fix.
- Read the file once per run. Check and run those same bytes, and keep that version with the run record. A later edit does not affect a paused program.
- Check a saved program on every run. The window, its panels and the MCP servers may differ from last time.
- Any agent on the Machine can find and run a named program. It runs with the permissions and the origin window of the current request, never those of its author.
- Naming a one-off program moves it to the shared folder. Never overwrite an existing name without saying so.
- An approval given in advance covers one version. An edit cancels it.
- Delete one-off programs after a month, unless a paused run still needs them. Named programs stay until someone removes them.

The spike allows `return` at the top level by wrapping the source before the check. An editor would mark it as an error in these files. Choose the file format before step 3.

## Scheduled programs

Nash wants named programs mainly for cron jobs, with an agent taking over when one fails. [Functions](priorities.md#first-slice-threads-and-a-home-built-from-blocks) already combine code with a trigger, one approval pinned to the exact code and a daily agent budget. A named program is the code of such a function. The file is the working copy and the approved version is a record. The rest of this section is proposed. The [spike](../experiments/remote-control/README.md#scheduled-jobs) runs it with a scripted agent and stand-in MCP servers.

- A scheduled run has no originating window, so `remote` is absent from its types. The result goes to a record that a block or dialog can show.
- Keep the last known types of each MCP server. A disconnected server fails at the call with `unavailable`, not at the type check. A changed tool fails the check before anything runs.
- Retry a single `unavailable` call a few times, since it did not run. Never restart the whole program, because earlier calls would run again. Then start an agent with the code, the error and every call with its arguments and result.
- Reuse the saved result when the agent's program makes the same call again. Refuse it if the first outcome is unknown. A call with different arguments is not recognized as a repeat.
- For `needs_login`, ask the user. An agent cannot sign in for them.
- The agent finishes today's task with a one-off program and proposes a fix to the named one. The fix needs a new approval, and the approved version stays in place until then.
- The agent gets the access approved for the job and no more. List likely fallbacks at approval, for example mail search beside the calendar. Anything else goes to the user.
- One repeated failure starts one agent per day, not one per run. Agent sessions count against the daily budget.
- Pause a job after several failures in a row. Otherwise the calls before the failing one repeat on every run.
- Keep each call in SQLite as it happens, so a run interrupted by a restart can be handed over too. The spike only reports it.
- Never overlap two runs of one program. After sleep, run a missed job once.

## Rules to keep

- A program reaches a listed set of actions. Never expose `dialogs.decide_exec`, sign-in or profile changes. A program must not approve itself.
- Approve the exact action and arguments that Machine will run. The spike shows text written by the program, which is not enough for a dangerous action.
- The type check gives early feedback. The target still checks its live catalog, arguments and revision.
- Never repeat a call with an unknown outcome. Record a call before sending it.
- A saved program can hold private data. Keep it out of published events and delete it when the run ends.

## What the pause test found

The program left one process and continued in another. Finished calls did not run again.

- Save the API with the program. The snapshot fits only the names it started with, while windows and MCP servers change during a wait.
- Approval does not freeze the world. A changed draft or a removed panel is still refused afterwards.
- A window that reconnects under a new ID is out of reach. This is why step 1 needs a lasting window ID.
- A program cannot be saved while a window call is running. The spike waits for the reply first.
- psychoscript documents that another build of the interpreter refuses a snapshot. Updating it would end the programs that are waiting. Report them as expired, with their finished calls. The spike has not tested an upgrade.

## Open decisions

1. **What does the agent do while a program waits?** Proposed: the tool returns "waiting for approval" at once and the turn ends. The result later starts a new turn. Holding the turn open would keep a provider connection waiting for hours. This choice shapes step 5.
2. **Which actions need approval?** Proposed for the first version: shell commands always, reading and window actions never, other Machine writes always. This is looser than the [first slice](priorities.md#first-slice-threads-and-a-home-built-from-blocks), which approves all agent-written code before it runs.
3. **Do old socket clients have to keep working?** Request IDs change the frame format. Proposed: no. The CLI and Machine ship together, so refuse a different protocol version with a clear message.
