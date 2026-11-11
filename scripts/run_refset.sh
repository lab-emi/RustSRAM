#!/usr/bin/env bash
# Compiles and verifies register files one after the other in one workspace.
# Arguments: <workspace> <threads> then <spec>[:<verify options>] ...
# RUSTSRAM_BIN names the executable (default: target/release/rustsram); copy it somewhere
# stable first, a run takes hours and must not see the binary change under it.
# RUSTSRAM_PDK_ROOT is the installed PDK (.../ihp-sg13g2). Results go to .work/refset/.
set -u
cd "$(dirname "$0")/.."
BIN=${RUSTSRAM_BIN:-$PWD/target/release/rustsram}
WS=$1; THREADS=$2; shift 2
: "${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}"
export RUSTSRAM_PDK_ROOT
mkdir -p .work/refset/tmp
export TMPDIR=$PWD/.work/refset/tmp
[ -d "$WS" ] || "$BIN" init --workspace "$WS" > /dev/null
for item in "$@"; do
  name=${item%%:*}
  opts=""
  [ "$item" != "$name" ] && opts=${item#*:}
  out=.work/refset/$(basename "$WS")_${name}
  rev=$("$BIN" status --workspace "$WS" | jq -r .rev)
  echo "$(date +%F\ %T) $name: compile from $rev"
  "$BIN" compile --workspace "$WS" --base-rev "$rev" --spec "specs/$name.toml" > "${out}_compile.json" || { echo "$name: compile failed"; continue; }
  rev=$("$BIN" status --workspace "$WS" | jq -r .rev)
  echo "$(date +%F\ %T) $name: verify from $rev ($opts)"
  # shellcheck disable=SC2086
  "$BIN" verify --workspace "$WS" --base-rev "$rev" --macro "$name" --threads "$THREADS" $opts > "${out}_verify.json"
  echo "$(date +%F\ %T) $name: verify exit $?; $(jq -c '{ok, completeness, error}' "${out}_verify.json" 2>/dev/null | cut -c1-400)"
done
echo "$(date +%F\ %T) done"
