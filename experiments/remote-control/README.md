# Remote control spike

Can a CLI or an agent program control Machine and one specific window through the same call? Can that program be TypeScript, checked before it runs? This spike uses a stand-in Machine, terminal windows and in-memory data. It never opens a real Machine, the Keychain or a model. No architecture decision follows from it.

```mermaid
flowchart LR
    caller["CLI or SDK program"] -->|"call(target, method, args)"| machine["Stand-in Machine"]
    machine -->|Same frame, exact window| window["phone#1"]
    window -->|Result or error| machine
    machine --> caller
```

## Try it

From the repository root, run `experiments/remote-control/setup.sh` once. It downloads the pinned type checker into the experiment (Apple Silicon only). Build with `cargo build --manifest-path experiments/remote-control/Cargo.toml`. Run each line in its own terminal:

```sh
experiments/remote-control/target/debug/meissa-spike serve
experiments/remote-control/target/debug/meissa-spike window phone
experiments/remote-control/target/debug/meissa-spike window laptop
experiments/remote-control/target/debug/meissa-spike remote phone call setDraft '{"text":"Привет","rev":0}'
experiments/remote-control/target/debug/meissa-spike types phone
experiments/remote-control/target/debug/meissa-spike exec phone experiments/remote-control/examples/translate.ts
```

Type in a window to change its draft. `/off toggleSidebar` removes an action from the laptop. `/press toggleSidebar` stands in for its button. `/hold` keeps calls waiting so you can close a window in the middle of one. `/machine directory.get` calls Machine from a window.

## How it works

- [Two frames](src/lib.rs) cover the protocol: `Call` and `Reply`. Both sides can send either one. A window registers and updates its catalog with ordinary Machine calls.
- The [SDK](src/sdk.rs) gives `meissa.machine()` and `meissa.remote("phone").await?` the same `call` and `describe` methods.
- The [window](src/window.rs) shows its state and applies simple actions. `reduce(state, event)` is the only code that changes it, so a button, the CLI and a program follow the same rules. The TypeScript names, arguments and comments come from its `Action` enum. An action returns nothing. A caller reads `state` to see the result.
- A window never waits for anyone. Work with several steps, such as [translating the draft](examples/translate.ts), is a program outside it.
- The window checks its live catalog on every call. [Machine](src/machine.rs) keeps a copy of the catalog for listing only, so a stale copy cannot authorize a call.
- An error says whether retrying is safe to consider. `stale`, `unknown_action`, `unknown_target` and `invalid_args` mean nothing ran. `outcome_unknown` means the action may have run. Nothing retries automatically.

## TypeScript programs

`exec NAME FILE` runs [a program](examples/translate.ts) on behalf of the window `NAME`.

