#!/usr/bin/env bash
# DRC of one layout with the rules a PDK ships for magic (style drc(full)), for PDKs whose
# KLayout deck does not run on a host. Prints the total and one line per violated rule with
# the place of its first violation (in magic's internal units: 5 nm for GF180MCU);
# exits 0 when the run completed (also with violations), 2 when magic gave no total.
#
#   magic_drc.sh <magicrc of the PDK> <gds> <top cell> <out dir>
#
# PDK_ROOT and PDK are set from the path of the rc file (<root>/<pdk>/libs.tech/magic/<pdk>.magicrc),
# as the rc files of open_pdks expect.
set -u
RC=$1; GDS=$(cd "$(dirname "$2")" && pwd)/$(basename "$2"); TOP=$3; OUT=$4
mkdir -p "$OUT"; cd "$OUT" || exit 2
PDK_DIR=$(cd "$(dirname "$RC")/../.." && pwd)
export PDK_ROOT; PDK_ROOT=$(dirname "$PDK_DIR"); export PDK; PDK=$(basename "$PDK_DIR")
cat > drc.tcl <<TCL
gds read $GDS
load $TOP
select top cell
expand
drc euclidean on
drc style drc(full)
drc check
drc catchup
puts "DRC_TOTAL [drc listall count total]"
foreach {msg boxes} [drc listall why] { puts "DRC_RULE [llength \$boxes] :: \$msg :: first at [lindex \$boxes 0] (magic units)" }
quit -noprompt
TCL
magic -dnull -noconsole -rcfile "$RC" drc.tcl < /dev/null > magic.log 2>&1
grep -E "^DRC_TOTAL|^DRC_RULE" magic.log || { echo "magic gave no result; see $OUT/magic.log"; exit 2; }
