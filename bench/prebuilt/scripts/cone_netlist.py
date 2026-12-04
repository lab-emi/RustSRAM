#!/usr/bin/env python3
"""Reduced netlist of a macro: only the transistors that can influence a chosen set of output pins.

  cone_netlist.py --dut <prepared dir> --keep-pins A_DOUT_0,A_DOUT_63 --out <dir> --gate-cap <gatecap.json>
                  [--keep-nodes n1,n2 | @file] [--supplies VDD,VDDARRAY] [--grounds VSS,SUB] [--analyze]

--keep-nodes adds internal nodes to the start set (one name per line in @file): with the word lines of a memory
and no pins, the result is the row decoder with everything that times it.

Structure-agnostic (nothing is specific to one macro or to SRAM):
  * nodes are grouped into channel-connected components (CCC): two nodes are in one component if a MOS channel
    or a resistor connects them; supply and ground nodes (and nodes tied to them through resistors only) do not
    connect anything.
  * the kept set starts with the components of --keep-pins and is closed under "the component that drives the
    gate of a kept transistor is kept".  All transistors with a channel terminal in a kept component stay as
    extracted, with all their wiring capacitance.  For a memory this is: the bit slices of the kept outputs
    (bit lines, every cell on them, sense amplifier, write driver, input and output latches) and everything
    shared (clocking, control, address latches, decoders, word-line drivers).
  * a removed transistor whose gate is on a kept node is replaced by a linear capacitor from that node to
    ground, so the kept drivers still see their load.  The value comes from --gate-cap (gate_cap.py: charge
    measured in ngspice per transistor size and corner): 'on' if the transistor has a channel terminal on its
    own rail (logic pull-down / pull-up), else 'pass' (access and pass transistors).
  * capacitors: kept if both ends are kept; a capacitor from a kept node to a removed node goes to ground
    instead (the kept node keeps its total capacitance, the removed node is treated as quiet); the rest is dropped.
  * pins of removed parts stay in the .subckt line; a removed output gets 1 Mohm to ground.
What is lost: coupling from removed aggressors, the non-linearity and Miller effect of removed gate loads, all
supply current of the removed parts (energy and leakage are those of the kept part only; see cone_energy.py).
Writes dut.spice, cone.json (kept pins, counts), and copies models.spice, pins.json, nodemap.tsv, prep.json.
"""
import argparse, collections, json, os, shutil, sys


