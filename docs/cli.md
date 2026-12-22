# Meissa CLI

## Mode selection

Decision, 2026-12-22. One `meissa` binary exposes four mutually exclusive mode flags. With no mode flag, `meissa` starts the terminal Remote. Reject conflicting modes before opening a database or contacting a provider.

| Invocation | Purpose | Lifetime |
| --- | --- | --- |
| `meissa` or `meissa --tui` | Use the terminal Remote. | Until the user closes it. |
| `meissa --machine` | Host Shared Core and the Machine node. | Until stopped, even with no Remotes. |
| `meissa --oneshot` | Submit one request, optionally with previous turns, and return the result. | Until the request succeeds, fails or is cancelled. |
| `meissa --keep-alive` | Accept successive requests and deliver events over stdin and stdout. | Until the caller closes input and outstanding work is handled. |

Both programmatic modes can stream output. A single request can produce many events. The mode controls how long the process accepts work. Input and output encodings are a separate choice.

These flags are planned. Today `meissa-lab` runs the [interactive app](../remote/README.md) with a temporary line-oriented view and an embedded Machine. The interactive client will become `meissa --tui`. Desktop and TUI will share the component definitions and use separate renderers. The [segment experiment](../experiments/agent-session/README.md) exercises providers directly.

## Local startup

Decision, 2026-12-22. All local clients use one default endpoint. Each running client is a separate [node](../core/README.md#node-lifetime-and-identity), including each TUI window. No registration or selection is required.

1. Start `meissa --machine` explicitly. The process opens one SQLite store, starts Shared Core and runs Machine with an in-process `MeissaClient`. Machine claims dispatch and restores the [scheduling projections](dialog-scheduling.md). The host listens on `~/.meissa/default.sock` for local clients.
2. Each `meissa --tui`, `meissa --oneshot` and `meissa --keep-alive` connects to that endpoint. Each gets an independent client and subscriptions. All modes use the same local data. A one-shot invocation submits one request and exits after its outcome.
3. If the endpoint is absent or unreachable, exit nonzero. Write the diagnostic to stderr and leave stdout available for protocol output.

```text
Cannot connect to Meissa at ~/.meissa/default.sock.
Start it with: meissa --machine
```

There is no automatic startup, endpoint discovery, fallback database, connection settings file or node registry in the first version. A second host must fail without displacing the first. The endpoint path is fixed per user. The durable Machine identity comes from the store. Verify local peer access before serving requests. Report access or protocol errors separately from a missing host.

## Process boundaries

```mermaid
flowchart LR
    subgraph host["meissa --machine"]
        machine["Machine node"] <-->|In-process MeissaClient| core["Shared Core"]
        core <--> db[("Local SQLite")]
        socket["default.sock"] <--> core
    end
    tui1["TUI node A"] <--> socket
    tui2["TUI node B"] <--> socket
    headless["Headless node"] <--> socket
    caller["Calling program"] <-->|stdin and stdout| headless
```

Shared Core serves authorized operations. Machine owns execution, provider access and cancellation. A TUI owns its selected dialog, editing and rendering. A headless client translates between its caller's input and [MeissaClient](../core/README.md#proposed-rust-interface). It can address a dialog by ID. Passing previous turns supplies context only. Replaying them as new commands would cause additional sends.

Closing a TUI releases its subscriptions. It leaves the host and other clients running. Only an explicit cancellation targets work. The host runs in the foreground without a prompt, ignores stdin EOF and reports diagnostics on stderr. On a stop signal, stop accepting work, drain eligible work and preserve blocked or uncertain attempts for recovery.

Unix sockets connect local processes. Cross-device delivery belongs to the planned [sync path](architecture.md#how-a-message-travels). A phone uses its own local store. Neither the phone nor the Server needs to connect to `default.sock`.

## First implementation slice

Start with **one Machine, two terminal clients and one existing dialog**. Prove that client lifetime is independent of execution before adding process transport.

1. **Implemented in process.** The [host](../experiments/machine/src/main.rs) owns the shutdown signal. Each [InteractiveApp](../remote/interactive/src/lib.rs) gets its own client and view. The [adapter](../experiments/machine/src/client.rs) reads the journal in pages, checks dialog existence by index and reads history for a single dialog. The terminal still requests the full history of that dialog.
2. **Verified with two views.** The [test](../experiments/machine/src/terminal.rs) connects two instances of `PlainTerminal` to one Machine. A sends `survive` to a loopback provider. After the first delta A exits. B receives the completed answer, then a new Remote reads it from history. The test checks for one provider request and one committed answer.
3. **Across processes.** Run the same test with `--machine` and two `--tui` processes using the default socket. Verify the default mode, all conflicting flag pairs, a missing endpoint and a duplicate host. Use an isolated home directory for tests. Apply the same authorization and publication rules on both client paths.
4. **Headless.** Reuse the socket client. Try JSON Lines with request IDs. Check one request and exit, repeated requests, interleaved events, cancellation, errors and EOF. Keep diagnostics out of stdout. Test history support per provider. [OpenAI](../machine/openai/src/websocket/pool.rs) can rebuild text roles, while [Claude Code](../machine/claude/src/lib.rs) resumes native transcripts. Reject unsupported history explicitly.

The wire format, method names, shutdown timeout and handling of in-flight headless requests at EOF remain open. The [mini-app CLI](mini-app-cli.md) is a separate proposal for operations a client could invoke.
