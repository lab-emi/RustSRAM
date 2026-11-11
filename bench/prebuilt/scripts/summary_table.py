#!/usr/bin/env python3
"""Print the measured numbers of results.json as short text tables (stdout only).

  summary_table.py [results.json]
One block per macro: area, slow-corner period scan per netlist variant, per-corner clock-to-output / energy /
leakage of every finished run with the vendor Liberty value beside it, reduced-vs-whole comparisons, run cost.
"""
import json, os, sys

B = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def tq(r):
    a, b = (r.get('tcq_rise_ns') or {}), (r.get('tcq_fall_ns') or {})
    return '%s/%s' % (a.get('max', '-'), b.get('max', '-'))


def en(r):
    e = r.get('energy_pj') or {}
    return ' '.join('%s=%.2f(n%d)' % (k, v['mean'], v['n']) for k, v in e.items())


def main():
    res = json.load(open(sys.argv[1] if len(sys.argv) > 1 else os.path.join(B, 'results.json')))
    for name, m in res['macros'].items():
        print('=' * 100)
        print(name)
        a = m.get('area') or {}
        if a:
            print('  area LEF %.2f x %.2f = %.2f um2, %.3f um2/bit' % (a['lef_size_um'][0], a['lef_size_um'][1], a['lef_area_um2'], a['um2_per_bit']))
        dc = m.get('device_count_vs_cdl')
        if dc:
            print('  transistor fingers layout/CDL: %s / %s, size classes differing: %s of %s' % (
                dc['layout'].get('mos_fingers', dc['layout']), dc['cdl'].get('mos_fingers', dc['cdl']),
                dc['size_classes_differing'], dc['size_classes']))
        if isinstance(m.get('netgen_lvs'), dict):
            print('  netgen:', '; '.join(m['netgen_lvs']['verdict']), m['netgen_lvs'].get('wall_clock'), m['netgen_lvs'].get('peak_rss_mib'), 'MiB')
        elif m.get('netgen_lvs'):
            print('  netgen:', m['netgen_lvs'])
        if isinstance(m.get('extraction'), dict):
            print('  extraction: wall %s, peak %s MiB' % (m['extraction'].get('wall_clock'), m['extraction'].get('peak_rss_mib')))
        lib = m.get('liberty_vendor_reported') or {}
        for c, l in lib.items():
            if l:
                p = l.get('clock_internal_power_pj') or {}
                print('  Liberty %-4s tcq r/f %.3f/%.3f ns  leakage %.4f uW  energy pJ: %s' % (
                    c, l['tcq_rise_ns'], l['tcq_fall_ns'], l['leakage_uw'],
                    ' '.join('[%s]=%.2f' % (k.replace(' ', ''), v) for k, v in p.items() if v > 1)))
        for var in ('whole_macro', 'cone4', 'cone2', 'prelayout0_cone4'):
            v = m.get(var)
            if not isinstance(v, dict):
                if v:
                    print('  %s: %s' % (var, v))
                continue
            for c in ('slow', 'typ', 'fast'):
                if c not in v:
                    continue
                ps = v[c].get('period_scan')
                if ps:
                    print('  %-16s %-4s scan: shortest passing %s ns, longest failing %s ns, resolution %s ns  %s' % (
                        var, c, ps['shortest_passing_ns'], ps['longest_failing_ns'], ps['resolution_ns'],
                        ' '.join('%g:%s' % (p['period_ns'], 'P' if p['pass'] else 'F') for p in ps['periods_run'])))
                for r in v[c]['runs']:
                    ic = r.get('internal_check') or {}
                    lk = r.get('leakage_dc_operating_point') or {}
                    print('  %-16s %-4s T=%-5g %s err=%s tcq r/f max %s ns | E pJ %s%s | idle tail %s uW dc %s uW | cells %s oracle %s | %s %s MiB' % (
                        var, c, r['period_ns'], 'PASS' if r.get('pass') else ('FAIL' if r.get('completed') else 'INCOMPLETE'),
                        r.get('errors'), tq(r), en(r), '' if r.get('energy_window_contains_access') else ' (window!)',
                        r.get('leakage_idle_tail_uw'), lk.get('power_uw'), ic.get('ok'), (r.get('verilog_oracle') or {}).get('ok')
                        if isinstance(r.get('verilog_oracle'), dict) else r.get('verilog_oracle'),
                        r.get('wall_clock'), r.get('peak_rss_mib')))
            for r in v.get('trial_stimulus', []):
                lk = r.get('leakage_dc_operating_point') or {}
                print('  %-16s %-4s short stimulus T=%g %s tcq r/f max %s ns | E pJ %s | idle tail %s uW dc %s uW | %s %s MiB' % (
                    var, r.get('corner'), r['period_ns'], 'PASS' if r.get('pass') else 'FAIL', tq(r), en(r),
                    r.get('leakage_idle_tail_uw'), lk.get('power_uw'), r.get('wall_clock'), r.get('peak_rss_mib')))
        for k, c in (m.get('reduced_vs_whole') or {}).items():
            if 'tcq' in c or 'sampled_bits_compared' in c:
                t = c.get('tcq') or {}
                print('  compare %s: sampled bits differing %s of %s; tcq n=%s diff mean %s ps, range %s..%s ps (worst %s %%); energy %s' % (
                    k, c.get('sampled_bits_differing'), c.get('sampled_bits_compared'), t.get('n'), t.get('diff_mean_ps'),
                    t.get('diff_min_ps'), t.get('diff_max_ps'), t.get('rel_diff_worst_pct'),
                    json.dumps((c.get('energy') or {}).get('by_operation'))))
            elif 'whole_macro_energy_pj' in c:
                print('  extrapolated %s (%s T=%g): %s' % (k, c['corner'], c['period_ns'], ' '.join(
                    '%s=%.2f[%.2f..%.2f](n%d)' % (op, v['mean'], v['min'], v['max'], v['n']) for op, v in c['whole_macro_energy_pj'].items())))
    tr = res.get('whole_macro_trial_typ_8ns')
    if tr:
        lk = tr.get('leakage_dc_operating_point') or {}
        print('whole-macro trial typ T=8 (64x64 1P): %s tcq r/f %s | E pJ %s | idle tail %s uW dc %s uW (%s, %s MiB) | cells %s | %s %s MiB' % (
            'PASS' if tr.get('pass') else 'FAIL', tq(tr), en(tr), tr.get('leakage_idle_tail_uw'), lk.get('power_uw'),
            lk.get('wall_clock'), lk.get('peak_rss_mib'), tr.get('internal_check'), tr.get('wall_clock'), tr.get('peak_rss_mib')))
    mc = res.get('bitcell_mismatch_monte_carlo')
    if isinstance(mc, dict):
        for c, r in mc.items():
            print('bit-cell MC %-4s: read SNM nominal %.1f mV, MC %.1f +- %.1f (min %.1f, n %d); hold %.1f / %.1f +- %.1f; read-disturb fails %d, write fails %d' % (
                c, r['snm_read_nom_mv']['mean'], r['snm_read_mc_mv']['mean'], r['snm_read_mc_mv']['sigma'], r['snm_read_mc_mv']['min'],
                r['snm_read_mc_mv']['n'], r['snm_hold_nom_mv']['mean'], r['snm_hold_mc_mv']['mean'], r['snm_hold_mc_mv']['sigma'],
                r['rw_mc']['read_disturb_fails'], r['rw_mc']['write_fails']))


main()
