#!/usr/bin/env python3
"""Where the energy of a macro goes: the supply charge of an extracted netlist split by the net each device drives.

  energy_split.py prepare <dut dir> <testbench dir> <out dir> [--depth N]
  energy_split.py report <out dir>

`prepare` copies the testbench of a finished run (`tb.spice`, `tb.json` of a `sram_tb.py` run directory) into
<out dir> with a copy of its netlist (`dut.spice` of the reduced netlist directory) in which every device that has
a terminal on VDD takes its supply from a source of its own group instead. A device belongs to the group of the
net on its other channel terminal: that net's name from `nodemap.tsv` with indices and trailing digits removed
(`n_blt3` -> `n_blt`), or, for an unnamed node (`a_<x>_<y>#`, inside a cell), the name of the nearest named node
reached through channels (source/drain, never a rail; at most --depth steps); nodes inside the bitcell kit are
`array`. Capacitors and bulk terminals stay on VDD (group `VDD`). Run the copy with ngspice as the original ran.

`report` integrates the current of every group source over the energy window of every cycle (the windows of
`sram_tb.py check`) and writes energy_split.json: per kind of cycle (read, write, nop), the mean energy of each
group in pJ and their sum, which must equal the energy of the original run within the solver's tolerance.
Only the supply's charge is split; what it charges (the net of the group and the gates it drives) is not.
"""
import argparse
import collections
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, '..', 'prebuilt', 'scripts'))

RAILS = {'VDD', 'VSS', '0'}
UNNAMED = re.compile(r'^a_-?\d+_-?\d+#$')


def stem(name):
    if 'BITKIT' in name or 'array_tiles' in name:
        return 'array'
    s = name.split('/')[-1]
    s = re.sub(r'\[.*?\]|<.*?>', '', s)
    s = re.sub(r'[_]?\d+$', '', s)
    return re.sub(r'[^A-Za-z0-9_]', '_', s) or 'unnamed'


def prepare(a):
    names = {}
    for line in open(os.path.join(a.dut, 'nodemap.tsv')):
        f = line.rstrip('\n').split('\t')
        if len(f) == 2:
            names[f[0]] = f[1]
    lines = open(os.path.join(a.dut, 'dut.spice')).read().split('\n')
    # channel graph over non-rail nodes
    adj = collections.defaultdict(set)
    devs = []
    for i, line in enumerate(lines):
        if not line or line[0] not in 'NnMm':
            continue
        f = line.split()
        d, g, s = f[1], f[2], f[3]
        devs.append((i, f))
        if d not in RAILS and s not in RAILS:
            adj[d].add(s)
            adj[s].add(d)

    def label(node):
        seen, frontier = {node}, [node]
        for _ in range(a.depth + 1):
            named = sorted(n for n in frontier if n in names and not UNNAMED.match(names[n]))
            if named:
                return stem(names[named[0]])
            nxt = []
            for n in frontier:
                for m in adj[n]:
                    if m not in seen:
                        seen.add(m)
                        nxt.append(m)
            frontier = nxt
            if not frontier:
                break
        return 'unnamed'

    # For --by-gate: the named gate inputs of the devices on each node (what switches the stack).
    gates_at = collections.defaultdict(set)
    if a.by_gate:
        for _, f in devs:
            g = f[2]
            if g in names and not UNNAMED.match(names[g]):
                for n in (f[1], f[3]):
                    if n not in RAILS:
                        gates_at[n].add(stem(names[g]))

    def unnamed_label(node):
        seen, frontier = {node}, [node]
        for _ in range(a.depth + 1):
            found = sorted(set().union(*(gates_at[n] for n in frontier)))
            if found:
                return 'u:' + found[0]
            nxt = [m for n in frontier for m in adj[n] if m not in seen]
            seen.update(nxt)
            frontier = nxt
            if not frontier:
                break
        return 'unnamed'

    groups = collections.Counter()
    for i, f in devs:
        d, s = f[1], f[3]
        if (d == 'VDD') == (s == 'VDD'):
            continue
        other = s if d == 'VDD' else d
        g = label(other) if other not in RAILS else 'VDD'
        if g == 'unnamed' and a.by_gate:
            g = unnamed_label(other)
        g = re.sub(r'[^A-Za-z0-9_]', '_', g)
        node = 'vdd_g_' + g.lower()
        if d == 'VDD':
            f[1] = node
        else:
            f[3] = node
        lines[i] = ' '.join(f)
        groups[g] += 1
    os.makedirs(a.out, exist_ok=True)
    nodes = sorted('vdd_g_' + g.lower() for g in groups)
    out = []
    for line in lines:
        out.append(line)
        if line.lower().startswith('.subckt'):
            pass
    open(os.path.join(a.out, 'dut.spice'), 'w').write('\n'.join(out))
    tb = open(os.path.join(a.tb, 'tb.spice')).read().split('\n')
    meta = json.load(open(os.path.join(a.tb, 'tb.json')))
    vdd = meta['vdd']
    res = []
    for line in tb:
        if line.startswith('.include') and line.rstrip().endswith('dut.spice'):
            res.append('.include ' + os.path.join(os.path.abspath(a.out), 'dut.spice'))
            res.append('.global ' + ' '.join(nodes))
            res += ['Vg_%s %s 0 %g' % (n[len('vdd_g_'):], n, vdd) for n in nodes]
            res += ['.ic v(%s)=%g' % (n, vdd) for n in nodes]
        elif line.startswith('.save '):
            res.append(line + ' ' + ' '.join('i(vg_%s)' % n[len('vdd_g_'):] for n in nodes))
        else:
            res.append(line)
    open(os.path.join(a.out, 'tb.spice'), 'w').write('\n'.join(res))
    json.dump(meta, open(os.path.join(a.out, 'tb.json'), 'w'), indent=1)
    json.dump(dict(groups=dict(groups.most_common()), depth=a.depth, dut=os.path.abspath(a.dut),
                   tb=os.path.abspath(a.tb)), open(os.path.join(a.out, 'split.json'), 'w'), indent=1)
    print('%d devices on VDD in %d groups; %s' % (sum(groups.values()), len(groups),
                                                   ', '.join('%s %d' % kv for kv in groups.most_common(12))))


