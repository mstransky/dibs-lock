#!/usr/bin/env bash
# Starts dibsd and the demo app. Ctrl+C stops both.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
cd "$root"
cargo build -p dibsd
"$root/target/debug/dibsd" --listen 127.0.0.1:7878 --data "$here/data-demo" &
dibsd_pid=$!
trap 'kill $dibsd_pid 2>/dev/null || true' EXIT
sleep 1
echo "Open http://localhost:5080/?actor=Alice  (and ?actor=Bob, ?actor=Carol)"
cd "$here/app"
dotnet run
