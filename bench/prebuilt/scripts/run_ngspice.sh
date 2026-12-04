#!/usr/bin/env bash
# usage: run_ngspice.sh <dir> [deck=tb.spice] [mem=16G] [timeout-s=14400]
# Runs one deck of <dir>. With .work/remote/hosts.json, dispatch.py chooses this host or a remote one with free
# cores; without it, run_ngspice_local.sh runs it here (ngspice in batch mode under a memory and a wall-clock cap,
# GNU time -> ngspice.time). The script is replaced, never edited in place: a running bash reads its file as it goes.
H=$(cd "$(dirname "$0")" && pwd)
[ -f "$H/../../../.work/remote/hosts.json" ] && exec python3 "$H/dispatch.py" "$@"
exec "$H/run_ngspice_local.sh" "$@"
