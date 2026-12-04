# Common settings for the RustSRAM phase-0 baseline method. Source, do not execute.
export PDK_ROOT=${PDK_ROOT:-$HOME/pdks/ihp-open-pdk}
export PDK=${PDK:-ihp-sg13g2}
PDKDIR=$PDK_ROOT/$PDK
MAGICRC=$PDKDIR/libs.tech/magic/ihp-sg13g2.magicrc
NGMODELS=$PDKDIR/libs.tech/ngspice/models
NGOSDI=$PDKDIR/libs.tech/ngspice/osdi
BASELINE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SCALE_LOCK=${SCALE_LOCK:-$BASELINE_DIR/../../.work/scale.lock}
# guard <MemoryMax> <timeout-seconds> <time-file> <cmd...>: memory cap + wall clock cap + time and peak-memory record.
# With systemd and GNU time: a cgroup scope. Elsewhere (macOS): guard.py, which polls the process group.
guard() {
  local mem=$1 to=$2 tf=$3; shift 3
  if command -v systemd-run > /dev/null && command -v timeout > /dev/null && /usr/bin/time -v true > /dev/null 2>&1; then
    /usr/bin/time -v -o "$tf" systemd-run --user --scope -q -p MemoryMax="$mem" -p MemorySwapMax=2G timeout "$to" "$@"
  else
    python3 "$BASELINE_DIR/scripts/guard.py" "$mem" "$to" "$tf" "$@"
  fi
}
