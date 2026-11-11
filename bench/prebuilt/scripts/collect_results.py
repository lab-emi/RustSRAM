#!/usr/bin/env python3
"""Assemble baseline/results.json from the run directories (only numbers that exist in runs/ are reported).

usage: collect_results.py [--out results.json]
Per macro (name -> run prefix, see MACROS): extraction record, device-count comparison with the CDL, netgen LVS,
area, vendor Liberty numbers, and for each netlist variant (whole macro, cone4, cone2, ...) every finished run:
period scan at the slow corner, clock-to-output, energy, leakage (idle tail and DC operating point), cost.
Comparisons of reduced runs with whole-macro runs (compare_runs.py output, runs/compare/*.json) are included.
A quantity without a finished run is written as the string "unverified: <reason>".
"""
import argparse, glob, json, os, re

B = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
R = os.path.join(B, 'runs')
MACROS = {'RM_IHPSG13_1P_64x64_c2_bm_bist': dict(prefix='1p64x64', words=64, bits=64),
          'RM_IHPSG13_2P_64x32_c2': dict(prefix='2p64x32', words=64, bits=32)}
LIBSUF = {'slow': 'slow_1p08V_125C', 'typ': 'typ_1p20V_25C', 'fast': 'fast_1p32V_m55C'}
VARIANTS = ['', '_cone4', '_cone2', '_prelayout0_cone4']


def load(p):
    try:
        return json.load(open(p)) if os.path.exists(p) else None
    except ValueError:
        return None


def timefile(p):
    if not os.path.exists(p):
        return None
    t = open(p).read()
    m1 = re.search(r'Elapsed \(wall clock\) time.*: (\S+)', t)
    m2 = re.search(r'Maximum resident set size \(kbytes\): (\d+)', t)
    return dict(wall_clock=m1.group(1) if m1 else None, peak_rss_mib=round(int(m2.group(1)) / 1024, 1) if m2 else None)


def leak_dc(d):
    log = os.path.join(d, 'leak.log')
    if not os.path.exists(log):
        return None
    cur = {}
    for line in open(log):
        m = re.match(r'\s*i\((v\w+)\)\s*=\s*(\S+)', line)
        if m:
            cur[m.group(1)] = float(m.group(2))
    if not cur:
        return dict(status='unverified: operating point did not print currents (see leak.log)')
    meta = load(os.path.join(d, 'tb.json'))
    tot = -sum(cur.values())
    out = dict(total_ua=round(tot * 1e6, 5), power_uw=round(tot * meta['vdd'] * 1e6, 5),
               per_source_ua={k: round(-v * 1e6, 5) for k, v in cur.items()})
    out.update(timefile(os.path.join(d, 'leak.time')) or {})
    return out


def run_record(d):
    r = load(os.path.join(d, 'result.json'))
    if not r:
        return None
    e = dict(run=os.path.relpath(d, B), corner=r.get('corner'), period_ns=r.get('period_ns'), completed=r.get('completed'),
             **{'pass': r.get('pass')}, functional_pass=r.get('functional_pass'), errors=r.get('errors'),
             cycles_checked=r.get('cycles_checked'), reads_checked=r.get('reads_checked'),
             internal_check=r.get('internal_check'), verilog_oracle=r.get('verilog_oracle'),
             tcq_rise_ns=r.get('tcq_rise_ns'), tcq_fall_ns=r.get('tcq_fall_ns'),
             liberty_tcq_ns=r.get('liberty_tcq_ns'), reads_settled_at_liberty_tcq=r.get('reads_settled_at_liberty_tcq'),
             energy_pj=r.get('energy_pj'), energy_minus_leakage=r.get('energy_minus_leakage'),
             energy_window_contains_access=r.get('energy_window_contains_access'),
             leakage_idle_tail_uw=r.get('leakage_tail_uw'), leakage_idle_tail_windows_uw=r.get('leakage_tail_windows_uw'),
             reduced=r.get('reduced'), wall_clock=r.get('wall_clock'), peak_rss_mib=r.get('peak_rss_mib'),
             wall_s_per_cycle=r.get('wall_s_per_cycle'), error=r.get('error'))
    lk = leak_dc(d)
    if lk:
        e['leakage_dc_operating_point'] = lk
    return {k: v for k, v in e.items() if v is not None}


def scan(points):
    """Shortest passing period: the smallest period such that it and every larger period that was run pass."""
    pts = sorted((p for p in points if p.get('completed')), key=lambda p: p['period_ns'])
    shortest = None
    for p in reversed(pts):
        if p.get('pass'):
            shortest = p['period_ns']
        else:
            break
    failing = [p['period_ns'] for p in pts if not p.get('pass')]
    lf = max(failing) if failing else None
    return dict(shortest_passing_ns=shortest, longest_failing_ns=lf,
                resolution_ns=round(shortest - lf, 4) if shortest and lf and lf < shortest else None,
                periods_run=[dict(period_ns=p['period_ns'], **{'pass': p.get('pass')}, errors=p.get('errors'),
                                  tcq_max_ns=max((p.get('tcq_rise_ns') or {}).get('max', 0),
                                                 (p.get('tcq_fall_ns') or {}).get('max', 0)) or None) for p in pts])


