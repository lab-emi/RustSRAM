#!/usr/bin/env bash
# The run without ties and a new record for compiled macros whose record was written without it: for each size
# in turn, waits for bench/scoreboard/results/rs_1p_<size>.json, then runs `untied collect` with one simulation
# at a time. For streams that were started before run_all.sh ran that step itself.
#   untied_followup.sh <words>x<bits> ...
# RUSTSRAM_PDK_ROOT and RUSTSRAM_BUILD as for run_all.sh (the build tool the size was measured with).
set -u
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd)
: "${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}"
: "${RUSTSRAM_BUILD:?set RUSTSRAM_BUILD to a copy of the build tool}"
[ -x "$ROOT/.work/venv/bin/python3" ] && PATH=$ROOT/.work/venv/bin:$PATH
for size in "$@"; do
  until [ -f "$HERE/results/rs_1p_$size.json" ]; do sleep 60; done
  echo "$(date '+%F %T') untied $size: start"
  python3 "$HERE/campaign.py" compiled "$ROOT/specs/scoreboard/rs_1p_$size.toml" untied collect --jobs 1 \
    >> "$ROOT/.work/logs/campaign_rs_${size}_untied.log" 2>&1
  status=$?
  echo "$(date '+%F %T') untied $size: exit $status"
done
python3 "$HERE/table.py"
