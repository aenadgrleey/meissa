# Shared Core

Each running client is a [node](../docs/glossary.md#parts-of-the-system). The [client](src/socket.rs) sends [typed requests](src/lib.rs) and receives replies and authorized events. The [host](../cli/src/host.rs) owns one SQLite store and an orchestrator. The generic node API below is a proposal.

## Node lifetime and identity

Two TUI processes have independent selections, subscriptions and read positions. A Machine in the same workspace is a third node. A TUI reaches Machine through [MeissaClient](../remote/client/README.md), which uses a `MachineClient` inside. A node can join or leave without creating or deleting a database, a registry entry or a dialog. No node picker or persistent node catalog is needed.

A running instance ends when its client exits. The [store](../machine/orchestrator/src/store.rs) retains the stable `MachineId` that owns dialogs across restarts. Never use a process ID, a socket path or a temporary subscription ID as the dialog owner. Recipient identity and authorization remain part of the [event contract](../contracts/README.md#routing).

## Proposed Rust interface

```rust
trait Node {
    async fn run(self, client: MachineClient) -> Result<()>;
}

impl MachineClient {
    async fn append(&self, event: NewEvent) -> Result<EventId>;
    async fn query<Q: Query>(&self, query: Q) -> Result<Q::Output>;
    async fn observe<Q: Query>(&self, query: Q) -> Result<Subscription<Q::Output>>;
}
```

This sketch describes the boundary. The type names and encoding can change. Machine, TUI and headless clients implement `Node` in Rust. Other runtimes can implement the same lifecycle in their language. The host supplies each node with a client bound to its authorized operations.

- `append` accepts a target and an event. A successful write acknowledges local persistence. Only the owner Machine executes work and records outcomes.
- `query` reads a bounded result, for example one dialog or a page of history.
- `observe` starts with a consistent value for the same query and streams updates. Snapshots may coalesce. Dropping the subscription releases its resources.

A snapshot can skip intermediate values. Command processing needs every eligible durable record. Use a paged journal reader with an independent position for that path. Keep ephemeral output such as `AnswerDelta` separate from both. Filter reads, subscriptions and writes at the boundary. A shared interface does not give a Remote access to provider credentials, checkpoints or private summaries.

The [CLI host](../docs/cli.md#local-startup) uses the [Machine SDK](../machine/sdk/README.md) for embedded clients and socket peers. Both programmatic modes use `MachineClient`, and the terminal uses it through [MeissaClient](../remote/client/README.md). Each client has an independent journal position and live subscription.

## Shared delivery, client-owned state

The [Remote contract](../contracts/remote/README.md) describes the events a client can receive. The MVI loop in `meissa-interactive` is optional. Each receives the events its identity, permissions and scope allow. Each stateful client chooses its projections, local state, decision rules and effects. A client can render state without scheduling any effects.

| One incoming `Message` | Local state | Possible effect |
| --- | --- | --- |
| Owner Machine | Ordered inputs for the active segment | Submit a batch when eligible |
| Phone Remote | Timeline, unread count and current selection | Show a notification if appropriate |
| Custom client | Daily message counts | None |

Each client may combine durable facts with local state such as a visible screen or an active task. Only the owner Machine executes dialog commands. A Remote can request work by appending an authorized command. Rebuilding history on any client must never submit work.

## What to extract first

Start with the local journal reader. The Machine orchestrator and CLI host already need the same delivery rules.

1. Subscribe before reading. Capture a high water mark and read bounded pages in local sequence order through that mark. A wake can cover many commits.
2. Give each consumer an independent position. Advance it after applying a page. A durable consumer must commit its position with the derived state it covers. An in-memory consumer can replay on restart.
3. Keep live delivery separate. A missed `AnswerDelta` cannot prevent reconstruction from a committed `Answer`. Local sequences stay on the device.

The shared API can deliver records to several consumers without removing a record when one consumer reads it. Each consumer decides which records require follow-up. Machine's pending messages, switches and cancellation IDs are specific to its [scheduling rules](../docs/dialog-scheduling.md).

Use the current `MachineStore` as the first backing implementation. Preserve the atomic write of a result, private data and cancellation feedback. Keep migrations and provider-specific writes in place during extraction. Only Machine needs the dispatch lock and task handles. Test two independent readers, a coalesced wake, a write during paging and restart from a committed position. The planned [row and command protocol](../docs/architecture.md#rows-down-commands-up) for phones sits beside this event delivery.

The first extraction requires no shared projection schema, client framework or runtime for user code. The choice of language bindings remains open.
