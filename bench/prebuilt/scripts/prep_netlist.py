#!/usr/bin/env python3
"""Turn the flat magic ext2spice netlist into an ngspice DUT subcircuit.

usage: prep_netlist.py --spice <magic.spice> --ext <top.ext> --top <cell> --out <dir>
                       [--mos direct|wrapper] [--pre-layout 0|1] [--cmin <fF>] [--short-res <ohm>]
                       [--models <sg13g2_moslv_parm.lib>]

What it does (nothing here is specific to one macro):
  * pins   : the "port" lines of the .ext file (duplicates merged), names sanitised:
             A_DIN<17> -> A_DIN_17, VSS! -> VSS.  The default substrate node of magic ("sub") becomes
             the last pin SUB (it is a separate node when the layout carries the DigiBnd marker).
  * nodes  : every internal node gets a short name n<k>; the map is written to nodemap.tsv
             (short name <TAB> magic name) so that bitlines, word lines and storage nodes can be probed.
  * MOS    : --mos direct  (default) one OSDI PSP103 instance per extracted finger,
                 N<k> d g s b <model> w l as ad ps pd nf=1 mult=1 ngcon=2 dta=0 delvto=0 factuo=1
             with one .model card per (type, w, l), generated from the PDK's sg13g2_moslv_parm.lib by
             substituting the instance-dependent identifiers (l, w, ng, pre_layout) of its quoted
             expressions.  This is the third branch of the PDK wrapper subckt sg13_lv_nmos/pmos
             (as/ad/ps/pd given), without one private .model per instance.  Corner parameters
             (sg13g2_lv_*) stay symbolic: the testbench selects them with
             ".lib cornerMOSlv.lib mos_tt|mos_ss|mos_ff".
             --mos wrapper : keep X<k> ... sg13_lv_nmos w= l= as= ... pre_layout=<v> (the PDK wrapper as
             shipped; needed for the mismatch libraries; slow to parse for large netlists).
  * C      : all extracted capacitors with a non-zero value are kept (magic prints couplings below its output
             resolution of 0.01 aF as "0"; those lines are dropped).  With --cmin X, a coupling capacitor below X fF is
             replaced by two capacitors to ground (each node keeps its total capacitance, the coupling
             is lost).  Default 0: nothing is changed.
  * R      : metal-resistor devices (lvsres markers) are kept with the extracted value; with
             --short-res X, resistors below X ohm are replaced by a short (nodes merged).
Outputs in <dir>: dut.spice, models.spice (direct mode), nodemap.tsv, pins.json, prep.json.
"""
import argparse, collections, json, os, re, sys

SUFFIX = {'a': 1e-18, 'f': 1e-15, 'p': 1e-12, 'n': 1e-9, 'u': 1e-6, 'm': 1e-3, 'k': 1e3, 'meg': 1e6, 'g': 1e9}


def num(s):
    m = re.match(r'^([-+]?[0-9.]+(?:e[-+]?[0-9]+)?)(meg|[afpnumkg])?$', s.strip().lower())
    if not m:
        raise ValueError('number: %r' % s)
    return float(m.group(1)) * SUFFIX.get(m.group(2), 1.0)


def sanitize_pin(name):
    n = name.rstrip('!')
    n = re.sub(r'[<\[]', '_', n)
    n = re.sub(r'[>\]]', '', n)
    n = re.sub(r'[^A-Za-z0-9_]', '_', n)
    return n


def model_cards(parm_lib):
    cards, cur = {}, None
    for line in open(parm_lib):
        line = line.rstrip('\n')
        if line.lower().startswith('.model'):
            cur = line.split()[1]
            cards[cur] = [line]
        elif line.startswith('+') and cur:
            cards[cur].append(line)
        elif line.strip() == '' or line.startswith('*'):
            continue
        else:
            cur = None
    return cards


