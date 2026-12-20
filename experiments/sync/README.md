# Sync experiment: Rust and Kotlin clients through PowerSync

Experiment 1 of [docs/architecture.md](../../docs/architecture.md), done with two desktop clients instead of a phone. Two local clients share one append-only `exp_sync_records` table through the PowerSync Cloud Development instance and the `meissa-dev` Supabase Postgres. Everything the experiment owns is prefixed `exp_sync_` and lives in this directory, so it never collides with the real schema in `server/`.

```
Rust client (SQLite) --\                                  /-- Rust client
                        PowerSync Cloud <-- Postgres (exp_sync_records)
Kotlin JVM client ------/        ^                        \-- Kotlin client
        uploads: POST /upload -> local backend -> INSERT ... ON CONFLICT (id) DO NOTHING
```

## Layout

- `backend/` axum service standing in for the Server API. `GET /token?user=<uuid>` mints an HS256 JWT (kid `meissa-dev-1`, aud = instance URL, 1 h). `POST /upload` checks the bearer token, accepts only `PUT` ops, requires `author_id` to equal the token subject, and inserts the whole batch in one statement. It reaches Postgres through the Supabase session pooler (IPv4, this Mac has no IPv6) as the `postgres` user. TLS verification is off for that one hop (the pooler CA is not in the system roots). Prototype only.
- `rust-client/` PowerSync Rust SDK (`powersync` 0.2.2, tokio, reqwest, rusqlite 0.39).
- `kotlin-client/` PowerSync Kotlin SDK 1.16.3 (`com.powersync:core`) on a plain Kotlin JVM target (JDK 17).
- `scripts/measure.py` drives both clients through the latency and offline tests.
- `sql/setup.sql` the `exp_sync_records` table and RLS. It also creates `powersync_role` and the `powersync` publication if they are missing, since both are shared with the Server. Not a Supabase migration: apply it by hand.
- `sync-config.yaml` the experiment's sync stream.
- `../../server/powersync/service.yaml` instance config (connection and auth), shared with the Server.

Both clients speak the same line protocol on stdin and stdout: `say <text>`, `burst <n> <tag>`, `ping <n> <gap_ms>`, `offline`, `online`, `count`, `quit`. They print `ROW`, `LAT`, `COUNT`, `STATUS`. Every new row in the local `exp_sync_records` table is printed once, whether it was written locally or synced in.

## Run

Secrets live in `config/dev.env` (gitignored): `SUPABASE_DB_USER`, `SUPABASE_DB_PASSWORD`, `POWERSYNC_DB_HOST`, `POWERSYNC_DB_PASSWORD`, `POWERSYNC_CLIENT_AUTH_KEY`, plus `POWERSYNC_URL`, `MEISSA_TEST_USER`, `MEISSA_BACKEND_URL`.

In three terminals, from the repo root:

- `experiments/sync/scripts/run.sh backend`
- `experiments/sync/scripts/run.sh rust`
- `experiments/sync/scripts/run.sh kotlin`

Type `say hello` in either client and watch it appear in the other. Type `offline`, write some lines, then `online`.

Automated run (backend must be running): `set -a; . config/dev.env; set +a; experiments/sync/scripts/measure.py --reset`. Build both clients first (`cargo build` in `experiments/sync`, `grq ./gradlew installDist` in `kotlin-client`). `--reset` truncates `exp_sync_records` on `meissa-dev` and wipes the local databases.

Set up (already done): from `server/`, `supabase db query --remote -f ../experiments/sync/sql/setup.sql`. Then from the repo root, `set -a; . config/dev.env; set +a; powersync deploy --directory server/powersync --sync-config-file-path experiments/sync/sync-config.yaml`. The role password was set once out of band with `alter role powersync_role with password '...'`.

The instance has one sync config. Deploying this one replaces the Server's streams, and deploying the Server's config drops this stream. Only deploy it to the Development instance.

## Results

Same Mac, both clients and the backend local, Postgres in eu-west-1, PowerSync Cloud region eu. Latency is the time from the writer's `sent_ms` (taken just before the local insert) to the moment the other client's live watch first sees the row. That covers upload, the backend insert, Postgres replication, PowerSync Cloud and download.

| Run | Direction | n | p50 | p95 | max |
| --- | --- | --- | --- | --- | --- |
| 1 | Rust to Kotlin | 30 | 205 ms | 332 ms | 487 ms |
| 1 | Kotlin to Rust | 30 | 200 ms | 328 ms | 405 ms |
| 2 | Rust to Kotlin | 100 | 202 ms | 342 ms | 385 ms |
| 2 | Kotlin to Rust | 100 | 215 ms | 4147 ms | 5678 ms |
| 3 | Rust to Kotlin | 100 | 205 ms | 278 ms | 733 ms |
| 3 | Kotlin to Rust | 100 | 214 ms | 294 ms | 559 ms |
| 4 | Rust to Kotlin | 100 | 204 ms | 243 ms | 700 ms |
| 4 | Kotlin to Rust | 100 | 210 ms | 246 ms | 518 ms |

One stall in run 2: about 18 consecutive Kotlin pings (5.4 s of writes) reached the Rust client together, 5.7 s late. The backend had received them on time, so the delay was after upload (PowerSync Cloud or the Rust download). It did not recur in 400 later pings. The cause is not known. Without that stall, p95 is about 250 to 340 ms, inside the one second target.

Offline test, 200 records written on each side while one client was disconnected, then reconnected, run in both directions (Kotlin offline, then Rust offline), twice:

- Both clients ended at exactly the expected total (base + 400), with `count(*) = count(distinct id)` and identical id sets.
- Convergence after reconnect took 0.5 to 1.0 s.
- Postgres after the first full run: 860 rows, 860 distinct ids, `server_seq` 1 to 860 with no gaps, 430 rows from each client.
- Rust to Kotlin and Kotlin to Rust both work.

Not covered here: the "nothing deleted after a day offline" condition, and a real phone.

Rerun on 2026-12-20 after the table was renamed to `exp_sync_records` (20 pings, 50 offline records): p50 214 and 310 ms, p95 644 and 668 ms, offline test passed in both directions.

## Notes

- PowerSync Cloud reached the Supabase direct host (`db.<ref>.supabase.co`, IPv6 only) without any add-on. The "Test Connections" step of `powersync validate` passes, and initial replication completed. The IPv6 risk in the architecture doc did not materialise.
- This Mac has no IPv6, so the local backend uses the session pooler instead of the direct host.
- Both SDKs defer uploads by default (Kotlin `crudThrottle` 1 s). The Kotlin client sets it to 0. Both clients send up to 500 pending ops per upload request, so a 200 record burst is one HTTP call and one SQL statement.
- Rows written locally print `server_seq` as `-`. The column is filled when the synced copy comes back.
- The first `powersync deploy` of a fresh instance printed "Failed to reach instance after provision" and the instance came up a minute later. Running it again with the sync config succeeded.
- `data/` (SQLite files, logs) is gitignored.
