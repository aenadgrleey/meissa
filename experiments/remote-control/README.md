# Remote control spike

Can a CLI or an agent program control Machine and one specific window through the same call? This spike uses a stand-in Machine, terminal windows and in-memory data. It never opens a real Machine, the Keychain or a model. No architecture decision follows from it.

```mermaid
flowchart LR
    caller["CLI or SDK program"] -->|"call(target, method, args)"| machine["Stand-in Machine"]
    machine -->|Same frame, exact window| window["phone#1"]
    window -->|Result or error| machine
    machine --> caller
```

## Try it

Build with `cargo build --manifest-path experiments/remote-control/Cargo.toml` from the repository root. Run each line in its own terminal:

```sh
experiments/remote-control/target/debug/meissa-spike serve
experiments/remote-control/target/debug/meissa-spike window phone
experiments/remote-control/target/debug/meissa-spike window laptop
experiments/remote-control/target/debug/meissa-spike remote phone call chat.setDraft '{"text":"Привет","rev":0}'
```

Type in a window to change its draft. `/off sidebar.toggle` removes an action from the laptop. `/hold` keeps calls waiting so you can close a window in the middle of one. `/machine directory.get` calls Machine from a window.

## How it works

- [Two frames](src/lib.rs) cover the protocol: `Call` and `Reply`. Both sides can send either one. A window registers and updates its catalog with ordinary Machine calls.
- The [SDK](src/sdk.rs) gives `meissa.machine()` and `meissa.remote("phone").await?` the same `call` and `describe` methods.
- The [window](src/window.rs) owns its draft and checks its live catalog on every call. [Machine](src/machine.rs) keeps a copy of the catalog for listing only, so a stale copy cannot authorize a call.
- An error says whether retrying is safe to consider. `stale`, `unknown_action`, `unknown_target` and `invalid_args` mean nothing ran. `outcome_unknown` means the action may have run. Nothing retries automatically.

## Findings

[Six process tests](tests/processes.rs) cover targeting, live catalogs, stale revisions, a window killed mid-call, overlapping replies and calls to Machine from the CLI, SDK and a window.

- A window name is not a safe address. If `phone` closes and reopens, an agent holding that name would control the new window. The SDK resolves the name once to an exact ID such as `phone#1` and fails after that window closes. A CLI command given a bare name resolves it on every run. Pass the exact ID to pin it.
- Replies need request IDs. The current `MeissaClient` allows one operation at a time and its replies carry none, so a slow window would block every other call on that connection.

## Outside this spike

Permissions, approvals, attribution, a stream of catalog changes, drafts per dialog, reconnecting and loaded code. Any process of the same user that can open the socket can call any action.
