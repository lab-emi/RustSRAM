#!/usr/bin/env python3
"""Monte-Carlo mismatch checks of one extracted 6T bit cell in ngspice with the PDK mismatch libraries.

  bitcell_mc.py gen   --dut <prep dir, --mos wrapper> --out <dir> [--corner typ] [--samples 50] [--cbl-ff 20]
                      [--supply VDD] [--ground VSS] [--seed 1]
  bitcell_mc.py check --dir <dir>

How the PDK mismatch models are invoked (nothing else is needed):
  .lib <PDK>/libs.tech/ngspice/models/cornerMOSlv.lib mos_tt_mismatch      (or mos_ss_mismatch / mos_ff_mismatch)
  devices as X<k> d g s b sg13_lv_nmos|sg13_lv_pmos w= l= ng=1 m=1 as= ad= ps= pd=   (the PDK wrapper subcircuit;
  it draws delvto, factuo, w and l per instance with agauss(); sigma ~ 1/sqrt(W*L*m)).
  One sample = one parse of the circuit: the .control loop calls `reset` (new random draws) per sample, `setseed`
  makes the sequence reproducible.

Two experiments (independent samples each):
  snm : the cell with the cross-coupled loop opened at the two inverter inputs (same six transistors, DC).
        Sweep both inverter inputs 0..VDD with the word line high and the bit lines at VDD (read) and with the
        word line low (hold); the static noise margin is the side of the largest square in the smaller lobe of
        the butterfly curve (computed here, not in ngspice).
  rw  : the intact cell, transient.  Bit lines with --cbl-ff each, precharged to VDD and then floating; word-line
        pulse of 2 ns: the cell must keep its state (read disturb); the bit-line difference 100 ps after the
        word line (50 % point; the word-line edge is 50 ps) and the time to 100 mV of difference are reported.  Then the bit line of the node holding 1 is pulled to 0 through 1 kohm and the word line is
        pulsed again: the cell must flip (write); time from word line to the crossing of the storage nodes.
A nominal run (no mismatch library) of both experiments is included for reference.
"""
import argparse, collections, json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from sram_tb import CORNERS, PDK


def parse_cell(dutdir, supply, ground):
    mos, caps, res = [], [], []
    pins = json.load(open(os.path.join(dutdir, 'pins.json')))['pins']
    for line in open(os.path.join(dutdir, 'dut.spice')):
        t = line.split()
        if not t:
            continue
        if t[0][0] == 'X':
            mos.append(dict(d=t[1], g=t[2], s=t[3], b=t[4], model=t[5], par=' '.join(t[6:])))
        elif t[0][0] == 'C':
            caps.append((t[1], t[2], t[3]))
        elif t[0][0] == 'R':
            res.append((t[1], t[2], t[3]))
    # cross-coupled pair
    drv = collections.defaultdict(set)
    for m in mos:
        rail = supply if 'pmos' in m['model'] else ground
        if m['s'] == rail and m['d'] != rail:
            drv[(m['d'], m['g'])].add(m['model'])
        elif m['d'] == rail and m['s'] != rail:
            drv[(m['s'], m['g'])].add(m['model'])
    pair = [(a, b) for (a, b) in drv if a < b and len(drv[(a, b)]) == 2 and len(drv.get((b, a), ())) == 2]
    if len(pair) != 1:
        sys.exit('expected exactly one cross-coupled pair, found %d' % len(pair))
    qa, qb = pair[0]
    # pass transistors: NMOS between a storage node and something that is neither rail nor storage
    acc = {}
    wl = set()
    for m in mos:
        for x, y in ((m['d'], m['s']), (m['s'], m['d'])):
            if x in (qa, qb) and y not in (qa, qb, supply, ground) and m['g'] not in (qa, qb):
                acc[x] = y
                wl.add(m['g'])
    if set(acc) != {qa, qb}:
        sys.exit('pass transistors not found for both storage nodes')
    return dict(mos=mos, caps=caps, res=res, pins=pins, qa=qa, qb=qb, bla=acc[qa], blb=acc[qb], wl=sorted(wl))


