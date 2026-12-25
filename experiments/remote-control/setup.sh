#!/bin/bash
# Fetch the pinned TypeScript checker into this experiment. Nothing is installed globally.
set -euo pipefail
cd "$(dirname "$0")"
[[ "$(uname -sm)" == "Darwin arm64" ]] || { echo "This spike pins the Apple Silicon build only" >&2; exit 1; }
name=tsc-rs-0.9.0-darwin-arm64
[[ -x ".tools/$name/tsc" ]] && exit 0
mkdir -p .tools
archive=".tools/$name.tar.gz"
curl -fsSL -o "$archive" "https://github.com/pingdotgg/ts-rust/releases/download/v0.9.0/$name.tar.gz"
echo "c597bf1b9823a266fd2501a27caeae2f79ac461e07142861d538ec4598c4dcfd  $archive" | shasum -a 256 -c -
tar -xzf "$archive" -C .tools
rm "$archive"
