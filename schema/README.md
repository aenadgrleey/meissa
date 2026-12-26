# Schema

**A trial, 2026-12-26.** [meissa.yaml](meissa.yaml) describes what Meissa stores and what a client can ask for. The build generates Rust from it, so nobody writes the same table twice. The file covers one table, `dialogs`, and five events. The other tables and events are still written in Rust.

| From | Generated | Used in |
| --- | --- | --- |
| Table | The type of a row | [contracts/events](../contracts/events/src/rows.rs) |
| Table | `CREATE TABLE` and the query for changed rows | [Machine](../machine/orchestrator/src/store/schema.rs) |
| Table | `client.storage.dialogs()` | [MeissaClient](../remote/client/src/schema.rs) |
| Event | The request, its JSON name and its description | [core](../core/src/api.rs) |
| Event | `client.actor.send(...)` | [MeissaClient](../remote/client/src/schema.rs) |

What an event does is written by hand. [actions.rs](../core/src/actions.rs) needs a function with the name of every event, or the build fails. The [reducer](../machine/orchestrator/src/store/reducer.rs) changes the tables.

## Format

- **Types** are `id`, `text`, `bool`, `event` (a position in the journal) and `TABLE.id`. A question mark allows no value.
- **`load: whole`** copies the table to a client as a whole, so it has no holes. It is the only way so far.
- **`private`** columns never leave Machine.
- **`version`** is added to every table by itself.

A mistake stops the build and names its line. After a change of a table, raise `VERSION` in [projections.rs](../machine/orchestrator/src/store/projections.rs).
