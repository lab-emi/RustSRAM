#!/usr/bin/env python3
"""Energy of the whole macro from two reduced (cone) runs that keep different numbers of output bits.

  cone_energy.py --a <run dir, n1 bits kept> --b <run dir, n2 bits kept> [--out file.json]

Both runs must use the same stimulus, corner and period.  Per cycle:
    E(bits) = E(n1) + (bits - n1) * (E(n2) - E(n1)) / (n2 - n1)
i.e. everything shared (clocking, control, decoders, word-line drivers and the gate load of all bit slices) is in
both runs, and the difference per additional kept bit is taken as the energy of one bit slice.  The kept bits should
cover both data polarities equally.  Validated against whole-macro runs with compare_runs.py --test2.
Leakage: the idle power of each run is subtracted first (energy_dyn_pj), when the runs have an idle tail.
"""
import argparse, json, os


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--a', required=True)
    ap.add_argument('--b', required=True)
    ap.add_argument('--out')
    a = ap.parse_args()
    ra, rb = (json.load(open(os.path.join(d, 'result.json'))) for d in (a.a, a.b))
    ma, mb = (json.load(open(os.path.join(d, 'tb.json'))) for d in (a.a, a.b))
    for k in ('corner', 'period_ns', 'ops', 'tk_ns', 'bits'):
        if ma[k] != mb[k]:
            raise SystemExit('runs differ in ' + k)
    n1, n2 = (len(m['ports'][0]['kept_bits']) for m in (ma, mb))
    if n1 == n2:
        raise SystemExit('both runs keep %d bits' % n1)
    bits = ma['bits']
    ca, cb = ({c['k']: c for c in r['cycles']} for r in (ra, rb))
    key = 'energy_dyn_pj' if all('energy_dyn_pj' in c for c in list(ca.values()) + list(cb.values())) else 'energy_pj'
    rows, byop = [], {}
    for k in sorted(set(ca) & set(cb)):
        e1, e2 = ca[k][key], cb[k][key]
        per_bit = (e2 - e1) / (n2 - n1)
        est = e1 + (bits - n1) * per_bit
        rows.append(dict(k=k, op=ca[k]['op'], note=ca[k].get('note', ''), e_n1_pj=e1, e_n2_pj=e2,
                         per_bit_pj=round(per_bit, 4), shared_pj=round(e1 - n1 * per_bit, 4), whole_macro_pj=round(est, 4)))
        if k >= 2:
            byop.setdefault(ca[k]['op'], []).append(est)
    out = dict(a=os.path.abspath(a.a), b=os.path.abspath(a.b), corner=ma['corner'], period_ns=ma['period_ns'],
               kept_bits=[n1, n2], bits=bits, quantity=key, both_pass=bool(ra.get('pass') and rb.get('pass')),
               energy_window_contains_access=bool(ra.get('energy_window_contains_access') and rb.get('energy_window_contains_access')),
               whole_macro_energy_pj={op: dict(n=len(v), mean=round(sum(v) / len(v), 3), min=round(min(v), 3), max=round(max(v), 3))
                                      for op, v in byop.items()},
               per_cycle=rows)
    if a.out:
        os.makedirs(os.path.dirname(os.path.abspath(a.out)), exist_ok=True)
        json.dump(out, open(a.out, 'w'), indent=1)
    print(json.dumps({k: v for k, v in out.items() if k != 'per_cycle'}, indent=1))


main()
