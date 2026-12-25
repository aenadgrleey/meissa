# Query sync spike

Can a Remote keep working offline on data it got by subscribing to queries, without its own reducers? One Machine and several Remotes, each with its own SQLite file, talk over a real Unix socket.

Run `cargo test --release` for the checks and `cargo run --release` for the numbers. `SEEDS=0..400` runs more random stories, `SEEDS=7..8` repeats one.

## Result

Yes. Rows go down, commands go up, and one generic function applies commands on both sides.

1. A Remote subscribes to a query. The query is data, checked against the table before any SQL exists.
2. Machine sends rows, then only the difference. One batch covers every subscribed query and moves the Remote from one version to the next in one transaction.
3. A command is saved on the Remote first. A read applies unsent commands to the rows, runs the query and rolls the commands back.
4. Machine runs each command once. The batch that confirms it also carries its rows, so the screen does not flicker.
5. After a cut the Remote says which version it has.

A mini-app is a description: tables, and actions made of `insert`, `update`, `delete`, `inc`, `update_where` and `check`. A Remote needs no code for it. An action with Machine code is queued, and its result is not predicted.

## Data that depends on other data

- **Take all tables of a mini-app, without a limit.** Then a command that touches many rows gives the same result on the Remote as on Machine, for the same data. With a partial copy the answer has `exact: false`.
- **Guard a command with `check`.** Two people move the same expense offline. Without the check both succeed and a budget is wrong forever. With it the second command is refused with a reason.
- Use a limit for data that is too big to copy, such as messages.

## Long lists with holes

A dialog is a feed. The Remote keeps the stretches it has loaded, and whatever lies between them is a hole that the screen can see and fill.

- A stretch is two places in the list, not a set of rows. If a row at its edge is deleted, the stretch still covers the same places. The newest one has no upper end, so new messages belong to it.
- Pages extend a stretch in either direction. Two stretches that share a place become one. Machine does this at a single version and sends the full list of stretches.
- A closed feed stays on the Remote with the version it stopped at. It opens offline. On the next connection Machine sends what changed in its stretches and the newest page. If the two do not meet, a hole stays, and 1,000 missed messages cost one page.
- If the Remote is so far behind that Machine has forgotten the deletions, the feed starts over from the newest page.
- The oldest closed feeds are dropped after 50,000 rows. The real limit should be in bytes.

## What was checked

A random story has two Remotes and an agent that writes on Machine. Connections break after a random number of bytes, both sides restart, and Remotes work offline. A user opens, closes and scrolls feeds, fills holes and jumps to random places. At every step, offline too, each stretch of an open feed equals what Machine had at that version. At every step a budget equals the sum of its expenses, a closed project has no open tasks, and a counter equals the number of taps. At the end every query equals Machine's own answer, and no unused rows are left.

Bugs planted one at a time were all caught, twelve in the base and fourteen in the feeds. One needed a new test first. Five real ones turned up on the way:

- Machine answered the first query before it had read the rest of the list. One result moved to the new version and the others never caught up. `ready` now ends the list.
- Old deletion marks were removed before a live connection had reported them. Such a Remote now gets a full answer.
- That full answer was not sent if the table had become empty. It showed up once in about 400 stories, so a rare failure here is worth chasing.
- Throughout the first connection after an install, Machine treated the Remote's copy as foreign and sent known rows again. The data was right, and only the traffic showed it. The Remote now says when it has adopted the new database.
- After a cut Machine listed every changed row that is not in the query, in case the Remote had it. Rows now carry the version that created them, and later ones are skipped.

## Numbers

Local socket, plain JSON, MacBook. They compare choices and do not predict a phone.

| Step | Down | Up |
| --- | --- | --- |
| Open the app: 50 dialogs and 50 messages | 24.3 KB | 0.3 KB |
| Scroll back 50 more | 17.4 KB | 1.5 KB |
| Receive one message | 0.5 KB | 0 |
| Reconnect, nothing changed | 0.8 KB | 3.3 KB |
| Install a mini-app with 10,000 rows | 1,121 KB | 0.1 KB |
| Reconnect with that app, nothing changed | 1.8 KB | 3.5 KB |
| A 2.1 KB answer that grows in 200 pieces | 230.5 KB | 0 |

- One write among 100,000 messages reaches a Remote with 1,000 open queries in about 4.5 ms. Running every query again takes about 90 ms. Machine skips a query if no changed row was in it or matches it now.
- Reading 50 messages takes 0.07 ms, and 0.64 ms with 100 unsent commands.
- In a dialog with 1,000,000 messages, opening takes about 1 ms and a jump to the middle about 1 ms. With 5,000 rows kept on the Remote, opening it again takes 18 ms and 0.1 KB. After 1,000 new messages it takes about 100 ms and 17 KB.
- A growing answer is sent whole each time. It needs an append message or its own channel.

## Limits

- A feed is sorted by one column, newest first, and rows without a value there are left out.
- No encryption, server, phone or access rules. Any Remote can read any table.
- With a blind server, Machine has to compute results. A sleeping Machine cannot answer a new query.
- Queries read one table. Sums and joins are computed from rows by the caller.
- Changing a table that already exists is not handled.
- Machine keeps the IDs of every result in memory, separately for each connection.
- There is no heartbeat, retry delay or expiry for old subscriptions.
- Arbitrary action logic works offline only if the Remote has the same code.
