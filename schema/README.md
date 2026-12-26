# Schema

[meissa.yaml](meissa.yaml) describes what Meissa stores, what can be asked of it and what it writes down. The build generates Rust from it, so nothing is written twice. Kotlin can come from the same file later.

| Section | Generated |
| --- | --- |
| `tables` | The type of a row, `CREATE TABLE`, reading for [Machine](../machine/orchestrator/src/store/schema.rs) and a method of `client.storage` |
| `views` | The type of a row and a method of `client.storage`. [Machine](../machine/sdk/src/session.rs) puts these small lists together itself |
| `events` | The [request](../core/src/api.rs), its JSON name and description, a method of `client.actor` and a function that Machine must have |
| `journal` | The [records](../contracts/events/src/lib.rs) of a dialog and who gets them |

What an event does is written by hand. If Machine has no function for an event, the build fails. The [reducer](../machine/orchestrator/src/store/reducer.rs) turns journal records into rows. Loading in parts, holes and reconnecting are ordinary code as well.

## Format

- **Types** are `id`, `text`, `bool`, `number`, `count`, `path`, `event` (a position in the journal) and `TABLE.id`. A question mark allows no value, and `[]` after a type is a list. A list of words such as `[waiting, done]` allows only these words. A capitalized name is a type written in [Rust](../contracts/events/src/rows.rs). Such types still have to be described here before another language can use them.
- **`load: whole`** copies a table to a client as a whole, so it has no holes. **`load: { parts_by: dialog }`** sends pages of one dialog. Such a table also gets `place` and `seq`, which order its rows.
- **`private`** columns never leave Machine.
- **`from: client`** makes an event a method of the actor. **`from: program`** leaves it to raw connections.
- **`version`** is added to every table by itself.

A mistake stops the build and names its line. After a change of a table, raise `VERSION` in [projections.rs](../machine/orchestrator/src/store/projections.rs).
