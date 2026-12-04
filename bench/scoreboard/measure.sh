#!/usr/bin/env bash
# One compiled macro through the measurement method of the prebuilt macros (bench/prebuilt/scripts).
#   measure.sh prepare <spec.toml>            compile (if needed), extract, prepare the netlist, write cfg and stimulus
#   measure.sh points  <name> <corner> "<periods ns, comma separated>" [idle ns] [jobs]
#   measure.sh leak    <name> <corner> <period>      DC leakage from the final state of a finished run
# RUSTSRAM_PDK_ROOT is the installed PDK (.../ihp-sg13g2). Run directories go to bench/scoreboard/runs/ (not in git).
set -eu
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd); S=$ROOT/bench/prebuilt/scripts
: "${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}"
export PDK_ROOT; PDK_ROOT=$(dirname "$RUSTSRAM_PDK_ROOT")
RUNS=$HERE/runs; mkdir -p "$RUNS" "$HERE/cfg"
# The result scripts need numpy: a virtual environment under .work/venv is used when it exists
# (`uv venv .work/venv && uv pip install --python .work/venv/bin/python numpy`).
[ -x "$ROOT/.work/venv/bin/python3" ] && PATH=$ROOT/.work/venv/bin:$PATH
STEP=$1; shift
case $STEP in
 prepare)
  SPEC=$(realpath "$1"); NAME=$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$SPEC")
  BUILD=${RUSTSRAM_BUILD:-$ROOT/target/release/examples/build}
  [ -f "$RUNS/build/$NAME/$NAME.gds" ] || "$BUILD" "$RUSTSRAM_PDK_ROOT" "$RUNS/build" "$SPEC"
  "$S/extract_magic.sh" "$RUNS/build/$NAME/$NAME.gds" "$NAME" "$RUNS/${NAME}_magic_flat" flat 8G 7200
  python3 "$S/prep_netlist.py" --spice "$RUNS/${NAME}_magic_flat/$NAME.spice" --ext "$RUNS/${NAME}_magic_flat/ext/$NAME.ext" \
     --top "$NAME" --out "$RUNS/${NAME}_dut"
  python3 "$HERE/scoreboard.py" cfg "$SPEC" "$RUNS/${NAME}_dut" "$HERE/cfg/$NAME.json" "$HERE/cfg/$NAME.ops.json" ;;
 points)
  NAME=$1; C=$2; P=$3; IDLE=${4:-0}; N=$(echo "$P" | tr ',' '\n' | wc -l | tr -d ' '); J=${5:-$N}
  python3 "$S/run_points.py" --cfg "$HERE/cfg/$NAME.json" --corner "$C" --periods "$P" --idle-ns "$IDLE" \
     --ops "$HERE/cfg/$NAME.ops.json" --out "$RUNS/${NAME}_$C" --jobs "$J" ;;
 leak)
  NAME=$1; C=$2; T=$3; D="$RUNS/${NAME}_$C/T$T"
  python3 "$S/sram_tb.py" leak --dir "$D" && "$S/run_ngspice.sh" "$D" leak.spice 16G 3600 && grep -E '^i\(|= ' "$D/leak.log" ;;
 *) echo "unknown step $STEP"; exit 2 ;;
esac
