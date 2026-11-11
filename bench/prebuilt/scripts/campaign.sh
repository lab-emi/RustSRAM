#!/usr/bin/env bash
# The measurement campaign of one macro: functional runs at the three corners, the slow-corner period scan,
# and the DC leakage points.  usage: campaign.sh <cfg.json> <name> <step> [args]
#   step roundA "<slow periods>" <relaxed period>   : slow scan + typ/fast relaxed runs (with idle tail), in parallel
#   step scan   "<slow periods>"                    : more slow-corner periods (refinement)
#   step leak   <corner> <relaxed period>           : DC operating point from the final state of the relaxed run
# Results: runs/<name>_slow/summary.json, runs/<name>_typ/..., runs/<name>_fast/...
set -u
HERE=$(cd "$(dirname "$0")" && pwd); B=$(dirname "$HERE"); CFG=$(realpath "$1"); NAME=$2; STEP=$3; shift 3
case $STEP in
 roundA)
  P=$1; RELAX=$2; N=$(echo "$P" | tr ',' '\n' | wc -l)
  python3 "$HERE/run_points.py" --cfg "$CFG" --corner slow --periods "$P" --out "$B/runs/${NAME}_slow" --jobs "$N" > "$B/runs/${NAME}_slow.out" 2>&1 &
  python3 "$HERE/run_points.py" --cfg "$CFG" --corner typ  --periods "$RELAX" --out "$B/runs/${NAME}_typ"  --jobs 1 --idle-ns 20 > "$B/runs/${NAME}_typ.out" 2>&1 &
  python3 "$HERE/run_points.py" --cfg "$CFG" --corner fast --periods "$RELAX" --out "$B/runs/${NAME}_fast" --jobs 1 --idle-ns 20 > "$B/runs/${NAME}_fast.out" 2>&1 &
  wait ;;
 scan)
  P=$1; N=${2:-$(echo "$P" | tr ',' '\n' | wc -l)}
  python3 "$HERE/run_points.py" --cfg "$CFG" --corner slow --periods "$P" --out "$B/runs/${NAME}_slow" --jobs "$N" >> "$B/runs/${NAME}_slow.out" 2>&1 ;;
 leak)
  C=$1; RELAX=$2; D="$B/runs/${NAME}_$C/T$RELAX"
  python3 "$HERE/sram_tb.py" leak --dir "$D" && "$HERE/run_ngspice.sh" "$D" leak.spice 16G 3600 && grep -E '^i\(|= ' "$D/leak.log" ;;
esac