1. Read the catalogs of Machine, the open windows and the connected MCP servers. [Generate declarations](src/types.rs) from their JSON Schemas. `types NAME` prints them.
2. [Check the program](src/exec.rs) with `tsc --strict`. Separately reject `any`, `as`, `!`, type predicates, `@ts-ignore` and actions without `await`. A rejected program calls nothing.
3. Run it in [psychoscript](https://github.com/anomalyco/psychoscript) with only those actions. It has no files, network, shell or timers. A run stops after 10 seconds or 64 MiB of heap.
4. Return the value or error with every action that was sent, each `done`, `refused` or `unknown`.

A program sees four names. `remote` is the window the request came from, `remotes.laptop` is another window, `machine` is Machine and `mcp.calendar` is an MCP server. Try `mcp calendar on`, then print the types again.

The type check gives the agent early feedback. It is not the security boundary. The window still checks its live catalog, the arguments and the revision.

## Waiting for approval

[This program](examples/approval.ts) calls `machine.approvals.request`. The run then leaves the process and writes its state beside the socket, readable only by the current user. `resume FILE approve` or `resume FILE deny` continues it in a new process. The request is a stand-in. It shows text written by the program and guards no real action.

[Four pause tests](tests/pause.rs) cover another process, a denial, a wrong approval, two pauses, a call still running and changes to windows and MCP servers during the wait. The [migration proposal](../../docs/exec-programs.md) lists what they mean for Machine.

## Scheduled jobs

A job is a program, an access list and an interval, approved together. [Nine schedule tests](tests/schedule.rs) use a scripted agent and call no model. Try it with `serve` running:

```sh
cd experiments/remote-control
target/debug/meissa-spike mcp calendar on
target/debug/meissa-spike mcp mail on
target/debug/meissa-spike job approve morning examples/morning.ts 5 mcp.calendar mcp.mail machine.records.append
target/debug/meissa-spike cron
```

Then run `mcp calendar off` in another terminal. The job fails, [the scripted agent](examples/agent.sh) answers with a one-off program that searches mail, and the task finishes. Set `MEISSA_SPIKE_AGENT` to any executable that reads a [handoff](src/schedule.rs) as JSON on stdin and prints a repair.

- A disconnected MCP server keeps its types, so the job passes its check and the call fails with `unavailable`. A changed tool fails the check before the first call.
- Retry the one call that did not run. Running the whole program again would repeat its earlier effects.
- The agent's program can repeat the job from the start. A call with the same action and arguments returns its saved result. One with an unknown outcome is refused. This does not recognize a letter whose text changed.
- An agent works inside the access the user approved for the job. A way around through another service has to be allowed in advance or it goes to the user.
- A missing login goes to the user, once. The same failure starts one agent per day, within a daily limit for all jobs.
- A fix is stored beside the job. The approved version runs until the user accepts it.
- A job that fails halfway every time still repeats the effects before that point on each run. Pause such a job after a few failures. The spike does not.

An interval stands in for cron syntax. A run lost to a restart is reported, and its calls are not recovered. One process at a time may use the job folder.

## Findings

[Seven exec tests](tests/exec.rs) cover the pinned origin, type errors, missing file and network access, recovery from a stale draft, an endless loop, partial failure and an API that follows windows, panels and MCP servers. [Six process tests](tests/processes.rs) cover targeting, live catalogs, stale revisions, a window killed mid-call, overlapping replies and calls to Machine from the CLI, SDK and a window.

- A window name is not a safe address. If `phone` closes and reopens, an agent holding that name would control the new window. The SDK resolves the name once to an exact ID such as `phone#1` and fails after that window closes. A CLI command given a bare name resolves it on every run. Pass the exact ID to pin it.
- Replies need request IDs. The current `MeissaClient` allows one operation at a time and its replies carry none, so a slow window would block every other call on that connection.

- An action needs a result schema. Without one a program cannot be checked past its first call. MCP makes it optional, so those results are `unknown` and must be narrowed.
- One tool with an unsupported schema must not remove the whole API. The generator leaves it out and reports it.
- The API is a snapshot. A panel can disappear after the check, and the window then refuses the call.
- The checker and the interpreter are separate projects. A program can pass one and use something the other lacks. Pin and test them together.
- Checking and running the example took about 30 ms on the development Mac. A stripped release build is 12.6 MB, and the checker is a separate 10.9 MB binary plus its library files.
- psychoscript 0.10.3 requires Rust 1.99.1. The spike was tested on 1.100.1. The checker, tsc-rs 0.9.0, is an early release.
- tsc-rs also links as a library, although it needs its patched `hashbrown` and `rustc-hash` in the whole build. In a separate probe, 5,000 in-process checks that rebuilt the program each time grew to 201 MB, because each parsed file gets a new number and tables are sized by the highest one. Keeping one program and replacing only the changed file (`NewProgram::update_program`) stayed at 15 MB with a 0.4 ms median. Changing the declarations before nearly every one of 5,000 checks gave the same figures, with panels and an MCP server appearing and disappearing correctly. With 1,000 generated tools (206 KB of declarations) a check took 3.3 ms, or 5.7 ms after a change, at 30 MB. The spike keeps the separate process.

## Outside this spike

Permissions, approval of real actions, attribution, a real MCP client, typed SQL, state machines, choosing which part of a large API the model sees, a stream of catalog changes, drafts per dialog and reconnecting. Programs run in the CLI process here, not in Machine. Recursive schemas have no generated type. Any process of the same user that can open the socket can call any action.
