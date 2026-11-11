#!/usr/bin/env bash
# Start one sequential queue of testbench runs in the background.
# usage: queue.sh <cfg.json> <corner> <periods,comma> <out dir under runs/> [idle-ns=0] [jobs=1]
HERE=$(cd "$(dirname "$0")" && pwd); B=$(dirname "$HERE")
CFG=$(realpath "$1"); C=$2; P=$3; OUT=$B/runs/$4; IDLE=${5:-0}; J=${6:-1}
nohup python3 "$HERE/run_points.py" --cfg "$CFG" --corner "$C" --periods "$P" --idle-ns "$IDLE" --out "$OUT" --jobs "$J" \
  >> "$OUT.out" 2>&1 < /dev/null &
echo "queue pid $!: $4 $C $P idle=$IDLE jobs=$J"
