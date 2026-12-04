#!/usr/bin/env python3
"""The scoreboard as a table: docs/scoreboard.md from bench/scoreboard/results/*.json.

  table.py [--out docs/scoreboard.md] [--series <suffix>]

`--series d5`: the compiled side is the series of results named rs_1p_<size>d5 (an experiment measured by the same
campaign, e.g. the drawn periphery), written to docs/scoreboard_<suffix>.md; a size without such a result is
unverified, never filled in from another design. `--series d6,d7`: results of either series, the later one of
the list where a size has both (written to docs/scoreboard_d6_d7.md).

One row per prebuilt one-port macro of the PDK and metric of the development plan. A number that was not
measured is `unverified`, never a win. A loss needs an entry in decisions.json ({"<words>x<bits>": {"<metric>":
{"reason": ..., "decision": ...}}}); without one it is listed as undecided, and phase 1B is not closed.
"""
import argparse, glob, json, os

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..'))
SIZES = ['64x64', '256x8', '256x16', '256x32', '256x48', '256x64', '512x8', '512x16', '512x32', '512x64',
         '1024x8', '1024x16', '1024x32', '1024x64', '2048x64', '4096x8', '4096x16', '8192x32']
CURRENT_1P = 'd6,d7,d8'
CURRENT_2P = 'd10'
SIZES_2P = ['64x22', '64x32', '256x8', '256x16', '256x32', '512x8', '512x16', '512x32', '1024x16', '1024x32']
METRICS = ['area', 'cycle', 'read_energy', 'write_energy', 'leakage_typ', 'leakage_fast']
TITLES = dict(area='Area (um2)', cycle='Shortest cycle, slow corner (ns)', read_energy='Read energy, typical (pJ)',
              write_energy='Write energy, typical (pJ)', leakage_typ='Leakage, typical (uW)',
              leakage_fast='Leakage, fast (uW)')


def load(series=''):
    out, rank = {}, {}
    suffixes = series.split(',') if series else ['']
    for f in sorted(glob.glob(os.path.join(HERE, 'results', '*.json'))):
        r = json.load(open(f))
        key = ('2p:%dx%d' if r.get('ports') == 2 else '%dx%d') % (r['words'], r['bits'])
        order = 0
        if r['side'] == 'compiled':
            # Experiments measured with the same campaign (another name, e.g. rs_1p_256x8h) are not
            # the scoreboard's macro of that size, unless their series is asked for.
            names = [('rs_1p_%dx%d%s' % (r['words'], r['bits'], x), 'rs_2p_%dx%d%s' % (r['words'], r['bits'], x))
                     for x in suffixes]
            hits = [i for i, n in enumerate(names) if r.get('name') in n]
            if not hits:
                continue
            order = hits[0]
            if rank.get((key, 'compiled'), -1) > order:
                continue
            rank[(key, 'compiled')] = order
        out.setdefault(key, {})[r['side']] = r
    return out


def value(r, metric):
    """(number or None, note)"""
    if r is None:
        return None, ''
    try:
        if metric == 'area':
            return r['area_um2'], '%g x %g' % tuple(r['outline_um'])
        if metric == 'cycle':
            s = r['slow']
            if s['shortest_passing_ns'] is None:
                return None, 'no passing period'
            if s['longest_failing_ns'] is not None:
                return s['shortest_passing_ns'], 'fails at %s' % s['longest_failing_ns']
            # The scan reaches down to the clock-to-output delay: a shorter period cannot be read at all.
            return s['shortest_passing_ns'], 'clock to output %.2f' % s['clock_to_output_ns']
        if metric in ('read_energy', 'write_energy'):
            e = r['typ']['energy']
            if not e['both_pass']:
                return None, r['typ'].get('energy_method') or 'a run of the pair fails'
            # Two ports: an access of the first port while the second is idle.
            kind = metric.split('_')[0] + ('|nop' if r.get('ports') == 2 else '')
            return e['whole_macro_energy_pj'][kind]['mean'], ''
        corner = metric.split('_')[1]
        return r['leakage']['corners'][corner]['total_uw'], ''
    except (KeyError, TypeError):
        return None, ''