def specialise(card_lines, new_name, values):
    """Substitute identifiers of `values` inside quoted expressions; rename the model."""
    def sub_expr(m):
        e = m.group(1)
        for k, v in values.items():
            e = re.sub(r'(?<![A-Za-z0-9_.])%s(?![A-Za-z0-9_.])' % re.escape(k), '(%.10g)' % v, e)
        return "'" + e + "'"
    out = []
    for i, l in enumerate(card_lines):
        if i == 0:
            t = l.split()
            t[1] = new_name
            l = ' '.join(t)
        out.append(re.sub(r"'([^']*)'", sub_expr, l))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--spice', required=True)
    ap.add_argument('--ext', required=True)
    ap.add_argument('--top', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--mos', default='direct', choices=['direct', 'wrapper'])
    ap.add_argument('--pre-layout', type=int, default=1, choices=[0, 1])
    ap.add_argument('--cmin', type=float, default=0.0, help='fF')
    ap.add_argument('--short-res', type=float, default=0.0, help='ohm')
    ap.add_argument('--models', default=os.path.expanduser(
        os.environ.get('PDK_ROOT', '~/pdks/ihp-open-pdk') + '/ihp-sg13g2/libs.tech/ngspice/models/sg13g2_moslv_parm.lib'))
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)

    # pins from the .ext file
    ports = {}
    for line in open(a.ext):
        if line.startswith('port '):
            m = re.match(r'port "([^"]*)" (\d+)', line)
            ports.setdefault(m.group(1).rstrip('!'), int(m.group(2)))
    pin_magic = sorted(ports, key=lambda k: ports[k])

    mos, caps, ress = [], [], []
    for line in open(a.spice):
        c = line[:1]
        if c == 'X':
            mos.append(line.split())
        elif c == 'C':
            caps.append(line.split())
        elif c == 'R':
            ress.append(line.split())
        elif c in '*\n.+ ':
            continue
        else:
            sys.exit('unhandled line: ' + line[:80])

    # union-find for shorted resistors
    parent = {}

    def find(x):
        while parent.get(x, x) != x:
            parent[x] = parent.get(parent[x], parent[x])
            x = parent[x]
        return x
    kept_res = []
    for r in ress:
        v = num(r[3])
        if v < a.short_res:
            ra, rb = find(r[1]), find(r[2])
            if ra != rb:
                # keep a pin name as representative
                if rb in ports or rb == 'sub':
                    ra, rb = rb, ra
                parent[rb] = ra
        else:
            kept_res.append((r[1], r[2], v))

    names = {}
    used = set()
    for p in pin_magic:
        s = sanitize_pin(p)
        if s in used:
            sys.exit('pin name collision after sanitising: ' + p)
        used.add(s)
        names[p] = s
    names['sub'] = 'SUB'
    counter = [0]

    def nn(x):
        x = find(x)
        if x not in names:
            counter[0] += 1
            names[x] = 'n%d' % counter[0]
        return names[x]

    out = []
    classes = collections.Counter()
    width = collections.Counter()
    for t in mos:
        d, g, s, b, model = t[1], t[2], t[3], t[4], t[5]
        p = {kv.split('=')[0]: num(kv.split('=')[1]) for kv in t[6:]}
        typ = 'n' if model == 'sg13_lv_nmos' else 'p' if model == 'sg13_lv_pmos' else None
        if typ is None:
            sys.exit('unsupported device model: ' + model)
        key = (typ, round(p['w'] * 1e9), round(p['l'] * 1e9))
        classes[key] += 1
        width[typ] += p['w']
        if a.mos == 'direct':
            out.append('N%d %s %s %s %s %slv_w%d_l%d w=%.4g l=%.4g as=%.4g ad=%.4g ps=%.4g pd=%.4g nf=1 mult=1 ngcon=2 dta=0 delvto=0 factuo=1'
                       % (len(out), nn(d), nn(g), nn(s), nn(b), typ, key[1], key[2], p['w'], p['l'],
                          p.get('as', 0), p.get('ad', 0), p.get('ps', 0), p.get('pd', 0)))
        else:
            out.append('X%d %s %s %s %s %s w=%.4g l=%.4g ng=1 m=1 as=%.4g ad=%.4g ps=%.4g pd=%.4g pre_layout=%d'
                       % (len(out), nn(d), nn(g), nn(s), nn(b), model, p['w'], p['l'],
                          p.get('as', 0), p.get('ad', 0), p.get('ps', 0), p.get('pd', 0), a.pre_layout))
    nmos = len(out)
    # node names must not depend on the order of the C lines (magic writes them in hash order, which differs
    # from run to run): name resistor nodes first, then capacitor nodes in sorted order of the magic names
    for r in kept_res:
        nn(r[0]); nn(r[1])
    caps.sort(key=lambda t: (min(t[1], t[2]), max(t[1], t[2]), t[3]))

    # capacitors: merge parallel ones after node renaming, optional grounding of small couplings
    gnd_names = {'VSS', 'SUB'}
    cdict = collections.Counter()
    ctot = 0.0
    nzero = 0
    for t in caps:
        x, y, v = nn(t[1]), nn(t[2]), num(t[3])
        if v == 0.0:
            nzero += 1          # magic prints couplings below its output resolution as 0
            continue
        if x == y:
            continue
        ctot += v
        if x > y:
            x, y = y, x
        cdict[(x, y)] += v
    ngrounded = 0
    cout = collections.Counter()
    for (x, y), v in cdict.items():
        if a.cmin > 0 and v < a.cmin * 1e-15 and x not in gnd_names and y not in gnd_names:
            cout[(x, 'VSS') if x < 'VSS' else ('VSS', x)] += v
            cout[(y, 'VSS') if y < 'VSS' else ('VSS', y)] += v
            ngrounded += 1
        else:
            cout[(x, y)] += v
    k = 0
    for (x, y), v in sorted(cout.items()):
        out.append('C%d %s %s %.6g' % (k, x, y, v))
        k += 1
    ncap = k
    k = 0
    for x, y, v in kept_res:
        x, y = nn(x), nn(y)
        if x != y:
            out.append('R%d %s %s %.6g' % (k, x, y, v))
            k += 1
    nres = k

    pins = [names[p] for p in pin_magic] + ['SUB']
    with open(os.path.join(a.out, 'dut.spice'), 'w') as f:
        f.write('* %s: magic flat extraction prepared by prep_netlist.py (mos=%s pre_layout=%d cmin=%gfF short_res=%g)\n'
                % (a.top, a.mos, a.pre_layout, a.cmin, a.short_res))
        f.write('.subckt %s\n' % a.top)
        for i in range(0, len(pins), 8):
            f.write('+ ' + ' '.join(pins[i:i + 8]) + '\n')
        f.write('\n'.join(out) + '\n.ends\n')
    if a.mos == 'direct':
        cards = model_cards(a.models)
        with open(os.path.join(a.out, 'models.spice'), 'w') as f:
            f.write('* PSP103 model cards per (type, w, l) from %s; pre_layout=%d, ng=1\n' % (a.models, a.pre_layout))
            for (typ, w, l) in sorted(classes):
                base = 'sg13g2_lv_nmos_psp' if typ == 'n' else 'sg13g2_lv_pmos_psp'
                f.write('\n'.join(specialise(cards[base], '%slv_w%d_l%d' % (typ, w, l),
                                             {'l': l * 1e-9, 'w': w * 1e-9, 'ng': 1, 'pre_layout': a.pre_layout})) + '\n')
    with open(os.path.join(a.out, 'nodemap.tsv'), 'w') as f:
        for kname, v in names.items():
            f.write('%s\t%s\n' % (v, kname))
    json.dump({'top': a.top, 'pins': pins, 'magic_pins': pin_magic + ['sub']},
              open(os.path.join(a.out, 'pins.json'), 'w'), indent=1)
    summary = {'top': a.top, 'mos_mode': a.mos, 'pre_layout': a.pre_layout, 'cmin_fF': a.cmin,
               'short_res_ohm': a.short_res, 'mos_fingers': nmos,
               'nmos_width_um': round(width['n'] * 1e6, 3), 'pmos_width_um': round(width['p'] * 1e6, 3),
               'mos_size_classes': len(classes), 'capacitors_in': len(caps), 'capacitors_zero_dropped': nzero, 'capacitors_out': ncap,
               'couplings_grounded': ngrounded, 'total_capacitance_fF': round(ctot * 1e15, 3),
               'resistors_in': len(ress), 'resistors_out': nres, 'nodes': len(set(names.values())),
               'pins': len(pins)}
    json.dump(summary, open(os.path.join(a.out, 'prep.json'), 'w'), indent=1)
    print(json.dumps(summary))


main()
