#!/usr/bin/env bash
# The scoreboard campaign for a list of sizes: two streams side by side, the prebuilt macros and the compiled
# ones, each one macro at a time in the order given.
#   run_all.sh <simulations at a time per stream> <words>x<bits> ...
# RUSTSRAM_PDK_ROOT is the installed PDK; RUSTSRAM_BUILD the build tool of the design that is measured (a copy of
# target/release/examples/build: a campaign takes days and must not see the tool change). Logs: .work/logs/campaign_*.
set -u
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd)
: "${RUSTSRAM_PDK_ROOT:?set RUSTSRAM_PDK_ROOT to the installed PDK}"
: "${RUSTSRAM_BUILD:?set RUSTSRAM_BUILD to a copy of the build tool}"
[ -x "$ROOT/.work/venv/bin/python3" ] && PATH=$ROOT/.work/venv/bin:$PATH
JOBS=$1; shift
STEPS="prepare rows reduce relaxed scan leak collect"
# A compiled macro needs the run without ties for its energy (see `collect` in campaign.py).
COMPILED_STEPS="prepare rows reduce relaxed scan leak untied collect"
mkdir -p "$ROOT/.work/logs"
stream() {
  side=$1; shift
  for size in "$@"; do
    if [ "$side" = prebuilt ]; then what=$size; tag=pb_$size; else what=$ROOT/specs/scoreboard/rs_1p_$size.toml; tag=rs_$size; fi
    echo "$(date '+%F %T') $side $size: start"
    # shellcheck disable=SC2086
    steps=$STEPS; [ "$side" = compiled ] && steps=$COMPILED_STEPS
    python3 "$HERE/campaign.py" $side "$what" $steps --jobs "$JOBS" >> "$ROOT/.work/logs/campaign_$tag.log" 2>&1
    # The status has to be taken before anything else runs: inside the line that prints it, the command
    # substitution for the date would be the last command, and every macro would be reported with status 0.
    status=$?
    echo "$(date '+%F %T') $side $size: exit $status"
  done
}
# RUSTSRAM_STREAMS names the streams to run (default: both), so that one side can be started again alone.
for side in ${RUSTSRAM_STREAMS:-prebuilt compiled}; do
  stream "$side" "$@" &
done
wait
python3 "$HERE/table.py"