def fmt(v):
    if v is None:
        return 'unverified'
    return ('%.0f' if v >= 1000 else '%.2f' if v >= 10 else '%.3f') % v


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--out')
    ap.add_argument('--two-port', action='store_true', help='the two-port macros (docs/scoreboard_2p.md)')
    ap.add_argument('--series', default=None,
                    help='suffix of an experiment series of compiled results (e.g. d5), a list (d6,d7), or `std` '
                         'for the results under the scoreboard\'s own names; default: the current design')
    a = ap.parse_args()
    two = a.two_port
    # The current design: the drawn periphery (docs/drawn-periphery.md) for both one-port (d6,d7,d8) and
    # two-port (d10) macros. The standard-cell periphery results under the scoreboard's own names
    # (`rs_1p_<size>`, `rs_2p_<size>`) are generated with `--series std`.
    official = a.series is None
    if official:
        a.series = CURRENT_2P if two else CURRENT_1P
    elif a.series == 'std':
        a.series = ''
        a.out = a.out or os.path.join(ROOT, 'docs', 'scoreboard%s_standard_cell.md' % ('_2p' if two else ''))
    name = 'scoreboard' + ('_2p' if two else '') + ('' if official or not a.series else '_' + a.series.replace(',', '_'))
    a.out = a.out or os.path.join(ROOT, 'docs', name + '.md')
    res = load(a.series)
    sizes = ['2p:' + x for x in SIZES_2P] if two else SIZES
    decisions = {}
    dpath = os.path.join(HERE, 'decisions.json')
    if os.path.exists(dpath):
        decisions = json.load(open(dpath))
    lines = ['# Scoreboard: RustSRAM against the prebuilt %s macros of IHP SG13G2' % ('two-port' if two else 'one-port'), '',
             'Generated by `bench/scoreboard/table.py` from `bench/scoreboard/results/`. Both sides were measured',
             'by `bench/scoreboard/campaign.py` with the scripts of `bench/prebuilt/scripts`: the same extraction',
             '(magic, flat, capacitance only), the same simulator and models, the same corners, the same stimulus',
             '(a compiled macro has no write-through cycle and no BIST interface). Cycle time, energy and leakage',
             'come from reduced netlists (the cone of four and of two outputs, unselected rows frozen), energy and',
             'leakage extended linearly to the word width. Smaller is better in every column. `unverified` means',
             'not measured: it is not a result.', '']
    if official:
        std_doc = 'docs/scoreboard_2p_standard_cell.md' if two else 'docs/scoreboard_standard_cell.md'
        lines += ['**The current design:** the drawn periphery (`docs/drawn-periphery.md`), default for macros',
                  'with a column multiplexer. The standard-cell periphery it replaced is in',
                  f'`{std_doc}`.', '']
    if a.series:
        names = sorted(r['compiled']['name'] for k, r in res.items()
                       if 'compiled' in r and k.startswith('2p:') == two)
        prefix_name = 'rs_2p_' if two else 'rs_1p_'
        lines += ['**Series `%s`:** the compiled side is the results named `%s<size>%s` (%s); the specification of'
                  % (a.series, prefix_name, '|'.join(a.series.split(',')), ', '.join('`%s`' % n for n in names)),
                  'each is `specs/experiments/<name>.toml`. Sizes without such a result are unverified here. The energy',
                  'of a compiled macro is that of its untied netlist (`energy_method` in each result).', '']
    if two:
        lines += ['Two read/write ports on both sides. Energy: a cycle in which the first port reads (or writes) and',
                  'the second is idle. The compiled macro\'s energy comes from a run with every bit present (`untied`).', '']
    counts = collections_counter()
    losses = []
    for metric in METRICS:
        lines += ['## ' + TITLES[metric], '', '| Macro | RustSRAM | Prebuilt | Difference | |', '|---|---|---|---|---|']
        for size in sizes:
            pair = res.get(size, {})
            ours, note_o = value(pair.get('compiled'), metric)
            theirs, note_t = value(pair.get('prebuilt'), metric)
            if ours is None or theirs is None:
                verdict, diff = 'unverified', ''
            else:
                d = ours / theirs - 1.0
                diff = '%+.1f %%' % (100 * d)
                verdict = 'better' if d < 0 else 'equal' if d == 0 else 'worse'
                if verdict == 'worse':
                    losses.append((size, metric, d))
            counts[(metric, verdict)] += 1
            cell = lambda v, n: fmt(v) + (' (%s)' % n if n and v is not None else '')
            lines.append('| %s | %s | %s | %s | %s |' % (size, cell(ours, note_o), cell(theirs, note_t), diff, verdict))
        lines.append('')
    lines += ['## Summary', '', '| Metric | better | equal | worse | unverified |', '|---|---|---|---|---|']
    for metric in METRICS:
        lines.append('| %s | %d | %d | %d | %d |' % (TITLES[metric], counts[(metric, 'better')], counts[(metric, 'equal')],
                                                     counts[(metric, 'worse')], counts[(metric, 'unverified')]))
    lines += ['', '## Losses', '']
    if not losses:
        lines.append('None among the measured numbers.')
    for size, metric, d in losses:
        dec = decisions.get(size, {}).get(metric)
        if dec:
            lines.append('* **%s, %s (%+.1f %%).** %s *Decision:* %s' % (size, TITLES[metric], 100 * d, dec['reason'], dec['decision']))
        else:
            lines.append('* **%s, %s (%+.1f %%).** Undecided: no reason and decision recorded.' % (size, TITLES[metric], 100 * d))
    lines += ['', '## What the prebuilt macros state themselves', '',
              'From the PDK\'s Liberty files, beside the measurement and not used as the baseline.', '',
              '| Macro | Area (um2) | Clock to output, slow (ns) | Read / write energy, typical (pJ) | Leakage, typical / fast (uW) |',
              '|---|---|---|---|---|']
    for size in sizes:
        lib = (res.get(size, {}).get('prebuilt') or {}).get('liberty') or {}
        s, t, f = (lib.get(k) or {} for k in ('slow_1p08V_125C', 'typ_1p20V_25C', 'fast_1p32V_m55C'))
        e = t.get('clock_internal_power_pj') or {}
        num = lambda v, scale=1.0: ('%.3g' % (v * scale)) if isinstance(v, (int, float)) else '-'
        lines.append('| %s | %s | %s | %s / %s | %s / %s |' % (
            size, num(t.get('area_um2')), num(max(s.get('cell_rise_ns', 0), s.get('cell_fall_ns', 0)) or None),
            num(e.get('A_MEN & !A_WEN & A_REN')), num(e.get('A_MEN & A_WEN & !A_REN')),
            num(t.get('cell_leakage_power_nw'), 1e-3), num(f.get('cell_leakage_power_nw'), 1e-3)))
    lines.append('')
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    open(a.out, 'w').write('\n'.join(lines))
    print('wrote %s: %d losses, %d numbers unverified' % (a.out, len(losses), sum(v for (m, k), v in counts.items() if k == 'unverified')))


def collections_counter():
    import collections
    return collections.Counter()


if __name__ == '__main__':
    main()
