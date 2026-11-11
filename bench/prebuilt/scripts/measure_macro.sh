#!/usr/bin/env bash
# The whole method for one macro, step by step.  Every step is a command you can also run by hand.
#   measure_macro.sh <step> <gds> <topcell> <prefix> [cdl]
# <prefix> names the run directories (runs/<prefix>_*) and the configuration cfg/<prefix>.json, which you write
# first (copy cfg/1p64x64.json: pin roles, supplies, tie-offs, words, bits; "liberty" and "verilog" are optional).
# Steps (in this order):
#   extract   GDS -> runs/<prefix>_magic_flat/<top>.spice (flat, C only)             ~40 s, 0.4 GiB for 44k transistors
#   prep      -> runs/<prefix>_dut/{dut.spice,models.spice,pins.json}                seconds
#   count     transistor histogram of layout (and CDL if given) -> runs/<prefix>_devcount
#   lvs       netgen LVS against the CDL -> runs/<prefix>_netgen/comp.out            ~1.5 min, 0.55 GiB
#   cone      reduced netlists runs/<prefix>_cone4_<corner>_dut (needs KEEP4/KEEP2 = comma lists of output pins)
#   whole     whole-macro runs: slow-corner periods $SLOW (default 5.2,5.5,5.8,6.1), typ and fast at $RELAX (default 8)
#   fast-path the same on the cone4 netlist (cfg/<prefix>_cone4.json must exist with "dut": "../runs/<prefix>_cone4_{corner}_dut")
#   leak      DC leakage from the final state of the whole-macro typ and fast runs
#   collect   results.json
set -eu
HERE=$(cd "$(dirname "$0")" && pwd); B=$(dirname "$HERE"); . "$HERE/common.sh"
STEP=$1; GDS=$2; TOP=$3; PRE=$4; CDL=${5:-}
SLOW=${SLOW:-5.2,5.5,5.8,6.1}; RELAX=${RELAX:-8}
case $STEP in
 extract) "$HERE/extract_magic.sh" "$GDS" "$TOP" "$B/runs/${PRE}_magic_flat" flat 8G 3600 ;;
 prep)    python3 "$HERE/prep_netlist.py" --spice "$B/runs/${PRE}_magic_flat/$TOP.spice" --ext "$B/runs/${PRE}_magic_flat/ext/$TOP.ext" \
            --top "$TOP" --out "$B/runs/${PRE}_dut" ;;
 count)   mkdir -p "$B/runs/${PRE}_devcount"
          python3 "$HERE/spice_devcount.py" "$B/runs/${PRE}_magic_flat/$TOP.spice" - --json > "$B/runs/${PRE}_devcount/magic_flat.json"
          [ -n "$CDL" ] && python3 "$HERE/spice_devcount.py" "$CDL" "$TOP" --json > "$B/runs/${PRE}_devcount/cdl.json" ;;
 lvs)     "$HERE/lvs_netgen.sh" "$B/runs/${PRE}_magic_flat" "$TOP" "$CDL" "$B/runs/${PRE}_netgen" ;;
 cone)    for c in slow typ fast; do
            python3 "$HERE/gate_cap.py" --dut "$B/runs/${PRE}_dut" --corner $c --out "$B/runs/${PRE}_gatecap_$c" > /dev/null
            python3 "$HERE/cone_netlist.py" --dut "$B/runs/${PRE}_dut" --keep-pins "$KEEP4" \
               --gate-cap "$B/runs/${PRE}_gatecap_$c/gatecap.json" --out "$B/runs/${PRE}_cone4_${c}_dut"
            [ -n "${KEEP2:-}" ] && python3 "$HERE/cone_netlist.py" --dut "$B/runs/${PRE}_dut" --keep-pins "$KEEP2" \
               --gate-cap "$B/runs/${PRE}_gatecap_$c/gatecap.json" --out "$B/runs/${PRE}_cone2_${c}_dut"
          done ;;
 whole|fast-path)
          V=""; [ "$STEP" = fast-path ] && V=_cone4
          N=$(echo "$SLOW" | tr ',' '\n' | wc -l)
          python3 "$HERE/run_points.py" --cfg "$B/cfg/$PRE$V.json" --corner slow --periods "$SLOW" --idle-ns 3 --out "$B/runs/$PRE${V}_slow" --jobs "$N" &
          python3 "$HERE/run_points.py" --cfg "$B/cfg/$PRE$V.json" --corner typ --periods "$RELAX" --idle-ns 20 --out "$B/runs/$PRE${V}_typ" --jobs 1 &
          python3 "$HERE/run_points.py" --cfg "$B/cfg/$PRE$V.json" --corner fast --periods "$RELAX" --idle-ns 20 --out "$B/runs/$PRE${V}_fast" --jobs 1 &
          wait ;;
 leak)    for c in typ fast; do D="$B/runs/${PRE}_$c/T$RELAX"
            python3 "$HERE/sram_tb.py" leak --dir "$D" && "$HERE/run_ngspice.sh" "$D" leak.spice 16G 3600; done ;;
 collect) python3 "$HERE/collect_results.py" ;;
 *) echo "unknown step $STEP"; exit 2 ;;
esac
