#!/usr/bin/env bash
# usage: run.sh ARM [--reference] [--keep] [--scenario mixed|vanish]
#   ARM: baseline | dibs | kit | lock-column | version-check
#   kit = dibs, but the agent gets no Dibs docs: only what `dibs init` wrote and `dibs scan` / `dibs lint` print
#   --reference  overlay the checked-in reference solution instead of asking an agent
# Starts two instances of the app on one SQLite file.
# Needs: dotnet, python, and for ARM=dibs a built dibsd (cargo build -p dibsd).
# Agent runs need the `claude` CLI and spend tokens. Prints one JSON line.
set -euo pipefail
ARM=${1:?arm}; shift || true
REF=0; KEEP=0; SCEN=""; APPDIR=app; PFX=""; TEST=test.py; RARM=$ARM
while [ $# -gt 0 ]; do case $1 in --reference) REF=1;; --keep) KEEP=1;; --scenario) shift; SCEN=$1;; esac; shift; done
if [ "$SCEN" = mixed ]; then APPDIR=app-mixed; PFX=mixed-; TEST=mixed.py; RARM=mixed-$ARM; fi
if [ "$SCEN" = vanish ]; then APPDIR=app-mixed; PFX=vanish-; TEST=vanish.py; RARM=vanish-$ARM; fi

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
WORK=$(mktemp -d)
# two free ports in a row for the app instances, one for dibsd (a random pick can hit a port that is in use)
free_port() { python -c "import socket,sys;n=int(sys.argv[1]);s=[socket.socket() for _ in range(n)]
for i,k in enumerate(s):
    k.bind(('127.0.0.1',0))
print(*[k.getsockname()[1] for k in s])" "$1"; }
free_pair() { for _ in $(seq 1 20); do set -- $(free_port 1); [ -n "$1" ] || continue
  python -c "import socket,sys;p=int(sys.argv[1])+1;s=socket.socket();s.bind(('127.0.0.1',p))" "$1" 2>/dev/null && { echo "$1"; return; }; done; echo 20000; }
APP_PORT=$(free_pair); DIBS_PORT=$(free_port 1)
export DIBS_SDK="$ROOT/sdk/dotnet" DIBS_DOCS="$ROOT/docs"
cp -r "$HERE/$APPDIR" "$WORK/app"
PIDS=()
cleanup() { for p in "${PIDS[@]:-}"; do kill "$p" 2>/dev/null || true; done; [ "$KEEP" = 1 ] || rm -rf "$WORK"; }
trap cleanup EXIT

steps=0; cost=0; started=$(date +%s)
if [ "$ARM" != baseline ]; then
  if [ "$REF" = 1 ]; then
    [ -d "$HERE/reference/$RARM" ] || { echo "{\"arm\":\"$ARM\",\"error\":\"no reference solution\"}"; exit 2; }
    cp "$HERE/reference/$RARM"/* "$WORK/app/"
  else
    prompt="$(cat "$HERE/prompts/${PFX}common.md" "$HERE/prompts/${PFX}$ARM.md" | sed "s#__DIBS_PORT__#$DIBS_PORT#g;s#__DIBS_SDK__#$DIBS_SDK#g;s#__DIBS_DOCS__#$DIBS_DOCS#g")"
    ADD=(--add-dir "$DIBS_SDK" --add-dir "$DIBS_DOCS"); TOOLS="Bash(dotnet:*)"
    if [ "$ARM" = kit ]; then
      cp "$ROOT/target/debug/dibs.exe" "$WORK/dibs.exe" 2>/dev/null || cp "$ROOT/target/debug/dibs" "$WORK/dibs"
      (cd "$WORK/app" && "$WORK"/dibs init >/dev/null)
      ADD=(--add-dir "$DIBS_SDK"); TOOLS="Bash(dotnet:*),Bash(../dibs:*),Bash(../dibs.exe:*)"
    fi
    [ "$ARM" = dibs ] || [ "$ARM" = kit ] && { "$ROOT/target/debug/dibsd" --dev --listen "127.0.0.1:$DIBS_PORT" >/dev/null 2>&1 & PIDS+=($!); sleep 1; }
    (cd "$WORK/app" && claude -p "$prompt" --permission-mode acceptEdits --allowedTools "$TOOLS" "${ADD[@]}" --output-format json --max-turns 40 > "$WORK/agent.json" 2>"$WORK/agent.err") || true
    AJ="$(cygpath -w "$WORK/agent.json" 2>/dev/null || echo "$WORK/agent.json")"
    steps=$(python -c "import json,sys;print(json.load(open(sys.argv[1])).get('num_turns',0))" "$AJ" 2>/dev/null || echo 0)
    cost=$(python -c "import json,sys;print(round(json.load(open(sys.argv[1])).get('total_cost_usd',0),3))" "$AJ" 2>/dev/null || echo 0)
  fi
fi
if [ "$ARM" = dibs ] && [ "$REF" = 1 ]; then
  "$ROOT/target/debug/dibsd" --dev --listen "127.0.0.1:$DIBS_PORT" >/dev/null 2>&1 & PIDS+=($!); sleep 1
fi

build_ok=1
(cd "$WORK/app" && dotnet build -nologo -v q >"$WORK/build.log" 2>&1) || build_ok=0
result='{"pass":false,"failures":{"build":["dotnet build failed"]}}'
if [ "$build_ok" = 1 ]; then
  export TICKETS_DB="$WORK/tickets.db"
  URLS=()
  for n in 0 1; do
    port=$((APP_PORT + n))
    (cd "$WORK/app" && Dibs__Endpoint="127.0.0.1:$DIBS_PORT" dotnet run --no-build --no-launch-profile --urls "http://127.0.0.1:$port" >"$WORK/app$n.log" 2>&1) &
    PIDS+=($!); URLS+=("http://127.0.0.1:$port")
    for _ in $(seq 1 60); do curl -s -o /dev/null "http://127.0.0.1:$port/tickets/x" && break; sleep 0.5; done
  done
  result=$(python "$HERE/hidden/$TEST" "${URLS[@]}" || true)
fi
secs=$(( $(date +%s) - started ))
python -c "import json,sys;r=json.loads(sys.argv[1]);r.update(arm='$ARM',scenario='$SCEN',reference=bool($REF),steps=$steps,cost_usd=$cost,seconds=$secs,kept='$([ $KEEP = 1 ] && echo $WORK)');print(json.dumps(r))" "$result"
