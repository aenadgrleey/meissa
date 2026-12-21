# Segment-affine WebSocket pool spike

Run `cargo test --offline --locked --manifest-path experiments/socket-pool/Cargo.toml` from the repository root with the dependencies cached. The seven tests use real WebSockets over loopback, scripted JSON and SQLite. No API credentials, external hosts or Keychain. This independent model exposes the socket lifetime and exact input/output records needed for the experiment. It does not import the live adapter or run the Machine CLI.

The spike calls its provider instance key `profile`. The [OpenAI driver](../../machine/openai/src/websocket/pool.rs) now owns a separate pool per registered provider instance.

## Ownership

- A lease reserves one slot for one (profile, segment) pair. Active leases cannot be evicted. Two simultaneous dialogs use distinct connections. At capacity the least recently used idle connection is discarded, or admission returns busy if every slot is active. The host owns queuing and fairness.
- An idle entry contains the actual socket, its local generation UUID, the previous response ID and the last completed SQLite cursor. The parent never moves between sockets. Reaping runs on checkout or via an explicit call from the host's timer. TTL alone does not wake a task.
- A warm turn sends the new input and previous response ID. No frame contains a stream ID. A cold turn restores all committed input and output items in order, including a synthetic opaque reasoning item. The cursor is local to this spike's turn log. Production should use a stable provider checkpoint bound to the account, model and configuration revision.
- Before writing the first frame, insert an unresolved row. Save the output atomically on completion. A duplicate message ID with matching text can read its stored result. A missing parent explicitly rejected before any generation progress permits one full-history retry. A broken connection, cancellation or process death after staging can leave the whole segment blocked. Reconcile before sending further input.

## Findings and limits

The tests exercise overlap, warm reuse, admission at capacity, idle eviction, TTL, stale cursors, restart, account isolation, parent rejection, failed connect, lost result and cancellation. An interrupted lease releases capacity even though its segment remains quarantined. A single idle socket per profile would lose warm continuations whenever A and B alternate.

The database and remote call do not share a transaction. A crash after staging but before sending may quarantine an unsent input. A dead idle connection may only be detected after attempting another write. This spike deliberately sacrifices liveness when delivery cannot be established. It has no reconciliation UI, background ping loop, automatic redial of dead idle sockets or account-wide backoff. The tests make no claims about live limits or billing.

Full-history rebuild costs grow with history. The database stores synthetic JSON in plaintext under an exclusive connection. A production design needs protected local storage, compaction and per-driver rules for which fields can be replayed. Avoid persisting ephemeral connection IDs as reusable handles. This prototype processes terminal events and ignores intermediate deltas.
