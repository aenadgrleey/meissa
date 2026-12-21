#!/usr/bin/env bash
# usage: scripts/run.sh claude|codex [--only 1,2,3]
# Builds the probe, recreates work/ from seed files, runs every task against one agent.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build -q
rm -rf work && mkdir -p work/src
cd work
printf '# Demo project\nA tiny folder for the one-tool experiment.\n' > README.md
printf 'a,b\n1,2\n3,4\n5,6\n' > data.csv
printf 'old\n' > old.txt
printf 'log line\n' > tmp.log
printf '{ "debug": false }\n' > config.json
printf '# Notes\n' > notes.md
printf '// TODO: handle errors\nfn main() {}\n// TODO: tests\n' > src/main.rs
git init -q && git checkout -q -b demo && git add -A && git -c user.name=x -c user.email=x@x commit -qm seed
cd ..
exec target/debug/acp-probe --agent "$@"
