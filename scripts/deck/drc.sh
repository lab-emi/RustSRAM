#!/usr/bin/env bash
# usage: drc.sh <gds> <topcell> <outdir> <deck: main|density|antenna|sg13g2_maximal> [threads]
set -u
G=$(realpath "$1"); TOP=$2; OUT=$3; DECK=$4; TH=${5:-2}
T=${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}/libs.tech/klayout/tech
mkdir -p "$OUT"; OUT=$(realpath "$OUT")
case $DECK in main) F=$T/drc/ihp-sg13g2.drc;; *) F=$T/drc/rule_decks/$DECK.drc;; esac
/usr/bin/time -v -o "$OUT/$DECK.time" systemd-run --user --scope -q -p MemoryMax=16G -p MemorySwapMax=2G timeout 3600 \
 klayout -b -r "$F" -rd threads=$TH -rd drc_json_default=$T/drc/rule_decks/sg13g2_tech_default.json \
 -rd drc_json=$(realpath $T/../python/sg13g2_pycell_lib/sg13g2_tech_mod.json) -rd run_mode=deep -rd precheck_drc=false \
 -rd disable_extra_rules=false -rd no_feol=false -rd no_beol=false -rd no_offgrid=false -rd no_angle=false \
 -rd density_sanity=false -rd density=true -rd no_forbidden=false -rd no_pin=false -rd no_recommended=true \
 -rd topcell="$TOP" -rd input="$G" -rd report="$OUT/$DECK.lyrdb" -rd log="$OUT/$DECK.log" -rd tables=$DECK > "$OUT/$DECK.stdout" 2>&1
echo "$DECK exit=$?"
