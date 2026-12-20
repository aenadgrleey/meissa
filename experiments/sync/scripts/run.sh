#!/usr/bin/env bash
# usage: scripts/run.sh backend | rust [name] | kotlin [name]
set -euo pipefail
cd "$(dirname "$0")/.."
set -a; . ../../config/dev.env; set +a
case "${1:-}" in
  backend) exec cargo run -q -p meissa-sync-backend ;;
  rust)    cargo build -q -p meissa-sync-rust-client
           exec target/debug/meissa-sync-rust-client --name "${2:-R}" --db data/rust.db ;;
  kotlin)  grq kotlin-client/gradlew -q -p kotlin-client installDist
           exec kotlin-client/build/install/kotlin-client/bin/kotlin-client --name "${2:-K}" --db data/kotlin.db ;;
  *) echo "usage: $0 backend|rust|kotlin [name]" >&2; exit 1 ;;
esac
