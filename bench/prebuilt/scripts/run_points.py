#!/usr/bin/env python3
"""Run the SRAM testbench at several clock periods in parallel and tabulate pass/fail.

  run_points.py --cfg macro.json --corner slow --periods 4,4.5,5,5.5,6 --out runs/<name> [--jobs 8]
                [--idle-ns 0] [--ops file.json] [--timeout 14400] [--mem 16G] [gen options passed through after --]

Each period gets <out>/T<period>/ with tb.spice, tb.log, tb.raw, final.ic, result.json.  A run that already has a
result.json of a completed simulation is not repeated.  The summary (<out>/summary.json) lists, per period, pass/fail, failing cycles,
worst clock-to-output and the wall-clock time and peak memory of the simulation.
Shortest passing period = the smallest period P such that P and every larger period that was run pass.
"""
import shutil
import argparse, concurrent.futures as cf, json, os, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))


def one(cfg, corner, period, out, idle, ops, timeout, mem, extra, tb='sram_tb.py'):
    d = os.path.join(out, 'T%g' % period)
    res = os.path.join(d, 'result.json')
    # A simulation that did not run to its end is not a result: it was stopped from outside (a campaign that was
    # interrupted leaves such directories) or ran out of its limits. It is run again, once per call.
    if os.path.exists(res) and not json.load(open(res)).get('completed', False):
        shutil.rmtree(d)
    if not os.path.exists(res):
        cmd = [sys.executable, os.path.join(HERE, tb), 'gen', '--cfg', cfg, '--corner', corner,
               '--period', str(period), '--out', d, '--idle-ns', str(idle)] + (['--ops', ops] if ops else []) + extra
        subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL)
        r = subprocess.run([os.path.join(HERE, 'run_ngspice.sh'), d, 'tb.spice', mem, str(timeout)],
                           capture_output=True, text=True)
        open(os.path.join(d, 'run.out'), 'w').write(r.stdout + r.stderr)
        if not os.path.exists(os.path.join(d, 'tb.raw')):
            json.dump(dict(period_ns=period, completed=False, **{'pass': False}, error='no raw file: ' + r.stdout.strip()[-200:]),
                      open(os.path.join(d, 'result.json'), 'w'))
        else:
            subprocess.run([sys.executable, os.path.join(HERE, tb), 'check', '--dir', d],
                           check=True, stdout=subprocess.DEVNULL)
    return period, json.load(open(os.path.join(d, 'result.json')))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--cfg', required=True)
    ap.add_argument('--corner', required=True)
    ap.add_argument('--periods', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--jobs', type=int, default=8)
    ap.add_argument('--idle-ns', type=float, default=0.0)
    ap.add_argument('--ops')
    ap.add_argument('--timeout', type=int, default=28800)
    ap.add_argument('--mem', default='16G')
    ap.add_argument('--tb', default='sram_tb.py', help='testbench script in scripts/')
    a, extra = ap.parse_known_args()
    extra = [e for e in extra if e != '--']
    periods = [float(p) for p in a.periods.split(',')]
    os.makedirs(a.out, exist_ok=True)
    rows = {}
    with cf.ThreadPoolExecutor(max_workers=a.jobs) as ex:
        futs = [ex.submit(one, a.cfg, a.corner, p, a.out, a.idle_ns, a.ops, a.timeout, a.mem, extra, a.tb) for p in periods]
        for f in cf.as_completed(futs):
            p, r = f.result()
            rows[p] = r
            print('T=%g ns: %s  errors=%s  tcq_max=%s  wall=%s rss=%s MiB' % (
                p, 'PASS' if r.get('pass') else 'FAIL', r.get('errors'),
                max((r.get('tcq_rise_ns') or {}).get('max', 0), (r.get('tcq_fall_ns') or {}).get('max', 0)) or None,
                r.get('wall_clock'), r.get('peak_rss_mib')), flush=True)
    # merge with earlier points of the same directory
    for name in sorted(os.listdir(a.out)):
        p = os.path.join(a.out, name, 'result.json')
        if name.startswith('T') and os.path.exists(p):
            rows.setdefault(float(name[1:]), json.load(open(p)))
    table = []
    for p in sorted(rows):
        r = rows[p]
        table.append(dict(period_ns=p, **{'pass': bool(r.get('pass'))}, functional_pass=r.get('functional_pass'),
                          internal_ok=(r.get('internal_check') or {}).get('ok'), errors=r.get('errors'),
                          tcq_rise_max_ns=(r.get('tcq_rise_ns') or {}).get('max'),
                          tcq_fall_max_ns=(r.get('tcq_fall_ns') or {}).get('max'),
                          wall_clock=r.get('wall_clock'), peak_rss_mib=r.get('peak_rss_mib')))
    shortest = None
    for row in reversed(table):
        if row['pass']:
            shortest = row['period_ns']
        else:
            break
    failing = [row['period_ns'] for row in table if not row['pass']]
    summary = dict(cfg=os.path.abspath(a.cfg), corner=a.corner, points=table, shortest_passing_ns=shortest,
                   longest_failing_ns=max(failing) if failing else None,
                   resolution_ns=(shortest - max(failing)) if (shortest and failing and max(failing) < shortest) else None)
    json.dump(summary, open(os.path.join(a.out, 'summary.json'), 'w'), indent=1)
    print(json.dumps({k: v for k, v in summary.items() if k != 'points'}))


main()
