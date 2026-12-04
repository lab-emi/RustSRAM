#!/usr/bin/env bash
# usage: run_ngspice_local.sh <dir> [deck=tb.spice] [mem=16G] [timeout-s=14400]
# Runs ngspice in batch mode inside <dir> under a cgroup memory cap and a wall-clock cap; GNU time -> ngspice.time
set -u
. "$(dirname "$0")/common.sh"
D=$(realpath "$1"); DECK=${2:-tb.spice}; MEM=${3:-16G}; TO=${4:-14400}
cd "$D" || exit 2
tf=ngspice.time; [ "$DECK" != tb.spice ] && tf="${DECK%.spice}.time"
guard "$MEM" "$TO" "$D/$tf" ngspice -b "$DECK" -o "${DECK%.spice}.log" < /dev/null > "${DECK%.spice}.stdout" 2>&1
rc=$?
echo "ngspice exit=$rc $(grep -E 'Elapsed|Maximum resident' "$D/$tf" | tr -s ' \t' ' ' | tr '\n' ';')"
exit $rc
