#!/usr/bin/env python3
"""Lists the simulation points of the campaign whose result is not that of a completed simulation.

  check_runs.py

A point that was interrupted, or that ran out of its limits, has a result.json with `completed: false`. Such a
point is not a measurement; run_points.py repeats it at the next call. Exit status 1 if there is one.
"""
import glob
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
bad = []
for f in sorted(glob.glob(os.path.join(HERE, 'runs', '*', 'T*', 'result.json'))):
    r = json.load(open(f))
    if not r.get('completed', False):
        bad.append((os.path.relpath(os.path.dirname(f), os.path.join(HERE, 'runs')), r.get('sim_end_ns'), r.get('error')))
for name, end, error in bad:
    print('not completed: %s (simulated to %s ns)%s' % (name, end, ' ' + error if error else ''))
print('%d point(s) not completed' % len(bad))
sys.exit(1 if bad else 0)