def parse(path):
    head, mos, caps, res, tail = [], [], [], [], []
    seen_dev = False
    for line in open(path):
        line = line.rstrip('\n')
        c = line[:1]
        if c == 'N':
            mos.append(line.split())
            seen_dev = True
        elif c == 'C':
            caps.append(line.split())
            seen_dev = True
        elif c == 'R':
            res.append(line.split())
            seen_dev = True
        elif not seen_dev:
            head.append(line)
        else:
            tail.append(line)
    return head, mos, caps, res, tail


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dut', required=True)
    ap.add_argument('--keep-pins', default='')
    ap.add_argument('--keep-nodes', default='')
    ap.add_argument('--out')
    ap.add_argument('--gate-cap')
    ap.add_argument('--supplies', default='VDD,VDDARRAY')
    ap.add_argument('--grounds', default='VSS,SUB')
    ap.add_argument('--analyze', action='store_true', help='print the sizes only, write nothing')
    a = ap.parse_args()
    supplies, grounds = a.supplies.split(','), a.grounds.split(',')
    gnd = grounds[0]
    head, mos, caps, res, tail = parse(os.path.join(a.dut, 'dut.spice'))
    pins = json.load(open(os.path.join(a.dut, 'pins.json')))['pins']
    keep_pins = [p for p in a.keep_pins.split(',') if p]
    for p in keep_pins:
        if p not in pins:
            sys.exit('not a pin: ' + p)
    if a.keep_nodes.startswith('@'):
        keep_nodes = [n for n in open(a.keep_nodes[1:]).read().split() if n]
    else:
        keep_nodes = [n for n in a.keep_nodes.split(',') if n]
    if not keep_pins and not keep_nodes:
        sys.exit('nothing to keep: give --keep-pins or --keep-nodes')
    # nodes tied to a rail through resistors only are rails as well
    rails = set(supplies) | set(grounds)
    radj = collections.defaultdict(list)
    for t in res:
        radj[t[1]].append(t[2])
        radj[t[2]].append(t[1])
    stack = list(rails)
    while stack:
        x = stack.pop()
        for y in radj[x]:
            if y not in rails:
                rails.add(y)
                stack.append(y)
    parent = {}

    def find(x):
        r = x
        while parent.get(r, r) != r:
            r = parent[r]
        while parent.get(x, x) != r:
            parent[x], x = r, parent[x]
        return r

    def union(x, y):
        rx, ry = find(x), find(y)
        if rx != ry:
            parent[rx] = ry
    for t in mos:
        if t[1] not in rails and t[3] not in rails:
            union(t[1], t[3])
    for t in res:
        if t[1] not in rails and t[2] not in rails:
            union(t[1], t[2])
    gates_of = collections.defaultdict(set)           # component -> gate nodes of its transistors
    ndev = collections.Counter()
    for t in mos:
        comps = set(find(x) for x in (t[1], t[3]) if x not in rails)
        for c in comps:
            ndev[c] += 1
            if t[2] not in rails:
                gates_of[c].add(t[2])
    known = set(x for t in mos for x in t[1:4])
    for n in keep_nodes:
        if n not in known:
            sys.exit('not a node of a transistor: ' + n)
    kept = set()
    stack = [find(p) for p in keep_pins + keep_nodes]
    while stack:
        c = stack.pop()
        if c in kept:
            continue
        kept.add(c)
        for g in gates_of.get(c, ()):
            cg = find(g)
            if cg not in kept:
                stack.append(cg)

    def is_kept(x):
        return x in rails or find(x) in kept
    keep_mos = [t for t in mos if any(x not in rails and find(x) in kept for x in (t[1], t[3]))]
    comp_sizes = sorted(ndev.values(), reverse=True)
    info = dict(source=os.path.abspath(a.dut), keep_pins=keep_pins, keep_nodes=len(keep_nodes),
                mos_in=len(mos), mos_out=len(keep_mos),
                components=len(ndev), components_kept=sum(1 for c in kept if c in ndev),
                largest_components=comp_sizes[:5], rail_nodes_through_resistors=len(rails) - len(supplies) - len(grounds))
    removed_out, kept_out = [], []
    for p in pins:
        if p in rails:
            continue
        if not is_kept(p) and ndev.get(find(p), 0):
            removed_out.append(p)
    info['removed_driven_pins'] = len(removed_out)
    if a.analyze:
        print(json.dumps(info))
        return
    gc = json.load(open(a.gate_cap))
    add = collections.Counter()                       # kept node -> extra capacitance to ground
    nload = collections.Counter()
    missing = set()
    for t in mos:
        if any(x not in rails and find(x) in kept for x in (t[1], t[3])):
            continue
        g = t[2]
        if g in rails or find(g) not in kept:
            continue
        model = t[5]
        isn = model.startswith('n')
        own = set(grounds) if isn else set(supplies)
        kind = 'on' if (t[1] in own or t[3] in own) else 'pass'
        if model not in gc['models']:
            missing.add(model)
            continue
        add[g] += gc['models'][model][kind + '_fF'] * 1e-15
        nload[kind] += 1
    if missing:
        sys.exit('no gate capacitance for: ' + ' '.join(sorted(missing)))
    out = list(head)
    out[0] += ' | cone of %s (%d of %d transistors)' % (','.join(keep_pins), len(keep_mos), len(mos))
    out += [' '.join(t) for t in keep_mos]
    acc = collections.Counter()
    grounded = dropped = 0
    for t in caps:
        x, y, v = t[1], t[2], float(t[3])
        kx, ky = is_kept(x), is_kept(y)
        if kx and ky:
            acc[(min(x, y), max(x, y))] += v
        elif kx or ky:
            n = x if kx else y
            if n not in rails:
                acc[(min(n, gnd), max(n, gnd))] += v
                grounded += 1
        else:
            dropped += 1
    k = 0
    for (x, y), v in sorted(acc.items()):
        if x != y:
            out.append('C%d %s %s %.6g' % (k, x, y, v))
            k += 1
    for j, (n, v) in enumerate(sorted(add.items())):
        out.append('CG%d %s %s %.6g' % (j, n, gnd, v))
    nres = 0
    for t in res:
        if is_kept(t[1]) and is_kept(t[2]) and not (t[1] in rails and t[2] in rails and t[1] in supplies + grounds
                                                     and t[2] in supplies + grounds):
            out.append(' '.join(t))
            nres += 1
    for j, p in enumerate(removed_out):
        out.append('RT%d %s %s 1e6' % (j, p, gnd))
    out += tail
    os.makedirs(a.out, exist_ok=True)
    open(os.path.join(a.out, 'dut.spice'), 'w').write('\n'.join(out) + '\n')
    for fn in ('models.spice', 'pins.json', 'nodemap.tsv', 'prep.json'):
        if os.path.exists(os.path.join(a.dut, fn)):
            shutil.copy(os.path.join(a.dut, fn), os.path.join(a.out, fn))
    info.update(capacitors_out=k, couplings_to_removed_nodes_grounded=grounded, capacitors_dropped=dropped,
                resistors_out=nres, gate_loads=dict(nload), gate_load_nodes=len(add),
                gate_load_total_fF=round(sum(add.values()) * 1e15, 3), gate_cap=os.path.abspath(a.gate_cap),
                gate_cap_corner=gc.get('corner'), removed_output_pins=removed_out)
    json.dump(info, open(os.path.join(a.out, 'cone.json'), 'w'), indent=1)
    print(json.dumps({kk: v for kk, v in info.items() if kk != 'removed_output_pins'}))


main()
