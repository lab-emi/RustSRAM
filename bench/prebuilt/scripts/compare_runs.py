#!/usr/bin/env python3
"""Compare a reduced-netlist run with the whole-macro run of the same stimulus, corner and period.

  compare_runs.py --ref <whole-macro run dir> --test <reduced run dir> [--test2 <second reduced run dir>] [--out file.json]

Per cycle and per output bit that exists in the reduced netlist: the sampled value and the clock-to-output delay
(50 % to 50 %, last crossing before the next edge) of both runs.  Reports the largest and mean difference of the
delays, whether the two runs agree on every sampled bit, and the energy per cycle of both.
With --test2 (a reduced run that keeps a different number of bits) the energy of the whole macro is estimated by
linear extrapolation in the number of kept bits and compared with the whole-macro run:
    E(bits) = E(n1) + (bits - n1) * (E(n2) - E(n1)) / (n2 - n1)        per cycle
"""
import argparse, json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import numpy as np
try:
    from sram_tb import read_raw, norm_ops
except ImportError:
    from sram_tb_mp import read_raw, norm_ops


class Run:
    def __init__(self, d):
        self.dir = d
        self.meta = json.load(open(os.path.join(d, 'tb.json')))
        names, data = read_raw(os.path.join(d, 'tb.raw'))
        self.col = {n: i for i, n in enumerate(names)}
        self.d = data
        self.t = data[:, self.col['time']] * 1e9
        self.vdd = self.meta['vdd']
        self.ports = self.meta.get('ports') or [dict(clk='clk', douts=self.meta['douts'], skew_ns=0.0)]
        self.res = json.load(open(os.path.join(d, 'result.json'))) if os.path.exists(os.path.join(d, 'result.json')) else {}

    def sig(self, p, i):
        return self.d[:, self.col['v(%s)' % self.ports[p]['douts'][i]]]

    def value(self, p, i, ts):
        return float(np.interp(ts, self.t, self.sig(p, i)))

    def tcq(self, p, i, te, ts):
        s = self.sig(p, i)
        m = (self.t >= te) & (self.t <= ts)
        tt, ss = self.t[m], s[m]
        if len(tt) < 2:
            return None
        hi = ss > self.vdd / 2
        if hi[0] == hi[-1]:                      # the bit does not change in this cycle
            return None
        j = np.nonzero(hi[1:] != hi[:-1])[0][-1]  # last crossing (after any glitch)
        return float(tt[j] + (self.vdd / 2 - ss[j]) * (tt[j + 1] - tt[j]) / (ss[j + 1] - ss[j]) - te)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--ref', required=True)
    ap.add_argument('--test', required=True)
    ap.add_argument('--test2')
    ap.add_argument('--out')
    a = ap.parse_args()
    R, T = Run(a.ref), Run(a.test)
    for k in ('corner', 'period_ns', 'ops', 'tk_ns'):
        if R.meta[k] != T.meta[k]:
            sys.exit('runs differ in ' + k)
    tk, per = R.meta['tk_ns'], R.meta['period_ns']
    cyc = norm_ops(R.meta['ops'], len(R.ports))
    tend = min(R.t[-1], T.t[-1])
    dl, rows, valdiff, nval = [], [], 0, 0
    for k, row in enumerate(cyc):
        for p, o in enumerate(row):
            sk = R.ports[p]['skew_ns']
            te, ts = tk[k] + sk, tk[k + 1] + sk
            if ts > tend + 1e-6:
                continue
            for i in T.ports[p].get('kept_bits', range(R.meta['bits'])):
                vr, vt = R.value(p, i, ts) > R.vdd / 2, T.value(p, i, ts) > T.vdd / 2
                nval += 1
                valdiff += int(vr != vt)
                if o['op'] in ('read', 'wthru'):
                    cr, ct = R.tcq(p, i, te, ts), T.tcq(p, i, te, ts)
                    if cr is not None and ct is not None:
                        dl.append((ct - cr, cr, ct, k, p, i))
                    elif (cr is None) != (ct is None):
                        rows.append(dict(k=k, port=p, bit=i, ref_tcq=cr, test_tcq=ct, note='toggles in one run only'))
    out = dict(ref=os.path.abspath(a.ref), test=os.path.abspath(a.test), corner=R.meta['corner'], period_ns=per,
               compared_until_ns=float(tend), sampled_bits_compared=nval, sampled_bits_differing=valdiff,
               ref_pass=R.res.get('pass'), test_pass=T.res.get('pass'),
               ref_errors=R.res.get('errors'), test_errors=T.res.get('errors'), toggles_in_one_run_only=rows)
    if dl:
        d = np.array([x[0] for x in dl])
        rel = np.array([x[0] / x[1] for x in dl])
        w = max(dl, key=lambda x: abs(x[0]))
        out['tcq'] = dict(n=len(dl), ref_max_ns=round(max(x[1] for x in dl), 4), test_max_ns=round(max(x[2] for x in dl), 4),
                          diff_mean_ps=round(float(d.mean()) * 1e3, 2), diff_min_ps=round(float(d.min()) * 1e3, 2),
                          diff_max_ps=round(float(d.max()) * 1e3, 2), rel_diff_mean_pct=round(float(rel.mean()) * 100, 3),
                          rel_diff_worst_pct=round(float(rel[np.argmax(np.abs(rel))]) * 100, 3),
                          worst=dict(k=w[3], port=w[4], bit=w[5], ref_ns=round(w[1], 4), test_ns=round(w[2], 4)))
    er = {c['k']: c for c in R.res.get('cycles', [])}
    et = {c['k']: c for c in T.res.get('cycles', [])}
    key = 'energy_dyn_pj' if all('energy_dyn_pj' in c for c in list(er.values()) + list(et.values())) else 'energy_pj'
    en = dict(quantity=key, per_cycle=[])
    e2 = None
    if a.test2:
        T2 = Run(a.test2)
        e2 = {c['k']: c for c in T2.res.get('cycles', [])}
        n1 = len(T.ports[0].get('kept_bits', []))
        n2 = len(T2.ports[0].get('kept_bits', []))
        en['kept_bits'] = [n1, n2]
    byop = {}
    for k in sorted(set(er) & set(et)):
        rec = dict(k=k, op=er[k]['op'], ref_pj=er[k][key], test_pj=et[k][key])
        if e2 and k in e2 and n1 != n2:
            est = et[k][key] + (R.meta['bits'] - n1) * (e2[k][key] - et[k][key]) / (n2 - n1)
            rec['test2_pj'] = e2[k][key]
            rec['extrapolated_pj'] = round(est, 4)
            if er[k][key] > 1.0:
                rec['extrapolation_error_pct'] = round((est / er[k][key] - 1) * 100, 2)
            if k >= 2:
                byop.setdefault(er[k]['op'], []).append((er[k][key], est))
        en['per_cycle'].append(rec)
    if byop:
        en['by_operation'] = {op: dict(n=len(v), ref_mean_pj=round(sum(x[0] for x in v) / len(v), 4),
                                       extrapolated_mean_pj=round(sum(x[1] for x in v) / len(v), 4),
                                       error_pct=(round((sum(x[1] for x in v) / sum(x[0] for x in v) - 1) * 100, 2)
                                                  if sum(x[0] for x in v) > 1.0 * len(v) else None))
                              for op, v in byop.items()}
    out['energy'] = en
    for kk in ('wall_clock', 'peak_rss_mib'):
        out['ref_' + kk], out['test_' + kk] = R.res.get(kk), T.res.get(kk)
    if a.out:
        json.dump(out, open(a.out, 'w'), indent=1)
    brief = dict(out)
    brief['energy'] = {k: v for k, v in en.items() if k != 'per_cycle'}
    print(json.dumps(brief, indent=1))


main()
