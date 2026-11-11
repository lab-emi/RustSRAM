#!/usr/bin/env bash
# GDS -> transistor-level SPICE netlist with parasitic capacitance (magic extract + ext2spice).
# usage: extract_magic.sh <gds> <topcell> <outdir> [flat|hier] [mem=8G] [timeout=3600]
#   flat (default): the top cell is flattened in magic before extraction (one .ext, all C to nodes
#                   of one flat netlist, instance paths kept in node names).
#   hier          : hierarchical extraction, ext2spice flattens (.subckt per cell is not kept).
# Output: <outdir>/<topcell>.spice (flat, no .subckt wrapper: devices as X.. sg13_lv_nmos/pmos with w l as ps ad pd,
#         C and metal-resistor R at top level; pins are the "port" lines of <outdir>/ext/<topcell>.ext),
#         <outdir>/<topcell>.lvs.spice (devices only, for netgen), <outdir>/feedback.txt (extraction warnings),
#         <outdir>/magic.log, <outdir>/magic.time (GNU time -v).
# Parasitics: node-to-substrate C and node-to-node coupling C (cthresh 0). No wire resistance.
set -u
. "$(dirname "$0")/common.sh"
G=$(realpath "$1"); TOP=$2; OUT=$3; MODE=${4:-flat}; MEM=${5:-8G}; TO=${6:-3600}
mkdir -p "$OUT"; OUT=$(realpath "$OUT")
cat > "$OUT/extract.tcl" <<TCL
crashbackups stop
drc off
gds readonly false
gds flatglob none
gds read $G
load $TOP
select top cell
TCL
if [ "$MODE" = flat ]; then
cat >> "$OUT/extract.tcl" <<TCL
flatten ${TOP}_flat
load ${TOP}_flat
cellname delete $TOP
cellname rename ${TOP}_flat $TOP
load $TOP
select top cell
TCL
fi
cat >> "$OUT/extract.tcl" <<TCL
extract path $OUT/ext
extract unique notopports
extract all
feedback save $OUT/feedback.txt
# ext2spice defaults on purpose: with "subcircuit top on" (also set by "ext2spice lvs") magic 8.3.685 moves
# node-to-substrate capacitance between port nodes (inverter control: C(A) halved and added to C(Y)).
# The default output (no .subckt wrapper, devices and C at top level) reproduces the .ext values;
# prep_netlist.py adds the wrapper from the "port" lines of the .ext file.
ext2spice default
ext2spice format ngspice
ext2spice cthresh 0
ext2spice rthresh infinite
ext2spice merge none
ext2spice -p $OUT/ext -o $OUT/$TOP.spice
# second netlist for LVS only (devices, no parasitics, .subckt wrapper with the layout pin names)
ext2spice lvs
ext2spice -p $OUT/ext -o $OUT/$TOP.lvs.spice
puts "EXTRACT_DONE"
quit -noprompt
TCL
mkdir -p "$OUT/ext"
cd "$OUT" && guard "$MEM" "$TO" "$OUT/magic.time" magic -dnull -noconsole -rcfile "$MAGICRC" "$OUT/extract.tcl" < /dev/null > "$OUT/magic.log" 2>&1
rc=$?
echo "magic exit=$rc $(grep -c EXTRACT_DONE "$OUT/magic.log") done-marker; $(grep -E 'Elapsed|Maximum resident' "$OUT/magic.time" | tr -s ' \t' ' ' | tr '\n' ';')"
