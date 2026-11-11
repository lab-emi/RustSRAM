#!/usr/bin/env python3
"""Effective gate capacitance of every transistor size of a prepared netlist, measured in ngspice.

  gate_cap.py --dut <prepared dir (dut.spice, models.spice)> --corner slow|typ|fast --out <dir>

For each model card (one per transistor type and size) one instance with the junction geometry of its first
occurrence in the netlist is driven at the gate by a full-swing ramp (off -> on, 200 ps) while the channel
terminals are held; the gate charge is the time integral of the gate source current:
    C = |Q(on) - Q(off)| / VDD
  on   : both channel terminals on the transistor's own rail (NMOS 0, PMOS VDD)         -> full channel charge
  half : one terminal on its own rail, the other on the opposite rail                     -> saturated channel
  off  : both terminals on the opposite rail (gate never exceeds them)                    -> overlap and fringe only
  pass : mean of half and off (an access transistor between a precharged line and a node at either level)
Used by cone_netlist.py as the load that a removed transistor leaves on a kept node.
Writes <out>/gatecap.spice, gatecap.log and gatecap.json {"corner", "vdd", "models": {name: {on_fF, half_fF, off_fF, pass_fF}}}.
"""
import argparse, json, os, re, subprocess, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from sram_tb import CORNERS, PDK


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dut', required=True)
    ap.add_argument('--corner', required=True, choices=list(CORNERS))
    ap.add_argument('--out', required=True)
    a = ap.parse_args()
    lib, vdd, temp = CORNERS[a.corner]
    first = {}
    for line in open(os.path.join(a.dut, 'dut.spice')):
        if line[:1] == 'N':
            t = line.split()
            first.setdefault(t[5], ' '.join(t[6:]))
    os.makedirs(a.out, exist_ok=True)
    dut = os.path.abspath(a.dut)
    L = ['* effective gate capacitance per transistor size, corner %s' % a.corner,
         '.lib %s/libs.tech/ngspice/models/cornerMOSlv.lib %s' % (PDK, lib),
         '.include %s/models.spice' % dut,
         '.option temp=%g tnom=27 reltol=1e-4 abstol=1e-15 chgtol=1e-19 method=trap' % temp,
         'Vhi hi 0 %g' % vdd]
    meas, names = [], sorted(first)
    for i, m in enumerate(names):
        isn = m.startswith('n')
        own, opp, bulk = ('0', 'hi', '0') if isn else ('hi', '0', 'hi')
        g0, g1 = (0, vdd) if isn else (vdd, 0)
        for cond, (d, s) in (('on', (own, own)), ('half', (opp, own)), ('off', (opp, opp))):
            k = '%d_%s' % (i, cond)
            L.append('Vg%s g%s 0 PWL(0 %g 100p %g 300p %g 600p %g)' % (k, k, g0, g0, g1, g1))
            L.append('N%s %s g%s %s %s %s %s' % (k, d, k, s, bulk, m, first[m]))
            meas.append('meas tran q%s integ i(Vg%s) from=50p to=550p' % (k, k))
    L += ['.control', 'pre_osdi %s/libs.tech/ngspice/osdi/psp103.osdi' % PDK, 'tran 1p 600p'] + meas + ['quit', '.endc', '.end']
    open(os.path.join(a.out, 'gatecap.spice'), 'w').write('\n'.join(L) + '\n')
    subprocess.run(['ngspice', '-b', 'gatecap.spice', '-o', 'gatecap.log'], cwd=a.out, stdin=subprocess.DEVNULL,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=600)
    q = {}
    for line in open(os.path.join(a.out, 'gatecap.log')):
        mm = re.match(r'^q(\d+)_(on|half|off)\s*=\s*(\S+)', line)
        if mm:
            q[(int(mm.group(1)), mm.group(2))] = abs(float(mm.group(3)))
    out = {}
    for i, m in enumerate(names):
        try:
            c = {k: q[(i, k)] / vdd * 1e15 for k in ('on', 'half', 'off')}
        except KeyError:
            sys.exit('no result for %s (see %s/gatecap.log)' % (m, a.out))
        out[m] = dict(on_fF=round(c['on'], 5), half_fF=round(c['half'], 5), off_fF=round(c['off'], 5),
                      pass_fF=round((c['half'] + c['off']) / 2, 5))
    json.dump(dict(corner=a.corner, vdd=vdd, temp=temp, models=out), open(os.path.join(a.out, 'gatecap.json'), 'w'), indent=1)
    for m in names:
        print(m, out[m])


main()
