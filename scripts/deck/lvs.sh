#!/usr/bin/env bash
# usage: lvs.sh <gds> <topcell> <schematic.cdl> <outdir> [deck] [threads]
set -u
G=$(realpath "$1"); TOP=$2; S=$(realpath "$3"); OUT=$4
T=${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}/libs.tech/klayout/tech
DECK=${5:-$T/lvs/sg13g2.lvs}; TH=${6:-2}
mkdir -p "$OUT"; OUT=$(realpath "$OUT")
/usr/bin/time -v -o "$OUT/lvs.time" systemd-run --user --scope -q -p MemoryMax=16G -p MemorySwapMax=2G timeout 3600 \
 klayout -b -r "$DECK" -rd threads=$TH -rd run_mode=deep -rd no_net_names=false -rd spice_comments=false -rd net_only=false \
 -rd top_lvl_pins=false -rd no_simplify=false -rd no_series_res=false -rd no_parallel_res=false -rd combine_devices=false \
 -rd purge=false -rd purge_nets=false -rd topcell="$TOP" -rd ignore_top_ports_mismatch=false -rd implicit_nets= \
 -rd input="$G" -rd schematic="$S" -rd report="$OUT/lvs.lvsdb" -rd log="$OUT/lvs.log" -rd target_netlist="$OUT/extracted.cir" > "$OUT/lvs.stdout" 2>&1
echo "lvs exit=$?"