def report(a):
    import numpy as np
    from sram_tb import read_raw
    meta = json.load(open(os.path.join(a.out, 'tb.json')))
    names, d = read_raw(os.path.join(a.out, 'tb.raw'))
    col = {n: i for i, n in enumerate(names)}
    t = d[:, col['time']] * 1e9
    vdd, T = meta['vdd'], meta['period_ns']
    w0 = T * (0.5 + meta.get('setup_frac', 0.5)) / 2
    tk, ops = meta['tk_ns'], meta['ops']
    sources = [n for n in names if n.startswith('i(vg_')] + ['i(v%s)' % s.lower() for s in meta['supplies']]
    if 'i(vtiehi)' in col:
        sources.append('i(vtiehi)')
    per = {}
    for src in sources:
        cur = -d[:, col[src]]
        cum = np.concatenate([[0.0], np.cumsum(0.5 * (cur[1:] + cur[:-1]) * np.diff(t) * 1e-9)]) * vdd
        g = src[len('i(vg_'):-1] if src.startswith('i(vg_') else src[3:-1]
        per[g] = (lambda c: (lambda t1, t2: float(np.interp(t2, t, c) - np.interp(t1, t, c))))(cum)
    by_op = collections.defaultdict(lambda: collections.defaultdict(list))
    for k, op in enumerate(ops):
        if k < 2 or tk[k] - w0 + T > t[-1]:
            continue
        # Two ports: the kind of a cycle is that of each port, `read|nop` as the scoreboard names it.
        kind = '|'.join(q['op'] for q in op['ports']) if 'ports' in op else op['op']
        for g, e in per.items():
            by_op[kind][g].append(e(tk[k] - w0, tk[k] - w0 + T) * 1e12)
    out = {}
    for op, gs in by_op.items():
        mean = {g: sum(v) / len(v) for g, v in gs.items()}
        out[op] = dict(n=len(next(iter(gs.values()))), total_pj=round(sum(mean.values()), 4),
                       groups_pj={g: round(v, 4) for g, v in sorted(mean.items(), key=lambda kv: -kv[1])})
    json.dump(out, open(os.path.join(a.out, 'energy_split.json'), 'w'), indent=1)
    for op in sorted(out):
        o = out[op]
        print('%s (%d cycles): %.3f pJ' % (op, o['n'], o['total_pj']))
        for g, v in list(o['groups_pj'].items())[:a.top]:
            print('  %-24s %8.3f  %5.1f %%' % (g, v, 100 * v / o['total_pj']))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest='cmd', required=True)
    p = sub.add_parser('prepare')
    p.add_argument('dut')
    p.add_argument('tb')
    p.add_argument('out')
    p.add_argument('--depth', type=int, default=6)
    p.add_argument('--by-gate', action='store_true', help='label an unnamed node by the named gate inputs of its stack (u:<stem>)')
    r = sub.add_parser('report')
    r.add_argument('out')
    r.add_argument('--top', type=int, default=30)
    a = ap.parse_args()
    {'prepare': prepare, 'report': report}[a.cmd](a)


if __name__ == '__main__':
    main()
