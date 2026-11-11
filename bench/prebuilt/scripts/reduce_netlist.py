#!/usr/bin/env python3
"""Reduced netlist of an SRAM macro: freeze the bit cells of the rows the stimulus never selects.

  reduce_netlist.py --dut <prepared dir> --keep <wl,wl,...|@result.json> --out <dir> [--frozen pass|cap]
                    [--cap-ff <fF per frozen bit-line contact>] [--supplies VDD,VDDARRAY]

Everything outside the bit cells is kept as extracted (decoders, control, word-line drivers, column circuits,
all wiring capacitance).  A row is identified by its word line (see sram_tb.find_rows); `--keep` lists the word
lines whose cells stay complete (a cell with several word lines, e.g. a two-port cell, stays complete if any of
them is kept), either by node name or as `@<result.json>` of a whole-macro or earlier run, from which
`word_lines.active_in_stimulus` is taken.

A frozen cell loses its two inverters; its storage nodes are tied to the rails in the state the test bench would
have initialised (first node of the pair to VSS, second to the cell supply).
  --frozen pass : the two pass transistors stay (off, gate on the real word line): bit-line junction and overlap
                  capacitance, pass-gate leakage and the word-line gate load are still the extracted devices.
  --frozen cap  : the pass transistors are removed as well and each bit-line contact gets --cap-ff to VSS
                  (for arrays where even the pass transistors are too many).  The value must be measured.
What is exact and what is not: as long as a frozen word line never rises, a frozen cell behaves like the full
cell except for its own leakage (the four inverter transistors are gone) and for the capacitance of the two
storage nodes, which no longer move.  The test bench records the word lines of the frozen rows and the check
fails if one of them rises (`frozen_word_lines_quiet`).  Leakage must not be taken from a reduced netlist.
"""
import argparse, collections, json, os, shutil, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from sram_tb import find_pairs, find_rows


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dut', required=True)
    ap.add_argument('--keep', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--frozen', default='pass', choices=['pass', 'cap'])
    ap.add_argument('--cap-ff', type=float, default=0.0)
    ap.add_argument('--supplies', default='VDD,VDDARRAY')
    a = ap.parse_args()
    supplies = tuple(a.supplies.split(','))
    src = os.path.join(a.dut, 'dut.spice')
    pairs = find_pairs(src, supplies)
    rows = find_rows(src, pairs, supplies)
    low = {w.lower(): w for w in rows}
    if a.keep.startswith('@'):
        keep = json.load(open(a.keep[1:]))['word_lines']['active_in_stimulus']
    else:
        keep = [k for k in a.keep.split(',') if k]
    keep = set(low[k.lower()] for k in keep)
    # a cell stays complete if any of its word lines is kept (a two-port cell has one word line per port)
    kept_cells = set(i for w in keep for i in rows[w])
    frozen_cells = sorted(set(i for w in rows for i in rows[w]) - kept_cells)
    frozen_rows = [w for w in rows if w not in keep and any(i not in kept_cells for i in rows[w])]
    rename, cell_supply = {}, {}
    frozen_nodes = set()
    for i in frozen_cells:
        x, y, sig = pairs[i]
        frozen_nodes |= {x, y}
    # the supply of each frozen cell = source of the PMOS that drives its storage nodes
    for line in open(src):
        if line[:1] == 'N':
            t = line.split()
            if t[5].startswith('plv'):
                for st, rail in ((t[1], t[3]), (t[3], t[1])):
                    if st in frozen_nodes and rail in supplies:
                        cell_supply[st] = rail
    for i in frozen_cells:
        x, y, sig = pairs[i]
        rename[x] = 'VSS'
        rename[y] = cell_supply[y]
    rails = set(supplies) | {'VSS'}
    out, removed, npass, k = [], 0, 0, 0
    capacc = collections.Counter()
    header = None
    with open(src) as f:
        lines = f.read().split('\n')
    body_started = False
    for line in lines:
        c = line[:1]
        if c == 'N':
            t = line.split()
            d, g, s_ = t[1], t[2], t[3]
            if (d in frozen_nodes or s_ in frozen_nodes) and g in frozen_nodes:
                removed += 1                      # inverter transistor of a frozen cell
                continue
            if d in frozen_nodes or s_ in frozen_nodes:
                npass += 1
                if a.frozen == 'cap':
                    bl = s_ if d in frozen_nodes else d
                    capacc[(bl, 'VSS')] += a.cap_ff * 1e-15
                    continue
            t[1:5] = [rename.get(x, x) for x in t[1:5]]
            out.append(' '.join(t))
        elif c == 'C':
            t = line.split()
            x, y = rename.get(t[1], t[1]), rename.get(t[2], t[2])
            if x == y or (x in rails and y in rails and x == y):
                continue
            capacc[(min(x, y), max(x, y))] += float(t[3])
        elif c == 'R':
            t = line.split()
            x, y = rename.get(t[1], t[1]), rename.get(t[2], t[2])
            if x != y:
                out.append('R%s %s %s %s' % (t[0][1:], x, y, t[3]))
        elif line.startswith('.ends'):
            for (x, y), v in sorted(capacc.items()):
                out.append('C%d %s %s %.6g' % (k, x, y, v))
                k += 1
            out.append(line)
        else:
            out.append(line)
    os.makedirs(a.out, exist_ok=True)
    out[0] = out[0] + ' | reduced: %d of %d rows frozen (%s)' % (len(frozen_rows), len(rows), a.frozen)
    open(os.path.join(a.out, 'dut.spice'), 'w').write('\n'.join(out))
    for fn in ('models.spice', 'pins.json', 'nodemap.tsv', 'prep.json'):
        if os.path.exists(os.path.join(a.dut, fn)):
            shutil.copy(os.path.join(a.dut, fn), os.path.join(a.out, fn))
    summary = dict(source=os.path.abspath(a.dut), rows=len(rows), kept_word_lines=sorted(w.lower() for w in keep),
                   frozen_word_lines=sorted(w.lower() for w in frozen_rows), frozen_cells=len(frozen_nodes) // 2,
                   frozen=a.frozen, cap_ff=a.cap_ff, inverter_transistors_removed=removed,
                   pass_transistors_of_frozen_cells=npass, capacitors=k,
                   mos_out=sum(1 for l in out if l[:1] == 'N'))
    json.dump(summary, open(os.path.join(a.out, 'reduce.json'), 'w'), indent=1)
    print(json.dumps({kk: v for kk, v in summary.items() if 'word_lines' not in kk}))


main()