def variant(pre, var):
    out = {}
    for c in ('slow', 'typ', 'fast'):
        runs = [run_record(d) for d in sorted(glob.glob(os.path.join(R, '%s%s_%s' % (pre, var, c), 'T*')))]
        runs = [r for r in runs if r]
        if runs:
            out[c] = dict(runs=runs)
            if len(runs) > 1 or c == 'slow':
                out[c]['period_scan'] = scan(runs)
    for d in sorted(glob.glob(os.path.join(R, '%s%s_trial*' % (pre, var), 'T*'))):
        r = run_record(d)
        if r:
            out.setdefault('trial_stimulus', []).append(r)
    dirs = [pre + '_dut'] if var == '' else [pre + var + '_dut'] + ['%s%s_%s_dut' % (pre, var, c) for c in ('slow', 'typ', 'fast')]
    for dn in dirs:
        for tag in (('prep.json',) if var == '' else ('cone.json', 'reduce.json')):
            j = load(os.path.join(R, dn, tag))
            if j:
                j.pop('removed_output_pins', None)
                j.pop('frozen_word_lines', None)
                out.setdefault('netlists', {})[dn + '/' + tag] = j
    return out


def macro(name, info):
    pre = info['prefix']
    out = {}
    ex = os.path.join(R, pre + '_magic_flat')
    out['extraction'] = dict(tool='magic flat extract + ext2spice (C to substrate and coupling, cthresh 0; no wire R)',
                             **(timefile(os.path.join(ex, 'magic.time')) or {}))
    a, b = load(os.path.join(R, pre + '_devcount', 'cdl.json')), load(os.path.join(R, pre + '_devcount', 'magic_flat.json'))
    if a and b:
        ka, kb = a['mos_fingers_by_size'], b['mos_fingers_by_size']
        out['device_count_vs_cdl'] = dict(cdl=a['totals'], layout={k: v for k, v in b['totals'].items() if not k.startswith('C')},
                                          size_classes=len(set(ka) | set(kb)),
                                          size_classes_differing=sum(1 for k in set(ka) | set(kb) if ka.get(k, 0) != kb.get(k, 0)),
                                          total_width_um=dict(cdl=a['total_width_um'], layout=b['total_width_um']))
    ng = os.path.join(R, pre + '_netgen', 'comp.out')
    if os.path.exists(ng):
        t = open(ng, errors='replace').read()
        out['netgen_lvs'] = dict(verdict=[l.strip() for l in t.split('\n') if l.startswith('Netlists') or l.startswith('Final result')
                                          or 'match uniquely' in l][:3],
                                 **(timefile(os.path.join(R, pre + '_netgen', 'netgen.time')) or {}))
    else:
        out['netgen_lvs'] = 'unverified: not run'
    out['area'] = load(os.path.join(R, 'area', name + '.json'))
    lib = {c: load(os.path.join(R, 'liberty', '%s_%s.json' % (pre, s))) for c, s in LIBSUF.items()}
    out['liberty_vendor_reported'] = {c: (dict(tcq_rise_ns=l.get('cell_rise_ns'), tcq_fall_ns=l.get('cell_fall_ns'),
                                               leakage_uw=l['cell_leakage_power_nw'] / 1e3, area_um2=l['area_um2'],
                                               min_pulse_width_ns=l.get('min_pulse_width_ns'),
                                               clock_internal_power_pj=l.get('clock_internal_power_pj'))
                                          if l else None) for c, l in lib.items()}
    for var in VARIANTS:
        v = variant(pre, var)
        key = 'whole_macro' if var == '' else var[1:]
        if v:
            out[key] = v
        elif var == '':
            out[key] = 'unverified: no finished whole-macro run'
    comp = {}
    for p in sorted(glob.glob(os.path.join(R, 'compare', pre + '_*.json'))):
        j = load(p)
        if j:
            if 'energy' in j:
                j['energy'] = {k: v for k, v in j['energy'].items() if k != 'per_cycle'}
            j.pop('per_cycle', None)
            comp[os.path.basename(p)[:-5]] = j
    if comp:
        out['reduced_vs_whole'] = comp
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--out', default=os.path.join(B, 'results.json'))
    a = ap.parse_args()
    res = dict(pdk=dict(name='IHP-Open-PDK ihp-sg13g2', tag='v0.3.0', commit='5cccb161f7492697cfa52eb14dc03beb00bdca9e'),
               tools=dict(magic='8.3.685', ngspice='47 (KLU, OSDI psp103)', netgen='1.5.325', klayout='0.30.12', iverilog='used as oracle'),
               corners=dict(slow='mos_ss 1.08 V 125 C', typ='mos_tt 1.20 V 25 C', fast='mos_ff 1.32 V -55 C'),
               macros={n: macro(n, i) for n, i in MACROS.items()})
    big = load(os.path.join(R, 'area', 'RM_IHPSG13_1P_8192x32_c4.json'))
    bigdev = load(os.path.join(R, '1p8192x32_devcount', 'cdl.json'))
    res['macros']['RM_IHPSG13_1P_8192x32_c4'] = dict(
        area=big, cdl_device_count=(bigdev or {}).get('totals'),
        extraction='unverified: not run (needs the host scale lock, estimated 13-16 GiB)',
        simulation='unverified: not run')
    mc = {}
    for c in ('slow', 'typ', 'fast'):
        r = load(os.path.join(R, 'bitcell_mc_' + c, 'result.json'))
        if r:
            mc[c] = r
    res['bitcell_mismatch_monte_carlo'] = mc or 'unverified: not run'
    tr = run_record(os.path.join(R, 'trial_typ_8ns'))
    if tr:
        res['whole_macro_trial_typ_8ns'] = tr
    notes = load(os.path.join(B, 'cfg', 'notes.json'))
    if notes:
        res.update(notes)
    json.dump(res, open(a.out, 'w'), indent=1)
    print('wrote', a.out)


main()
