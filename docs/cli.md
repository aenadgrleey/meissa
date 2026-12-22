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

The [CLI guide](../cli/README.md) covers the build, provider setup and terminal commands. The current TUI is line-oriented.

## Local startup

Decision, 2026-12-22. All local clients use one default endpoint. Each running client is a separate [node](../core/README.md#node-lifetime-and-identity), including each TUI window. No registration or selection is required.

1. Start `meissa --machine` explicitly. The process opens one SQLite store, starts a [socket host](../cli/src/host.rs) and runs the orchestrator against that store. The store brings the [scheduling projections](dialog-scheduling.md) up to date before Machine claims dispatch. The host listens on `~/.meissa/default.sock` for local clients.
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
        machine["Machine node"] <--> core["MachineStore"]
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

## Programmatic clients

Both clients read one JSON object per line on stdin. They write JSON Lines to stdout and diagnostics to stderr. Each request needs nonempty `text` and either an existing `dialog` UUID or an `agent` name to create a persistent dialog. Supply a string `id` to correlate output. Otherwise the client generates a UUID. IDs are local to this process and do not deduplicate retries.

After registering `writer` in the TUI, try `echo '{"id":"a","agent":"writer","text":"Hello"}' | meissa --oneshot`. One-shot reads the first line only and exits nonzero on failure or cancellation. Keep-alive accepts multiple outstanding requests, reports individual failures as JSON and waits for pending requests after EOF. A paused queue can wait for manual intervention in another terminal.

Example input for `meissa --keep-alive` with two independent dialogs:

```jsonl
{"id":"a","agent":"writer","text":"Describe SQLite."}
{"id":"b","agent":"reviewer","text":"Check this sentence."}
```

- `queued` returns the dialog and message UUIDs. Save the dialog UUID for a later turn.
- `started` identifies a request included in the current batch. Optional `delta` events contain fragments. The final `answer` contains the complete text and replaces any draft. Several messages in a single batch share an answer.
- After `started`, send `{"id":"a","cancel":true}` to request cancellation of that whole batch. `cancelling` acknowledges submission. Completion can still win the race. Wait for `cancelled`, `answer` or `error`. Disconnecting never requests cancellation.
- A failed attempt can leave messages queued for recovery. Check history before retrying. Client request IDs and live deltas do not survive reconnection.

For a new OpenAI dialog, optional `history` accepts complete text pairs. For example:

```json
{"agent":"writer","history":[{"user":"Choose a database.","assistant":"SQLite."}],"text":"Why?"}
```

Machine persists those pairs privately as initial context. They do not appear as new messages in the journal. Existing dialogs already have their own history. Claude Code uses native transcripts and rejects imported history.

## One-shot exec

Only `--oneshot` supports the optional OpenAI exec loop. Send a request on stdin and keep the pipe open. The caller chooses an existing absolute working directory.

```json
{"id":"check","agent":"astra","text":"Use exec to run /usr/bin/uuidgen once and report its output.","exec":{"cwd":"/Users/me/project"}}
```

For every `approval_required` record, independently inspect the exact `argv` and resolved `cwd`. Return one JSON line with its fresh `call_id` and a boolean `approve`. A refusal, malformed response, mismatched ID, EOF or a 75-second wait denies execution. The socket carries the prompt only to the requesting process. No blanket grant survives the batch, disconnect or restart. A batch containing other messages runs without tools.

The [terminal](../machine/orchestrator/src/terminal.rs) invokes the approved executable directly with literal arguments, no inherited environment beyond a fixed PATH and locale, and no stdin. It limits execution to 15 seconds and keeps up to 16 KiB of each output stream. This runs with the local user's privileges. The working directory is not a sandbox. Approve only commands whose effects and output you are willing to share with the provider.

Machine records the request and its result in its local `exec_calls` table. The model receives the result before the next response. Up to six calls can run in a single turn. The final response is authoritative. A lost response after a command requires reconciliation. Recovery never reissues a pending tool call.

## Local boundary

Both peers verify the Unix user ID. The socket has mode 0600. All processes under that user are trusted to manage local providers, agents and dialogs. A connection receives events allowed for its Remote recipient. The local protocol uses JSON lines up to 16 MiB per frame, including the current full-history reply. Each socket has its own read position. Machine owns the database lock and continues running when clients leave. On SIGINT or SIGTERM it disconnects clients and drains eligible work. Recovery uses the journal after a forced stop.

The [mini-app CLI](mini-app-cli.md) is a separate proposal.
