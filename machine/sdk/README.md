# Meissa Machine SDK

The [Machine module](src/machine.rs) owns Machine startup and the [session handler](src/session.rs). A client uses the same [request types](../../core/src/api.rs), replies and updates inside the host or across a Unix socket. The CLI hosts a Machine through this API. A client-only Rust program can depend on `meissa-core` to avoid linking provider implementations. A screen should use [MeissaClient](../../remote/client/README.md).

## Embed Machine

Call `Machine::open` inside Tokio with a trusted database path. Opening a database resumes eligible work. The host owns one scheduler for all clients. Each call to `client()` creates a separate session over bounded Tokio channels. Requests and frames move as Rust values without JSON or a socket. The Machine still persists journal and projection data in SQLite.

```rust
use meissa_sdk::machine::{Client, Machine};

async fn count_profiles(client: &mut Client) -> anyhow::Result<usize> {
    Ok(client.auth_profiles().get().await?.len())
}

async fn embedded(path: &std::path::Path) -> anyhow::Result<usize> {
    let mut machine = Machine::open(path)?;
    let mut client = machine.client().await?;
    let count = count_profiles(&mut client).await;
    machine.shutdown().await?;
    count
}

async fn external(socket: &std::path::Path) -> anyhow::Result<usize> {
    let mut client = Client::connect(socket).await?;
    count_profiles(&mut client).await
}
```

Use `Machine::accept` to attach an accepted Unix stream to that same Machine. The [two-client test](tests/clients.rs) exercises both transports simultaneously. Long-lived hosts should monitor `Machine::wait()` and call `shutdown()` to drain work on normal exit. A completed wait consumes the runner result. Drop that Machine.

## What clients can do

Machine methods, named JSON calls and terminal actions that require Machine enter `Client::dispatch`. The [host](src/session.rs) handles every `Interaction` in its `Handler`. Both transports use the same dispatch path. Only Machine assigns trusted IDs and builds journal envelopes. The former `Request` name is a compatibility alias. Selection belongs to each Remote. Pass a dialog ID directly to `dialogs.history`, `dialogs.send` and other dialog methods. The old `SelectDialog` request and `dialogs.select` method have been removed. The `Selected` reply still carries the new ID after dialog creation.

## Discover methods

`meissa_sdk::machine::describe()` returns the full Machine catalog. Each group also exposes a synchronous `describe()` method. On a `machine::Client`, `client.agents().describe()` returns the same JSON as `meissa machine agents describe`. This reads the local SDK catalog, so it does not query the host or report session permissions.

Use the group name directly when you have no client.

```rust
let catalog = meissa_sdk::machine::describe_group("agents")?;
for operation in catalog["operations"].as_array().unwrap() {
    println!("{} {}", operation["method"], operation["description"]);
}
# Ok::<(), anyhow::Error>(())
```

## Add a request

Describe it under `events` in the [schema](../../schema/README.md):

```yaml
  cancel:
    from: client
    about: Request cancellation of the active generation in this dialog.
    call: dialogs.cancel
    fields: { dialog: dialogs.id }
```

This gives `client.actor.cancel(dialog)` for screens, `machine.dialogs().cancel(dialog)` over a raw connection, `{"call":"dialogs.cancel","args":{"dialog":"..."}}` for programs, and an entry in `meissa machine describe`. The build then fails until [the session](src/session.rs) has a function `cancel` in its `Handler`.

The function decides what the request means. A dialog command is appended to the store, which validates it, writes it to the journal and schedules the work. A change of settings writes its table directly. Only Machine chooses new IDs, so `send` creates the message ID and returns it. `reply` in the schema names what comes back, and the default `Submitted` carries no value.

## Read and observe state

A [projection declaration](../../core/src/projection.rs) provides a typed getter, a subscription and CLI access through `get` and `watch`. One dedicated observer session can feed several independent subscriptions. Keep the command session available for approvals and dialog events.

```rust
use meissa_sdk::machine::Machine;

async fn example(machine: &mut Machine) -> anyhow::Result<()> {
    let mut sdk = machine.client().await?;
    let views = machine.client().await?.observe().await?;
    let mut agents = views.agents();
    let initial = agents.next().await?;
    if !initial.contains_key("writer") {
        sdk.auth_profiles().add_codex("work").await?;
        sdk.agents().add("writer", "work", "Be brief.").await?;
        let updated = agents.next().await?;
        assert!(updated.contains_key("writer"));
    }
    Ok(())
}
```

The observer enables directory updates before reading the initial snapshot. Each subscription returns the latest value on its first read, then waits for a distinct value. Intermediate states can coalesce. Dropping the observer and its subscriptions closes the session. Machine still sends the whole directory. Filtering happens on the client. The dialogs view lists active segments. Use `dialogs().history(id)` and the command client's `next_update()` for conversation content.

Use one outstanding request per connection. For callers managing their own event loop, `directory().subscribe()` enables raw directory updates alongside publications and approvals. The client queues interleaved frames until the reply arrives. Use a fresh connection for `observe()` because it consumes the session and discards dialog events.

## Receive rows

`rows().sync(known)` switches a connection from events to [finished rows](../../contracts/events/src/rows.rs) and sends the list of dialogs. `rows().follow(dialog, held)` adds one dialog, and `rows().older(dialog, below, limit)` loads more of it. Changes arrive from `next_update()` as `Update::Rows`, and the text of an unfinished answer as `Update::Draft`. Apply each batch in one transaction. A reply comes after the rows that were ready when it was sent. `rows().leave(dialog)` stops one dialog. [MeissaClient](../../remote/client/README.md) implements the receiving side.

## Cancellation

Dropping an in-flight request closes its connection. Replies on that connection have no request IDs. Reconnect and check the resulting state before retrying a command, since Machine may already have applied it. A command that returns an error from Machine leaves the connection usable. Cancelling a wait for `next_update()` also leaves the connection usable.

## Connect from another language

A trusted process running as the same OS user can use the socket directly. The host checks the peer UID. There is no per-application approval or read-only role. A client can register executables, change profiles and request work. Keep this socket private. The wire encoding follows Rust serde and is experimental.

Start `meissa machine serve` first. The following Python example reads only profile names.

```python
import json, pathlib, socket

with socket.socket(socket.AF_UNIX) as peer:
    peer.connect(str(pathlib.Path.home() / ".meissa/default.sock"))
    with peer.makefile("rb") as stream:
        assert "Ready" in json.loads(stream.readline())
        peer.sendall(b'"List"\n')
        for line in stream:
            frame = json.loads(line)
            if "Result" in frame:
                result = frame["Result"]
                if "Err" in result:
                    raise RuntimeError(result["Err"])
                print([p["name"] for p in result["Ok"]["Directory"]["providers"]])
                break
```

Each line on the socket contains a single request or frame. Socket frames have a 16 MiB limit. The first frame is `Ready`. A `Result` can be preceded by `Event`, `Approval`, `Rows`, `Draft` or subscribed `Directory` frames. The [CLI JSON Lines adapter](../../docs/cli.md#control-requests) adds correlation IDs and formats responses for subprocess callers.
