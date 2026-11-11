#!/usr/bin/env python3
"""Flatten a SPICE/CDL netlist from a top subcircuit and count devices per (kind, model, W, L).

usage: spice_devcount.py <netlist> <top|-> [--json out.json]
  top '-' : the file is already flat (devices at top level or in the single subckt).
MOS devices are counted per finger: a CDL device with ng=N (w = total width, the convention of this PDK) and m=M
counts as N*M fingers of width w/N, which is what a layout extractor without device merging reports.
Counting only; no electrical check.
"""
import sys, re, json, collections

def num(s):
    s = s.strip().lower()
    m = re.match(r'^([-+0-9.e]+)(meg|[afpnumkgt])?', s)
    if not m: raise ValueError(s)
    sc = {'a':1e-18,'f':1e-15,'p':1e-12,'n':1e-9,'u':1e-6,'m':1e-3,'k':1e3,'meg':1e6,'g':1e9,'t':1e12,None:1}[m.group(2)]
    return float(m.group(1))*sc

def read(path):
    lines = []
    for raw in open(path, errors='replace'):
        l = raw.rstrip('\n')
        if not l.strip() or l.lstrip().startswith('*'): continue
        if l.startswith('+'): lines[-1] += ' ' + l[1:]
        else: lines.append(l)
    return lines

def parse(path):
    subs = {}; cur = None; top = []
    for l in read(path):
        t = l.split()
        k = t[0].lower()
        if k == '.subckt': cur = t[1]; subs[cur] = []; continue
        if k == '.ends': cur = None; continue
        if k.startswith('.'): continue
        (subs[cur] if cur else top).append(t)
    return subs, top

widths = collections.Counter()
def count(subs, body, mult, acc, memo):
    for t in body:
        c = t[0][0].upper()
        params = {a.split('=')[0].lower(): a.split('=')[1] for a in t if '=' in a}
        pos = [a for a in t[1:] if '=' not in a and a != '/']
        if c == 'X':
            name = pos[-1]
            if name in subs:
                if name not in memo:
                    sub = collections.Counter(); w0 = dict(widths); count(subs, subs[name], 1, sub, memo)
                    memo[name] = (sub, {k: widths[k]-w0.get(k, 0) for k in widths})
                    for k, v in memo[name][1].items(): widths[k] -= v
                for k, v in memo[name][0].items(): acc[k] += v*mult
                for k, v in memo[name][1].items(): widths[k] += v*mult
                continue
            c = 'M' if 'mos' in name.lower() else 'X'   # magic writes MOS as X<n> ... <model>
            model = name
        elif c == 'M': model = pos[4]
        elif c in 'RC': model = pos[2] if len(pos) > 2 and not re.match(r'^[-+0-9.]', pos[2]) else c.lower()+'_plain'
        else: model = pos[-1]
        if c == 'M':
            w = num(params.get('w', '0')); l = num(params.get('l', '0')); m = int(float(params.get('m', '1')))
            ng = int(float(params.get('ng', params.get('nf', '1'))))
            key = ('M', model, round(w/ng*1e9), round(l*1e9), 1); mult_dev = mult*m*ng
            acc[key] += mult_dev; widths[model] += mult_dev*w/ng; continue
        elif c == 'C': key = ('C', model, 0, 0, 1)
        else: key = (c, model, 0, 0, 1)
        acc[key] += mult

def main():
    path, top = sys.argv[1], sys.argv[2]
    subs, toplevel = parse(path)
    acc = collections.Counter(); memo = {}
    if top == '-':
        body = toplevel if toplevel else next(iter(subs.values()))
        if len(subs) == 1 and not [t for t in toplevel if t[0][0].upper() in 'MXRC']: body = next(iter(subs.values()))
    else: body = subs[top]
    count(subs, body, 1, acc, memo)
    tot = collections.Counter()
    for (c, model, w, l, m), v in acc.items(): tot[(c, model)] += v
    out = {'file': path, 'top': top,
           'totals': {f'{c}:{m}': v for (c, m), v in sorted(tot.items())},
           'total_width_um': {k: round(v*1e6, 3) for k, v in sorted(widths.items())},
           'mos_fingers_by_size': {f'{model} wf={w}n l={l}n': v for (c, model, w, l, m), v in sorted(acc.items()) if c == 'M'}}
    if '--json' in sys.argv: json.dump(out, open(sys.argv[sys.argv.index('--json')+1], 'w'), indent=1)
    print(json.dumps(out, indent=1))
main()
