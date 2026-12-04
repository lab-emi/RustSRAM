#!/usr/bin/env bash
# The register files of specs/gf180mcu through what runs for GF180MCU today: place and
# route, the PDK's LVS deck for KLayout, and the PDK's DRC rules for magic (the PDK's DRC
# deck for KLayout needs a KLayout with Ruby 3). One line per macro and check.
#
#   gf180mcu_set.sh <gf180mcuD root> <out dir> [spec.toml ...]
#
# Needs target/debug/examples/build (rustsram-cli) and try_decks (rustsram-verify).
set -u
cd "$(dirname "$0")/.."
PDK=$1; OUT=$2; shift 2
[ $# -gt 0 ] || set -- specs/gf180mcu/*.toml
mkdir -p "$OUT"
export PATH=$PWD/scripts/shims:$PATH
for spec in "$@"; do
  name=$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$spec")
  line=$(target/debug/examples/build "$PDK" "$OUT/build" "$spec" 2>&1 | tail -1)
  echo "$line"
  gds=$OUT/build/$name/$name.gds
  [ -f "$gds" ] || continue
  target/debug/examples/try_decks gf180mcu-7t5v0 "$PDK" "$gds" "$name" "$OUT/build/$name/$name.cdl" "$OUT/decks/$name" 2>&1 \
    | grep '^lvs' | sed "s|$PWD/||; s/^/  $name /"
  scripts/deck/magic_drc.sh "$PDK/libs.tech/magic/gf180mcuD.magicrc" "$gds" "$name" "$OUT/magic/$name" | sed "s/^/  $name magic /"
done