def cell_lines(c, supply, ground, open_loop, prefix=''):
    """Devices of the cell at top level.  Floating wells are tied (PMOS bulk -> supply, NMOS bulk -> ground)."""
    L = []
    qa, qb = c['qa'], c['qb']
    for i, m in enumerate(c['mos']):
        isp = 'pmos' in m['model']
        b = supply if isp else ground
        g = m['g']
        if open_loop:
            rail = supply if isp else ground
            other = m['d'] if m['s'] == rail else m['s'] if m['d'] == rail else None
            if other == qa and g == qb:
                g = 'in_a'          # inverter that drives qa
            elif other == qb and g == qa:
                g = 'in_b'
        L.append('X%d %s %s %s %s %s %s' % (i, m['d'], g, m['s'], b, m['model'], m['par']))
    if not open_loop:
        for i, (x, y, v) in enumerate(c['caps']):
            L.append('C%d %s %s %s' % (i, x, y, v))
    for i, (x, y, v) in enumerate(c['res']):
        if x != y:
            L.append('R%d %s %s %s' % (i, x, y, v))
    return L


def gen(a):
    lib, vdd, temp = CORNERS[a.corner]
    c = parse_cell(a.dut, a.supply, a.ground)
    os.makedirs(a.out, exist_ok=True)
    qa, qb, bla, blb = c['qa'], c['qb'], c['bla'], c['blb']
    other_pins = [p for p in c['pins'] if p not in (a.supply, a.ground, bla, blb, 'SUB') and p not in c['wl']]
    osdi = 'pre_osdi %s/libs.tech/ngspice/osdi/psp103.osdi' % PDK
    for mode in ('mc', 'nom'):
        section = lib + ('_mismatch' if mode == 'mc' else '')
        n = a.samples if mode == 'mc' else 1
        # ---- experiment snm
        L = ['* bit cell butterfly curves (%s), corner %s' % (mode, a.corner),
             '.lib %s/libs.tech/ngspice/models/cornerMOSlv.lib %s' % (PDK, section),
             '.option temp=%g tnom=27' % temp, 'V%s %s 0 %g' % (a.supply, a.supply, vdd), 'V%s %s 0 0' % (a.ground, a.ground),
             'Vsub SUB 0 0', 'Vin in 0 0', 'Ea in_a 0 in 0 1', 'Eb in_b 0 in 0 1',
             'Vbla %s 0 %g' % (bla, vdd), 'Vblb %s 0 %g' % (blb, vdd)]
        for w in c['wl']:
            L.append('Vwl_%s %s 0 %g' % (w, w, vdd))
        for p in other_pins:
            L.append('Rfloat_%s %s 0 1e9' % (p, p))
        L += cell_lines(c, a.supply, a.ground, True)
        L += ['.control', osdi, 'setseed %d' % a.seed, 'let run = 0', 'dowhile run < %d' % n, '  reset']
        for w in c['wl']:
            L.append('  alter vwl_%s dc = %g' % (w.lower(), vdd))
        L += ['  dc vin 0 %g %g' % (vdd, vdd / 240.0),
              '  wrdata snm_%s_read_{$&run}.txt v(%s) v(%s)' % (mode, qa.lower(), qb.lower())]
        for w in c['wl']:
            L.append('  alter vwl_%s dc = 0' % w.lower())
        L += ['  dc vin 0 %g %g' % (vdd, vdd / 240.0),
              '  wrdata snm_%s_hold_{$&run}.txt v(%s) v(%s)' % (mode, qa.lower(), qb.lower()),
              '  destroy all', '  let run = run + 1', 'end', 'quit', '.endc', '.end']
        open(os.path.join(a.out, 'snm_%s.spice' % mode), 'w').write('\n'.join(L) + '\n')
        # ---- experiment rw (qa starts at 0, qb at VDD)
        t_wl1, t_wl2, pw = 2.0, 8.0, 2.0
        L = ['* bit cell read disturb and write (%s), corner %s' % (mode, a.corner),
             '.lib %s/libs.tech/ngspice/models/cornerMOSlv.lib %s' % (PDK, section),
             '.option temp=%g tnom=27' % temp, '.model sw sw vt=%g vh=0 ron=100 roff=1e12' % (vdd / 2),
             'V%s %s 0 %g' % (a.supply, a.supply, vdd), 'V%s %s 0 0' % (a.ground, a.ground), 'Vsub SUB 0 0',
             'Vpre pre 0 PWL(0 %g 1.5n %g 1.55n 0 6n 0 6.05n %g 7.5n %g 7.55n 0)' % (vdd, vdd, vdd, vdd),
             'Vwr wr 0 PWL(0 0 7.6n 0 7.65n %g 11n %g 11.05n 0)' % (vdd, vdd),
             'Spa %s %s pre 0 sw' % (bla, a.supply), 'Spb %s %s pre 0 sw' % (blb, a.supply),
             'Swb %s wrl wr 0 sw' % blb, 'Rwr wrl 0 1k',
             'Cbla %s 0 %gf' % (bla, a.cbl_ff), 'Cblb %s 0 %gf' % (blb, a.cbl_ff)]
        for w in c['wl']:
            L.append('Vwl_%s %s 0 PWL(0 0 %gn 0 %gn %g %gn %g %gn 0 %gn 0 %gn %g %gn %g %gn 0)'
                     % (w, w, t_wl1, t_wl1 + 0.05, vdd, t_wl1 + pw, vdd, t_wl1 + pw + 0.05,
                        t_wl2, t_wl2 + 0.05, vdd, t_wl2 + pw, vdd, t_wl2 + pw + 0.05))
        for p in other_pins:
            L.append('Rfloat_%s %s 0 1e9' % (p, p))
        L += cell_lines(c, a.supply, a.ground, False)
        L += ['.ic v(%s)=0 v(%s)=%g v(%s)=%g v(%s)=%g' % (qa, qb, vdd, bla, vdd, blb, vdd),
              '.control', osdi, 'setseed %d' % (a.seed + 1000), 'let run = 0', 'dowhile run < %d' % n, '  reset',
              '  tran 2p 12n uic',
              '  meas tran qa_rd max v(%s) from=%gn to=%gn' % (qa.lower(), t_wl1, t_wl1 + pw),
              '  meas tran qa_after find v(%s) at=5.5n' % qa.lower(),
              '  meas tran qb_after find v(%s) at=5.5n' % qb.lower(),
              '  let dblw = v(%s)-v(%s)' % (blb.lower(), bla.lower()),
              '  let dqw = v(%s)-v(%s)' % (qa.lower(), qb.lower()),
              '  meas tran dbl find dblw at=%gn' % (t_wl1 + 0.125),
              '  let tbl = -1',
              '  meas tran tbl trig v(%s) val=%g rise=1 targ dblw val=0.1 rise=1' % (c['wl'][0].lower(), vdd / 2),
              '  meas tran qa_end find v(%s) at=11.5n' % qa.lower(),
              '  meas tran qb_end find v(%s) at=11.5n' % qb.lower(),
              '  let twr = -1',
              '  meas tran twr trig v(%s) val=%g rise=2 targ dqw val=0 rise=1' % (c['wl'][0].lower(), vdd / 2),
              '  echo "$&run $&qa_rd $&qa_after $&qb_after $&dbl $&qa_end $&qb_end $&twr $&tbl" >> rw_%s.txt' % mode,
              '  destroy all', '  let run = run + 1', 'end', 'quit', '.endc', '.end']
        open(os.path.join(a.out, 'rw_%s.spice' % mode), 'w').write('\n'.join(L) + '\n')
    json.dump(dict(corner=a.corner, vdd=vdd, temp=temp, samples=a.samples, cbl_ff=a.cbl_ff, qa=qa, qb=qb, bla=bla,
                   blb=blb, wl=c['wl'], seed=a.seed, dut=os.path.abspath(a.dut),
                   devices=[dict(model=m['model'], par=m['par']) for m in c['mos']]),
              open(os.path.join(a.out, 'mc.json'), 'w'), indent=1)
    print('wrote decks in', a.out, 'storage', qa, qb, 'bit lines', bla, blb, 'word line', c['wl'])


