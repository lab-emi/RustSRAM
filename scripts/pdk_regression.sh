#!/usr/bin/env bash
# The PDK regression: every macro of a set is compiled, characterised, put through every gate
# and, if it passed them, released, against one installed PDK. The table of the run names the
# PDK by the hashes the manifest records and lists every check of every macro, failures and
# unverified checks included.
#
#   pdk_regression.sh <out dir> <threads> <spec.toml>[:<verify options>] ...
#
# RUSTSRAM_PDK_ROOT is the installed PDK (.../ihp-sg13g2). RUSTSRAM_BIN names the executable
# (default: target/release/rustsram); use a copy, a run takes hours and must not see the
# binary change under it. RUSTSRAM_CHARACTERIZE_OPTIONS is passed to `characterize`.
# Register files and SRAMs are characterised alike (`rustsram characterize` handles both); a macro
# whose characterisation fails cannot be released: its model agreement stays unverified, and the
# table says so.
#
# Result: <out dir>/regression.json (one record per macro) and <out dir>/regression.md.
# A run can be continued: a macro whose record exists is not repeated.
set -u
cd "$(dirname "$0")/.."
BIN=${RUSTSRAM_BIN:-$PWD/target/release/rustsram}
OUT=$1; THREADS=$2; shift 2
: "${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}"
export RUSTSRAM_PDK_ROOT
command -v jq > /dev/null || { echo "jq is needed"; exit 2; }
mkdir -p "$OUT/records" "$OUT/scratch" "$OUT/releases"
OUT=$(cd "$OUT" && pwd)
WS=$OUT/workspace
[ -d "$WS" ] || "$BIN" init --workspace "$WS" > /dev/null
head_rev() { "$BIN" status --workspace "$WS" | jq -r .rev; }
for item in "$@"; do
  spec=${item%%:*}
  opts=""
  [ "$item" != "$spec" ] && opts=${item#*:}
  name=$(sed -n 's/^name *= *"\(.*\)"/\1/p' "$spec")
  rec=$OUT/records/$name
  [ -f "$rec.json" ] && { echo "$name: record exists"; continue; }
  echo "$(date '+%F %T') $name: compile"
  if ! "$BIN" compile --workspace "$WS" --base-rev "$(head_rev)" --spec "$spec" > "${rec}_compile.json"; then
    jq -n --arg name "$name" --slurpfile c "${rec}_compile.json" '{name: $name, step: "compile", ok: false, error: $c[0].error}' > "$rec.json"
    echo "$name: compile failed"; continue
  fi
  echo "$(date '+%F %T') $name: characterize"
  # shellcheck disable=SC2086
  "$BIN" characterize --workspace "$WS" --base-rev "$(head_rev)" --macro "$name" --threads "$THREADS" \
    --scratch "$OUT/scratch" ${RUSTSRAM_CHARACTERIZE_OPTIONS:-} > "${rec}_characterize.json" \
    || echo "$name: characterize failed: $(jq -c .error "${rec}_characterize.json" | cut -c1-300)"
  echo "$(date '+%F %T') $name: verify ($opts)"
  # shellcheck disable=SC2086
  "$BIN" verify --workspace "$WS" --base-rev "$(head_rev)" --macro "$name" --threads "$THREADS" \
    --scratch "$OUT/scratch" $opts > "${rec}_verify.json"
  status=$?
  echo "$(date '+%F %T') $name: verify exit $status"
  "$BIN" release --workspace "$WS" --rev "$(head_rev)" --macro "$name" --out "$OUT/releases/$name" > "${rec}_release.json"
  released=$?
  "$BIN" status --workspace "$WS" > "${rec}_status.json"
  jq -n --arg name "$name" --argjson released "$released" \
     --slurpfile v "${rec}_verify.json" --slurpfile r "${rec}_release.json" --slurpfile c "${rec}_compile.json" \
     '{name: $name, released: ($released == 0), release_blockers: $r[0].release_blockers,
       completeness: $v[0].completeness, verify_error: $v[0].error, compile: ($c[0] | {rev, metrics})}' > "$rec.json"
  echo "$(date '+%F %T') $name: $(jq -c '{released, release_blockers}' "$rec.json" | cut -c1-300)"
done
jq -s '[.[] | select(.name)]' $(ls "$OUT"/records/*.json | grep -v -E '_(compile|characterize|verify|release|status)\.json$') > "$OUT/regression.json"
{
  echo "# PDK regression"
  echo
  echo "Run of $(date '+%F') with \`$("$BIN" --version)\` against \`$RUSTSRAM_PDK_ROOT\`."
  echo "The manifest of every macro records the hashes of the PDK files it was bound to."
  echo
  echo "| Macro | Released | Blockers | Checks |"
  echo "|---|---|---|---|"
  jq -r '.[] | "| \(.name) | \(if .released then "yes" else "no" end) | \((.release_blockers // []) | join("; ")) | \((.completeness // {}) | tostring | .[0:400]) |"' "$OUT/regression.json"
} > "$OUT/regression.md"
echo "$(date '+%F %T') wrote $OUT/regression.md"
