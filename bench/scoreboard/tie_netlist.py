#!/usr/bin/env python3
"""A prepared netlist with some internal nodes tied to a rail: for compiled macros only.

  tie_netlist.py --dut <prepared dir> --ties <file.json> --set <key> --out <dir>

A read of a compiled macro ends when every bit has reported, so every output depends on every bit slice and the
cone of a few outputs (bench/prebuilt/scripts/cone_netlist.py) is the whole macro. The generator names what to tie
so that the bits outside the cone count as done (`<name>.ties.json` beside the layout: per number of kept outputs
the nets and their levels, from `rustsram_gen::sram::critical_path`). This script applies them:
  * a transistor with a channel terminal on a tied net is removed (it belongs to the gate that drove the net);
  * everywhere else the net becomes the rail: a gate on it sees a constant, a capacitor to it goes to the rail.
The cone script then drops the slices of those bits, since nothing they compute is used. The names are those of the
labelled layout (nodemap.tsv of prep_netlist.py translates them).
What this assumes is checked in two places: `tests/sram_reduction.rs` of rustsram-verify (the same reduction against
the whole macro: the kept outputs within 0.5 %), and a run of the untied netlist on a small macro (campaign.py).
"""
import argparse, json, os, shutil, sys


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dut', required=True)
    ap.add_argument('--ties', required=True)
    ap.add_argument('--set', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--supply', default='VDD')
    ap.add_argument('--ground', default='VSS')
    a = ap.parse_args()
    ties = json.load(open(a.ties))[a.set]['ties']
    label = {}
    for line in open(os.path.join(a.dut, 'nodemap.tsv')):
        node, _, name = line.rstrip('\n').partition('\t')
        label[name] = node
    rail = {}
    for name, high in ties:
        if name not in label:
            sys.exit('%s is not a node of the netlist' % name)
        rail[label[name]] = a.supply if high else a.ground
    out, removed, gates, caps = [], 0, 0, 0
    for line in open(os.path.join(a.dut, 'dut.spice')):
        line = line.rstrip('\n')
        c = line[:1]
        if c == 'N':
            t = line.split()
            if t[1] in rail or t[3] in rail:
                removed += 1
                continue
            if t[2] in rail:
                gates += 1
                t[2] = rail[t[2]]
            out.append(' '.join(t))
        elif c in 'CR':
            t = line.split()
            x, y = rail.get(t[1], t[1]), rail.get(t[2], t[2])
            if (t[1] in rail or t[2] in rail):
                caps += 1
                if x == y or c == 'R':
                    continue
            out.append(' '.join([t[0], x, y] + t[3:]))
        else:
            out.append(line)
    os.makedirs(a.out, exist_ok=True)
    out[0] += ' | %d nets tied' % len(rail)
    open(os.path.join(a.out, 'dut.spice'), 'w').write('\n'.join(out) + '\n')
    for fn in ('models.spice', 'pins.json', 'nodemap.tsv', 'prep.json'):
        if os.path.exists(os.path.join(a.dut, fn)):
            shutil.copy(os.path.join(a.dut, fn), os.path.join(a.out, fn))
    info = dict(source=os.path.abspath(a.dut), set=a.set, tied=len(rail), driver_transistors_removed=removed,
                gates_on_tied_nets=gates, capacitors_and_resistors_on_tied_nets=caps,
                nets=[[n, bool(h)] for n, h in ties])
    json.dump(info, open(os.path.join(a.out, 'tie.json'), 'w'), indent=1)
    print(json.dumps({k: v for k, v in info.items() if k != 'nets'}))


main()