def snm_from_curves(vin, va, vb):
    """Butterfly: curve A is (x=vin, y=vb(vin)) [inverter driving qb, input = value of qa],
    curve B is (y=vin, x=va(vin)).  Largest square per lobe via the 45-degree rotation."""
    import numpy as np
    def rot(x, y):
        return (x - y) / np.sqrt(2), (x + y) / np.sqrt(2)
    u1, v1 = rot(vin, vb)
    u2, v2 = rot(va, vin)
    o1, o2 = np.argsort(u1), np.argsort(u2)
    lo, hi = max(u1.min(), u2.min()), min(u1.max(), u2.max())
    u = np.linspace(lo, hi, 2001)
    d = np.interp(u, u1[o1], v1[o1]) - np.interp(u, u2[o2], v2[o2])
    # the two lobes are the regions of opposite sign of d
    pos, neg = d[d > 0], d[d < 0]
    l1 = pos.max() / np.sqrt(2) if len(pos) else 0.0
    l2 = (-neg).max() / np.sqrt(2) if len(neg) else 0.0
    return float(min(l1, l2)), float(l1), float(l2)


def check(a):
    import numpy as np, glob
    meta = json.load(open(os.path.join(a.dir, 'mc.json')))
    vdd = meta['vdd']
    res = dict(corner=meta['corner'], vdd=vdd, temp=meta['temp'], cbl_ff=meta['cbl_ff'])
    for mode in ('nom', 'mc'):
        for cond in ('read', 'hold'):
            vals = []
            for f in sorted(glob.glob(os.path.join(a.dir, 'snm_%s_%s_*.txt' % (mode, cond)))):
                d = np.loadtxt(f)
                vin, va, vb = d[:, 0], d[:, 1], d[:, 3]
                vals.append(snm_from_curves(vin, va, vb)[0])
            if vals:
                v = np.array(vals) * 1e3
                res['snm_%s_%s_mv' % (cond, mode)] = dict(n=len(v), mean=round(float(v.mean()), 2),
                    sigma=round(float(v.std(ddof=1)), 2) if len(v) > 1 else None, min=round(float(v.min()), 2),
                    max=round(float(v.max()), 2), fails=int((v <= 0).sum()))
        p = os.path.join(a.dir, 'rw_%s.txt' % mode)
        if os.path.exists(p):
            d = np.loadtxt(p, ndmin=2)
            keep = (d[:, 2] < vdd / 2) & (d[:, 3] > vdd / 2)
            flip = (d[:, 5] > vdd / 2) & (d[:, 6] < vdd / 2)
            tw = d[:, 7][d[:, 7] > 0] * 1e12
            res['rw_' + mode] = dict(n=len(d), read_disturb_fails=int((~keep).sum()), write_fails=int((~flip).sum()),
                read_bump_mv=dict(mean=round(float(d[:, 1].mean() * 1e3), 2), max=round(float(d[:, 1].max() * 1e3), 2)),
                bitline_diff_mv_100ps_after_wl=dict(mean=round(float(d[:, 4].mean() * 1e3), 2), min=round(float(d[:, 4].min() * 1e3), 2),
                                             sigma=round(float(d[:, 4].std(ddof=1) * 1e3), 2) if len(d) > 1 else None),
                time_to_100mv_bitline_diff_ps=dict(mean=round(float(d[:, 8].mean() * 1e12), 2), max=round(float(d[:, 8].max() * 1e12), 2),
                                             sigma=round(float(d[:, 8].std(ddof=1) * 1e12), 2) if len(d) > 1 else None),
                write_time_ps=dict(mean=round(float(tw.mean()), 2), max=round(float(tw.max()), 2)) if len(tw) else None)
    json.dump(res, open(os.path.join(a.dir, 'result.json'), 'w'), indent=1)
    print(json.dumps(res, indent=1))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest='cmd', required=True)
    g = sub.add_parser('gen')
    g.add_argument('--dut', required=True)
    g.add_argument('--out', required=True)
    g.add_argument('--corner', default='typ', choices=list(CORNERS))
    g.add_argument('--samples', type=int, default=50)
    g.add_argument('--cbl-ff', type=float, default=20.0)
    g.add_argument('--supply', default='VDD')
    g.add_argument('--ground', default='VSS')
    g.add_argument('--seed', type=int, default=1)
    c = sub.add_parser('check')
    c.add_argument('--dir', required=True)
    a = ap.parse_args()
    {'gen': gen, 'check': check}[a.cmd](a)


if __name__ == '__main__':
    main()
