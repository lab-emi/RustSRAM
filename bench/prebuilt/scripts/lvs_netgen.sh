#!/usr/bin/env bash
# netgen LVS: magic-extracted netlist (<outdir of extract_magic.sh>/<top>.lvs.spice) against a schematic netlist.
# usage: lvs_netgen.sh <extract-dir> <topcell> <schematic.cdl|.spice> <outdir> [mem=8G] [timeout=3600]
# Result: <outdir>/comp.out (netgen report); last lines say "Circuits match uniquely." or list the mismatch.
set -u
. "$(dirname "$0")/common.sh"
E=$(realpath "$1"); TOP=$2; S=$(realpath "$3"); OUT=$4; MEM=${5:-8G}; TO=${6:-3600}
mkdir -p "$OUT"; OUT=$(realpath "$OUT")
# magic writes MOS as X<n> ... <model> and metal-resistor markers as R<n> a b <ohms>; the PDK CDL writes
# M<n> ... <model> and R<n> a b lvsres.  Rewrite the layout netlist into the CDL's device classes so that
# netgen compares like with like (source/drain permutation, class names); connectivity is not touched.
sed -E 's/^X([0-9]+) (.*) (sg13_lv_[np]mos) /M\1 \2 \3 /; s/^R([0-9]+) (\S+) (\S+) [0-9.eE+-]+$/R\1 \2 \3 lvsres/' \
  "$E/$TOP.lvs.spice" > "$OUT/layout.spice"
cd "$OUT" && guard "$MEM" "$TO" "$OUT/netgen.time" netgen -batch lvs "$OUT/layout.spice $TOP" "$S $TOP" \
  "$PDKDIR/libs.tech/netgen/ihp-sg13g2_setup.tcl" "$OUT/comp.out" < /dev/null > "$OUT/netgen.log" 2>&1
echo "netgen exit=$? $(grep -E 'Elapsed|Maximum resident' "$OUT/netgen.time" | tr -s ' \t' ' ' | tr '\n' ';')"
tail -n 8 "$OUT/comp.out"
