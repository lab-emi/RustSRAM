#!/usr/bin/env bash
# Progress of running testbenches: cycles finished and seconds per cycle, from the wall-clock stamps in tb.log.
B=$(cd "$(dirname "$0")/.." && pwd)
for d in "$B"/runs/*/T*/; do
  [ -f "$d/tb.log" ] || continue
  n=$(grep -c -E '^[0-9]{10}\.' "$d/tb.log"); tot=$(python3 -c "import json;print(len(json.load(open('$d/tb.json'))['ops']))" 2>/dev/null)
  last=$(grep -E '^[0-9]{10}\.' "$d/tb.log" | awk 'NR>2{s+=$1-p;c++}{p=$1}END{if(c)printf "%.0f s/cycle",s/c}')
  st=running; [ -f "$d/result.json" ] && st=$(python3 -c "import json;r=json.load(open('$d/result.json'));print('PASS' if r.get('pass') else 'FAIL', r.get('errors'))")
  [ -f "$d/final.ic" ] && [ ! -f "$d/result.json" ] && st="finished, unchecked"
  echo "${d#$B/runs/}: $((n>1?n-2:0))/$tot cycles done, $last, $st"
done
