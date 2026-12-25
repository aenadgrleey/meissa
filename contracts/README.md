# Contracts

The [Remote contract](remote/README.md) describes published events for clients in any language. [Dialog events](events/src/lib.rs) also include internal Machine events and legacy replay formats. [Event derive](event-derive/src/lib.rs) requires one kind, scope and retention on every variant. The scope list must be nonempty and cannot repeat a group.

| Attribute | Meaning |
|---|---|
| `kind(command)` | An instruction submitted to Machine. |
| `kind(fact)` | An observed result or transition. |
| `kind(feedback)` | Acceptance, rejection or failure of a specific command. |
| `scope(owner_machine)` | The owner processes this event locally. |
| `scope(owner_machine, remotes)` | The owner and authorized Remotes can receive the event. |
| `scope(owner_machine, other_machines)` | The owner and authorized peer Machines can receive the event. |
| `retention(durable)` | A journal record with a local sequence. |
| `retention(ephemeral)` | A live update with no durable copy or replay. |

Only commands marked with `#[interaction]` have SDK and CLI bindings. The derive infers the method name from the event and uses the default reply unless the command overrides it. The existing retention attribute determines whether the input enters the journal. [Session commands](events/src/session.rs) are local and ephemeral. A handler can create separate durable events. See [adding an interaction](../machine/sdk/README.md#add-an-interaction).

## Routing

Both channels use `Envelope`. Each envelope has a UUID, a dialog ID, its owner Machine ID, recipients, a Unix timestamp in milliseconds, an optional causal event ID and one `DialogEvent`. Only the durable `Record` adds a local sequence.

`Recipients::InScope` uses the static groups. `Recipients::Only` narrows publication to the listed Machine or Remote IDs. The owner still executes local commands. An empty list, a nil ID or a recipient outside the static scope invalidates the entire list. Machine and Remote IDs are distinct destinations even with equal UUIDs.

Call `Envelope::for_publication(recipient)` separately for each authenticated, authorized peer. The result omits the sequence and other recipients. Owner-only events cannot be exported. The sender must resolve the owner from trusted state. Scope checks do not replace access control or identity verification.

## Replay

Feedback always references a command in the same dialog. Machine enforces the link when writing. A batch retains the complete ordered list of message IDs. Its start references the first command and its answer references the start.

`SummaryStarted` and `SummaryFinished` refer to the last covered answer by event UUID. Summary text and driver checkpoints stay in separate local tables. Unclassified adapter diagnostics map to the fixed category `Other`. Old free-form errors and old dispatch records are owner-only replay inputs.

`AnswerDelta` is ephemeral. Rebuild the transcript using durable `Answer` events. The tool progress variants describe display updates only. They do not authorize execution or replace private execution checkpoints.

The contract does not implement transport, permissions or deduplication. The `records/` directory is reserved for JSON Schema. `server-api/` is left from the earlier plan with a data server. A phone will receive rows instead of these events, see [architecture](../docs/architecture.md#rows-down-commands-up).
