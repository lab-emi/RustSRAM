#!/usr/bin/env python3
"""Vendor-reported numbers of an SRAM macro from its Liberty file (reference only, not a baseline).

usage: liberty_ref.py <file.lib> [--clk A_CLK] [--dout A_DOUT] [--slew 0.04] [--load 0.005]
Prints JSON: area, cell_leakage_power (nW), clock-to-output rise/fall interpolated at (input transition, load),
min clock pulse width, and the clock-pin internal_power (pJ per clock edge) of every `when` condition.
A regular-expression reader for the structure of the IHP SRAM Liberty files, not a general Liberty parser.
"""
import argparse, json, re


def block(text, start):
    i = text.index('{', start)
    depth, j = 1, i + 1
    while depth:
        c = text[j]
        depth += (c == '{') - (c == '}')
        j += 1
    return text[i + 1:j - 1]


def table(body, name):
    m = re.search(name + r'\s*\(([^)]*)\)\s*\{', body)
    if not m:
        return None
    b = block(body, m.start())
    idx = [[float(x) for x in g.split(',')] for g in re.findall(r'index_\d\s*\(\s*"([^"]*)"', b)]
    vals = [[float(x) for x in row.split(',')] for row in re.findall(r'"([^"]*)"', b[b.index('values'):])]
    return idx, vals


def interp2(idx, vals, x, y):
    import bisect
    def seg(a, v):
        k = min(max(bisect.bisect_right(a, v) - 1, 0), len(a) - 2)
        return k, (v - a[k]) / (a[k + 1] - a[k])
    if len(idx) == 1:                     # one-dimensional table over the load
        j, fy = seg(idx[0], y)
        row = vals[0]
        return row[j] * (1 - fy) + row[j + 1] * fy
    i, fx = seg(idx[0], x)
    j, fy = seg(idx[1], y)
    return (vals[i][j] * (1 - fx) * (1 - fy) + vals[i + 1][j] * fx * (1 - fy) +
            vals[i][j + 1] * (1 - fx) * fy + vals[i + 1][j + 1] * fx * fy)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('lib')
    ap.add_argument('--clk', default='A_CLK')
    ap.add_argument('--dout', default='A_DOUT')
    ap.add_argument('--slew', type=float, default=0.04)
    ap.add_argument('--load', type=float, default=0.005)
    a = ap.parse_args()
    t = open(a.lib).read()
    out = {'file': a.lib}
    out['area_um2'] = float(re.search(r'\barea\s*:\s*([0-9.]+)', t).group(1))
    out['cell_leakage_power_nw'] = float(re.search(r'(?m)^\s*cell_leakage_power\s*:\s*([0-9.eE+-]+)', t).group(1))
    for k in ('nom_voltage', 'nom_temperature'):
        out[k] = float(re.search(k + r'\s*:\s*([0-9.eE+-]+)', t).group(1))
    m = re.search(r'bus\s*\(\s*%s\s*\)' % re.escape(a.dout), t)
    if m:
        b = block(t, m.start())
        for name in ('cell_rise', 'cell_fall', 'rise_transition', 'fall_transition'):
            tb = table(b, name)
            if tb:
                out[name + '_ns'] = round(interp2(tb[0], tb[1], a.slew, a.load), 4)
                out[name + '_table_range_ns'] = [min(map(min, tb[1])), max(map(max, tb[1]))]
        out['table_point'] = dict(input_transition_ns=a.slew, load_pf=a.load)
    m = re.search(r'pin\s*\(\s*%s\s*\)' % re.escape(a.clk), t)
    if m:
        b = block(t, m.start())
        mp = re.search(r'min_pulse_width.*?values\s*\(\s*"([^"]*)"', b, re.S)
        if mp:
            out['min_pulse_width_ns'] = float(mp.group(1).split(',')[0])
        en = {}
        for mm in re.finditer(r'internal_power\s*\(\s*\)\s*\{', b):
            ib = block(b, mm.start())
            w = re.search(r'when\s*:\s*"([^"]*)"', ib)
            r = re.search(r'rise_power[^{]*\{\s*values\s*\(\s*"?([0-9.eE+-]+)', ib)
            if w and r:
                en[re.sub(r'\s+', ' ', w.group(1).strip())] = float(r.group(1))
        out['clock_internal_power_pj'] = en
    print(json.dumps(out, indent=1))


main()
