# Contracts

The [Remote contract](remote/README.md) describes published events for clients in any language. The `journal` section of the [schema](../schema/meissa.yaml) lists every record, including internal ones.

| In the schema | Meaning |
|---|---|
| `kind: command` | An instruction submitted to Machine. |
| `kind: fact` | An observed result or transition. |
| `kind: feedback` | Acceptance, rejection or failure of a specific command. |
| `to: [owner_machine]` | Only the owner processes this event. |
| `to` is not given | The owner and authorized Remotes can receive the event. |
| `to: [owner_machine, other_machines]` | The owner and authorized peer Machines can receive the event. |
| `saved: false` | A live update with no durable copy or replay. All others are journal records with a local sequence. |

What a client can ask for is listed separately, under `events`. See [adding a request](../machine/sdk/README.md#add-a-request).

## Routing

Both channels use `Envelope`. Each envelope has a UUID, a dialog ID, its owner Machine ID, recipients, a Unix timestamp in milliseconds, an optional causal event ID and one `DialogEvent`. Only the durable `Record` adds a local sequence.

`Recipients::InScope` uses the static groups. `Recipients::Only` narrows publication to the listed Machine or Remote IDs. The owner still executes local commands. An empty list, a nil ID or a recipient outside the static scope invalidates the entire list. Machine and Remote IDs are distinct destinations even with equal UUIDs.

Call `Envelope::for_publication(recipient)` separately for each authenticated, authorized peer. The result omits the sequence and other recipients. Owner-only events cannot be exported. The sender must resolve the owner from trusted state. Scope checks do not replace access control or identity verification.

## Replay

Feedback always references a command in the same dialog. Machine enforces the link when writing. A batch retains the complete ordered list of message IDs. Its start references the first command and its answer references the start.

`SummaryStarted` and `SummaryFinished` refer to the last covered answer by event UUID. Summary text and driver checkpoints stay in separate local tables. Unclassified adapter diagnostics map to the fixed category `Other`. Old free-form errors and old dispatch records are owner-only replay inputs.

`AnswerDelta` is ephemeral. Rebuild the transcript using durable `Answer` events. The tool progress variants describe display updates only. They do not authorize execution or replace private execution checkpoints.

The contract does not implement transport, permissions or deduplication. The `records/` directory is reserved for JSON Schema. The terminal receives [rows](events/src/rows.rs) instead of these events, and a phone will too, see [architecture](../docs/architecture.md#rows-down-commands-up).
