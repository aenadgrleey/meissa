# server

The Server. `supabase/` is the Supabase project (run the `supabase` CLI from here). `powersync/` is the PowerSync instance config (`powersync deploy --directory server/powersync` from the repo root). The Rust backend comes here too.

Before running the PowerSync CLI, export `POWERSYNC_DB_HOST` (the full database hostname), `POWERSYNC_DB_PASSWORD` and `POWERSYNC_CLIENT_AUTH_KEY`. Keep local values in the ignored `config/dev.env` file.

The [Remote stream example](powersync/remote.example.yaml) is a draft outside the default deployment config. It assumes a future `remote_publications` table and server-issued actor claims. See the [Remote event contract](../contracts/remote/README.md) for routing, payloads and compatibility.
