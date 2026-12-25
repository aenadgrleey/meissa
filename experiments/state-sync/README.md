# State sync spike

How should Machine learn what a window shows, so that an agent program can read it and act with little traffic? Ten approaches run the same six scenarios over a real Unix socket. The link counts the bytes it writes in both directions. After every read the program's answer must equal the window's state.

Run `cargo run --release` for the tables and `cargo test --release` for the checks.

## Result

Total for all scenarios with references to messages instead of their text, plain JSON. "Worst" compares each scenario with the best approach for it. A wait is a round trip before a program can read.

| Approach | Bytes | Worst | Waits | New window field, old Machine |
| --- | --- | --- | --- | --- |
| `Scoped`: say once that the copy is old, then send changes in followed fields | 43,007 | 1.5x | 47 | Works |
| `PullFields`: ask for fields | 74,661 | 1.9x | 83 | Works |
| `Notify`: `Scoped` without the field list | 70,891 | 70x | 46 | Works |
| `PullPatch`: ask what changed | 71,791 | 70x | 83 | Works |
| `LeaseEvents`: replay events while an agent works | 77,597 | 70x | 6 | Wrong state |
| `LeasePatch`: push changes while an agent works | 83,863 | 70x | 6 | Works |
| `Events`: replay every event | 88,551 | 100x | 0 | Wrong state |
| `PushPatch`: push every change | 103,402 | 181x | 0 | Works |
| `PullFull`: ask for everything | 719,395 | 139x | 83 | Works |
| `PushFull`: push everything | 1,353,914 | 388x | 0 | Works |

**Take `Scoped`.** It is close to the best in every scenario and needs no code per app on Machine.

1. A program's first read names the fields it needs. The window sends them and remembers what it sent.
2. When one of those fields changes, the window sends `changed` once and goes quiet.
3. The next read asks for the difference since the revision Machine has. Many changes become one.
4. A reply to an action already carries the difference.
5. When the agent leaves, the window stops sending.

## Findings

- **References matter more than the protocol.** With the text of visible messages in the state, `Scoped` in the voice scenario grows from 4.3 to 41.2 KB, because each scroll brings new text. Machine already has those messages in its journal.
- Replaying events sends few bytes per change, but it starts with a full copy even when a program needs one table row. It also needs the same version of the app logic on both sides. A mini-app would have to run on Machine too.
- Deflate with shared history cuts `Scoped` in the table scenario from 33.9 to 4.3 KB. It does not change the choice. Compression has to happen before encryption.
- After a broken connection, both sides compare revisions. A mismatch sends the followed fields again.

## Limits

- Scenarios are invented and the steps take turns. A user typing at the same moment as an agent's action is not tested here. The [remote control spike](../remote-control/README.md) refuses such an action by revision.
- The transport is a local socket. A phone would add the cost of the relay, encryption and delay.
- Lists have to be keyed by ID. An array is replaced whole. So is a long draft, whenever a program reads it again.
- The window keeps one copy of the followed fields per follower.
