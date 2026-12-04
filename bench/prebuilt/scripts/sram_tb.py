#!/usr/bin/env python3
"""Post-layout SRAM macro testbench for ngspice: generate, check, leakage.

  sram_tb.py gen   --cfg macro.json --corner slow|typ|fast --period <ns> --out <dir> [options]
  sram_tb.py check --dir <dir>
  sram_tb.py leak  --dir <dir>            (DC operating point from the final state of a finished run)

The macro is described by a JSON file (see cfg/*.json): the prepared DUT directory (prep_netlist.py),
words, bits, column mux, and the pin roles of each port.  Nothing else is macro specific.

Method (stated in every result.json):
  * supplies ideal; all inputs ideal PWL sources with a linear full-swing ramp of --slew ns;
    every data output loaded with --load-pf to ground.
  * clock: 50 % duty, rising edge of cycle k at t_k = t0 + k*T.  Inputs of cycle k change at t_k - T/4
    (--setup-frac) and are held for one period, so set-up = T/4 and hold = 3T/4.
  * a read launched at edge k is sampled at t_{k+1} (the next rising edge, 50 % point); threshold VDD/2.
    An output that has not reached the new value by the next edge is an error: the shortest passing
    period is therefore never below clock-to-output.  Clock-to-output (50 % to 50 %) is reported for
    every output bit that toggles.
  * start: transient with UIC.  Every directly cross-coupled inverter pair found in the netlist
    (bit cells and any other such latch) gets .ic one side 0 / other side VDD in netlist order, so the
    memory starts with a defined, arbitrary content; everything else starts at 0 V.  Two no-operation
    clock cycles come first.
  * energy of cycle k: VDD * integral of the supply currents over one period starting at t_k - 3T/8 (after
    the previous falling edge, before the inputs of cycle k change), minus the leakage power (mean supply
    power over the last 40 % of the idle tail) times T.  Current of the input sources is not counted.
  * internal check at the end of the run (wrnodev): every bit-cell pair is at the rails, and the number
    of pairs that changed state equals the number predicted from the reads and writes at the pins.
"""
import argparse, collections, json, os, random, re, struct, sys

CORNERS = {'slow': ('mos_ss', 1.08, 125.0), 'typ': ('mos_tt', 1.20, 25.0), 'fast': ('mos_ff', 1.32, -55.0)}
PDK = os.path.expanduser(os.environ.get('PDK_ROOT', '~/pdks/ihp-open-pdk') + '/ihp-sg13g2')
# A wall-clock stamp in the simulator log (seconds with a fraction). `date +%s.%N` is GNU only; perl is on every host.
# No quotes and no parentheses: the simulator's `shell` command strips quotes before the shell sees them.
STAMP = 'shell perl -MTime::HiRes=time -le print+time'


# ----------------------------------------------------------------------------- netlist structure
def find_pairs(dut_path, supplies, ground='VSS'):
    """Directly cross-coupled inverter pairs: PMOS(d=a,g=b,s=supply), PMOS(d=b,g=a,s=supply),
    NMOS(d=a,g=b,s=ground), NMOS(d=b,g=a,s=ground).  Returns list of (a, b, signature)."""
    pm, nm = collections.defaultdict(list), collections.defaultdict(list)
    for line in open(dut_path):
        if line[:1] not in 'NX':
            continue
        t = line.split()
        d, g, s, model = t[1], t[2], t[3], t[5]
        w = [x for x in t[6:] if x.startswith('w=')][0]
        isp = 'pmos' in model or model.startswith('plv')
        rails = supplies if isp else (ground,)
        tab = pm if isp else nm
        if s in rails and d not in rails:
            tab[(d, g)].append(w)
        elif d in rails and s not in rails:
            tab[(s, g)].append(w)
    pairs = []
    for (a, b) in pm:
        if a < b and (b, a) in pm and (a, b) in nm and (b, a) in nm:
            pairs.append((a, b, (tuple(sorted(pm[(a, b)])), tuple(sorted(nm[(a, b)])))))
    pairs.sort(key=lambda p: (len(p[0]), p[0], p[1]))
    return pairs


def find_rows(dut_path, pairs, supplies, ground='VSS'):
    """Word lines of the bit cells: gate nodes of the pass transistors (NMOS between a storage node and a
    node that is neither a rail nor a storage node), grouped through the resistors of the netlist (the PDK
    bit cell splits the word line with an lvsres marker in every cell).
    Returns {representative word-line node: [indices into pairs]}."""
    store = {}
    for i, (a, b, sig) in enumerate(pairs):
        store[a] = i
        store[b] = i
    rails = set(supplies) | {ground}
    parent = {}

    def find(x):
        while parent.get(x, x) != x:
            parent[x] = parent.get(parent[x], parent[x])
            x = parent[x]
        return x
    gates = collections.defaultdict(set)
    for line in open(dut_path):
        c = line[:1]
        if c == 'R':
            t = line.split()
            ra, rb = find(t[1]), find(t[2])
            if ra != rb:
                parent[max(ra, rb)] = min(ra, rb)
        elif c in 'NX':
            t = line.split()
            d, g, s_, model = t[1], t[2], t[3], t[5]
            if 'pmos' in model or model.startswith('plv'):
                continue
            for x, y in ((d, s_), (s_, d)):
                if x in store and y not in store and y not in rails and g not in store:
                    gates[g].add(store[x])
    rows = collections.defaultdict(set)
    for g, cells in gates.items():
        rows[find(g)] |= cells
    return {k: sorted(v) for k, v in rows.items()}


def reference_cells(dut_dir, pairs, names, supplies, ground='VSS'):
    """Indices into pairs of the cells whose pass transistors reach a declared reference bitline, and the declared
    names the netlist does not have (their cells stay in the check, which can then only fail): a node, grouped
    through the resistors of the netlist, whose name before preparation (nodemap.tsv: prepared name, original
    name) is one of `names`. The reference columns of a compiled macro time its accesses and hold no data; the
    drawn periphery pulls both bitlines of one of them, which writes its cell on the active row either way."""
    want = set(names)
    nodes, found = set(), set()
    for line in open(os.path.join(dut_dir, 'nodemap.tsv')):
        t = line.rstrip('\n').split('\t')
        if len(t) >= 2 and t[1] in want:
            nodes.add(t[0])
            found.add(t[1])
    missing = sorted(want - found)
    store = {}
    for i, (a, b, sig) in enumerate(pairs):
        store[a] = i
        store[b] = i
    rails = set(supplies) | {ground}
    parent = {}

    def find(x):
        while parent.get(x, x) != x:
            parent[x] = parent.get(parent[x], parent[x])
            x = parent[x]
        return x
    access = []
    dut_path = os.path.join(dut_dir, 'dut.spice')
    for line in open(dut_path):
        c = line[:1]
        if c == 'R':
            t = line.split()
            ra, rb = find(t[1]), find(t[2])
            if ra != rb:
                parent[max(ra, rb)] = min(ra, rb)
        elif c in 'NX':
            t = line.split()
            d, g, s_, model = t[1], t[2], t[3], t[5]
            if 'pmos' in model or model.startswith('plv'):
                continue
            for x, y in ((d, s_), (s_, d)):
                if x in store and y not in store and y not in rails and g not in store:
                    access.append((store[x], y))
    ref = set(find(n) for n in nodes)
    return sorted(set(i for i, bl in access if find(bl) in ref)), missing


# ----------------------------------------------------------------------------- stimulus
def default_ops(words, bits, mux):
    full = (1 << bits) - 1
    P = int('AA' * ((bits + 7) // 8), 16) & full
    Q = ~P & full
    rnd = random.Random(20261110)
    R = rnd.getrandbits(bits)
    Rn = ~R & full
    M = int('00FF' * ((bits + 15) // 16), 16) & full
    a0, a1, a2 = 0, words - 1, words // 3            # first, last, middle (other rows and columns)
    ops = [dict(op='nop'), dict(op='nop')]
    for a in (a0, a1, a2):                           # background (power-up) content of the words written later
        ops.append(dict(op='read', addr=a, note='background'))
    ops += [dict(op='write', addr=a0, data=P), dict(op='write', addr=a1, data=Q), dict(op='write', addr=a2, data=R),
            dict(op='read', addr=a0), dict(op='read', addr=a1, note='every output toggles'), dict(op='read', addr=a2),
            dict(op='write', addr=a0, data=Q, mask=M, note='bit mask'), dict(op='read', addr=a0),
            dict(op='write', addr=a1, data=P, note='every cell flips'), dict(op='read', addr=a1),
            dict(op='nop', addr=a2, data=Rn, wen=1, note='MEN=0 with WEN=1 must not write'),
            dict(op='read', addr=a2, note='not written by disabled cycle'),
            dict(op='wthru', addr=a0, data=R, note='write-through')]
    # Words that are never addressed are covered by the internal check at the end of the run: the number of
    # bit cells that changed state must equal the number predicted from the written words alone.
    return ops


def default_ops_2p(words, bits, mux):
    """Two read/write ports: every operation through each port, simultaneous accesses to different rows,
    and one simultaneous read of the same word.  A cycle is {'ports': [op of port 0, op of port 1]}."""
    full = (1 << bits) - 1
    P = int('AA' * ((bits + 7) // 8), 16) & full
    Q = ~P & full
    R = random.Random(20261110).getrandbits(bits)
    Rn = ~R & full
    a0, a1, a2 = 0, words - 1, words // 3
    N = dict(op='nop')

    def c(pa, pb, note=''):
        return dict(ports=[pa, pb], note=note)
    return [c(N, N), c(N, N),
            c(dict(op='read', addr=a0), dict(op='read', addr=a1), 'background'),
            c(dict(op='read', addr=a2), N, 'background'),
            c(dict(op='write', addr=a0, data=P), N), c(N, dict(op='write', addr=a1, data=Q)),
            c(dict(op='write', addr=a2, data=R), dict(op='read', addr=a0), 'write and read in one cycle'),
            c(dict(op='read', addr=a1), dict(op='read', addr=a2), 'two reads in one cycle'),
            c(dict(op='read', addr=a0), dict(op='write', addr=a1, data=P), 'every cell flips'),
            c(dict(op='read', addr=a1), dict(op='read', addr=a0)),
            c(dict(op='write', addr=a0, data=Q), dict(op='read', addr=a2)),
            c(dict(op='read', addr=a0), dict(op='read', addr=a1)),
            c(dict(op='nop', addr=a2, data=Rn, wen=1), N, 'MEN=0 with WEN=1 must not write'),
            c(dict(op='read', addr=a2), dict(op='wthru', addr=a1, data=R), 'write-through on port 1'),
            c(dict(op='read', addr=a2), dict(op='read', addr=a2), 'both ports read the same word')]


def norm_ops(ops, nports):
    """Each cycle as a list with one operation per port (single-port form: the dict is port 0)."""
    out = []
    for o in ops:
        if 'ports' in o:
            row = [dict(x) for x in o['ports']] + [dict(op='nop')] * (nports - len(o['ports']))
        else:
            row = [dict(o)] + [dict(op='nop') for _ in range(nports - 1)]
        out.append(row)
    return out


def model_run_mp(cyc, words, bits):
    """Reference model for several ports: reads see the memory before the writes of the same cycle;
    a write and any other access to the same word in one cycle is refused (undefined in the PDK model)."""
    full = (1 << bits) - 1
    mem = {}
    exp = []
    for row in cyc:
        wr = [o.get('addr', 0) for o in row if o['op'] in ('write', 'wthru')]
        for o in row:
            if o['op'] != 'nop' and wr.count(o.get('addr', 0)) + (0 if o['op'] in ('write', 'wthru') else 1) > 1 \
                    and o.get('addr', 0) in wr:
                raise ValueError('same word written and accessed in one cycle')
        e = []
        for o in row:
            a = o.get('addr', 0)
            if o['op'] == 'read':
                e.append(mem[a] if a in mem else 'bg')
            elif o['op'] == 'wthru':
                m = o.get('mask', full)
                e.append((mem.get(a, 0) & ~m & full) | (o['data'] & m))
            else:
                e.append(None)
        for o in row:
            a = o.get('addr', 0)
            m = o.get('mask', full)
            if o['op'] in ('write', 'wthru'):
                if a not in mem and m != full:
                    raise ValueError('masked write to unknown word')
                mem[a] = (mem.get(a, 0) & ~m & full) | (o['data'] & m)
        exp.append(e)
    return exp, mem


def model_run(ops, words, bits):
    """Reference model (the PDK's behavioural Verilog: write, read, write-through, bit mask).
    Unwritten words are unknown: the first read defines them.  Returns expected DOUT per cycle
    (None = hold/unknown at that point, 'bg' = record) and the final memory."""
    full = (1 << bits) - 1
    mem, known = {}, {}
    exp = []
    for o in ops:
        k = o['op']
        a = o.get('addr', 0)
        m = o.get('mask', full)
        if k == 'write':
            if a in mem:
                mem[a] = (mem[a] & ~m & full) | (o['data'] & m)
            elif m == full:
                mem[a] = o['data']
            else:
                raise ValueError('masked write to unknown word')
            exp.append(None)
        elif k == 'wthru':
            mem[a] = (mem.get(a, 0) & ~m & full) | (o['data'] & m)
            exp.append(mem[a])
        elif k == 'read':
            exp.append(mem[a] if a in mem else 'bg')
        else:
            exp.append(None)
    return exp, mem


# ----------------------------------------------------------------------------- generate
def pwl(name, node, events, v0, vdd, slew):
    """events: list of (t_ns, level 0/1) changes after the initial level v0."""
    pts = ['0 %g' % (v0 * vdd)]
    cur = v0
    for t, v in events:
        if v == cur:
            continue
        pts.append('%.6gn %g %.6gn %g' % (t, cur * vdd, t + slew, v * vdd))
        cur = v
    return 'V%s %s 0 PWL(%s)' % (name, node, ' '.join(pts))


def expand(pattern, n):
    return [pattern.format(i=i) for i in range(n)]


def gen(a):
    cfg = json.load(open(a.cfg))
    base = os.path.dirname(os.path.abspath(a.cfg))
    dutdir = os.path.normpath(os.path.join(base, cfg['dut'].replace('{corner}', a.corner)))
    pins = json.load(open(os.path.join(dutdir, 'pins.json')))['pins']
    words, bits, mux = cfg['words'], cfg['bits'], cfg.get('mux', 1)
    abits = (words - 1).bit_length()
    lib, vdd, temp = CORNERS[a.corner]
    cone = None                                       # cone_netlist.py: only some output bits exist
    if os.path.exists(os.path.join(dutdir, 'cone.json')):
        cone = json.load(open(os.path.join(dutdir, 'cone.json')))
        if cone.get('gate_cap_corner') not in (None, a.corner):
            sys.exit('reduced netlist %s was built with the gate capacitance of corner %s' % (dutdir, cone['gate_cap_corner']))
    T, slew, sf = a.period, a.slew, a.setup_frac
    os.makedirs(a.out, exist_ok=True)
    ports = cfg['ports']
    ops = json.load(open(a.ops)) if a.ops else (default_ops(words, bits, mux) if len(ports) == 1
                                                 else default_ops_2p(words, bits, mux))
    cyc = norm_ops(ops, len(ports))
    model_run_mp(cyc, words, bits)                    # refuses an undefined stimulus before any simulation
    full = (1 << bits) - 1
    t0 = a.t0 if a.t0 else max(T, 2.0)
    tk = [t0 + k * T for k in range(len(ops) + 1)]
    tend = tk[len(ops)] + a.idle_ns

    conn = {}
    for s in cfg.get('supplies', ['VDD']):
        conn[s] = 'vdd_' + s.lower()
    for g in cfg.get('grounds', ['VSS', 'SUB']):
        conn[g] = '0'
    for p in cfg.get('tie_high', []):
        conn[p] = 'tiehi'
    lowre = re.compile(cfg['tie_low_regex']) if cfg.get('tie_low_regex') else None
    src = []
    loads, pmeta = [], []
    for pi, port in enumerate(ports):
        pp = '' if pi == 0 else 'p%d_' % pi            # node prefix; port 0 keeps the single-port names
        sk = pi * a.port_skew
        pops = [row[pi] for row in cyc]
        ev = []
        for k in range(len(ops)):
            ev += [(tk[k] + sk - slew / 2, 1), (tk[k] + sk + T / 2 - slew / 2, 0)]
        conn[port['clk']] = pp + 'clk'
        src.append(pwl(pp + 'clk', pp + 'clk', ev, 0, vdd, slew))
        ctrl = {'men': lambda o: 0 if o['op'] == 'nop' else 1,
                'wen': lambda o: 1 if o['op'] in ('write', 'wthru') or o.get('wen') else 0,
                'ren': lambda o: 1 if o['op'] in ('read', 'wthru') else 0}
        for role, f in ctrl.items():
            if role in port:
                vals = [f(o) for o in pops]
                evs = [(tk[k] + sk - T * sf, v) for k, v in enumerate(vals)] + [(tk[len(ops)] + sk - T * sf, 0)]
                conn[port[role]] = pp + role
                src.append(pwl(pp + role, pp + role, evs, 0, vdd, slew))
        last = {'addr': 0, 'data': 0, 'mask': full}
        seq = {'addr': [], 'data': [], 'mask': []}
        for o in pops:
            for key in seq:
                if key in o:
                    last[key] = o[key]
                elif key == 'mask' and o['op'] in ('write', 'wthru'):
                    last[key] = full
                seq[key].append(last[key])
        for role, key, n in (('addr', 'addr', abits), ('din', 'data', bits), ('bm', 'mask', bits)):
            if role not in port:
                continue
            for i, pin in enumerate(expand(port[role], n)):
                vals = [(v >> i) & 1 for v in seq[key]]
                node = '%s%s_%d' % (pp, role, i)
                conn[pin] = node
                src.append(pwl(node, node, [(tk[k] + sk - T * sf, v) for k, v in enumerate(vals)], vals[0], vdd, slew))
        dn = []
        for i, pin in enumerate(expand(port['dout'], bits)):
            node = '%sdout_%d' % (pp, i)
            conn[pin] = node
            dn.append(node)
            loads.append('Cl%s%d %s 0 %gp' % (pp, i, node, a.load_pf))
        pm = dict(clk=pp + 'clk', douts=dn, skew_ns=sk)
        if cone:
            pm['kept_bits'] = [i for i, pin in enumerate(expand(port['dout'], bits)) if pin in cone['keep_pins']]
        pmeta.append(pm)
    for p in pins:
        if p not in conn:
            if lowre and lowre.match(p):
                conn[p] = '0'
            else:
                sys.exit('pin without a role: ' + p)

    supplies = cfg.get('supplies', ['VDD'])
    pairs = find_pairs(os.path.join(dutdir, 'dut.spice'), tuple(supplies))
    sigcount = collections.Counter(p[2] for p in pairs)
    cellsig = sigcount.most_common(1)[0][0] if pairs else None
    ics = []
    for (x, y, sig) in pairs:
        ics.append('.ic v(xdut.%s)=0 v(xdut.%s)=%g' % (x.lower(), y.lower(), vdd))
    rows = find_rows(os.path.join(dutdir, 'dut.spice'), pairs, tuple(supplies))
    # Cells of declared reference columns (compiled macros): kept in the circuit and the initial state, left out
    # of the internal check of stored data.
    ref_cells, ref_missing = (reference_cells(dutdir, pairs, cfg['reference_bitlines'], tuple(supplies))
                              if cfg.get('reference_bitlines') else ([], []))
    ref_cells = set(ref_cells)
    wl_nodes = sorted(rows)
    extra = [s for s in (a.save.split(',') if a.save else []) if s] + ['xdut.' + w.lower() for w in wl_nodes]
    frozen_wl = []
    if os.path.exists(os.path.join(dutdir, 'reduce.json')):          # reduced netlist: watch the frozen rows
        frozen_wl = json.load(open(os.path.join(dutdir, 'reduce.json')))['frozen_word_lines']
        extra += ['xdut.' + w for w in frozen_wl]
    top = cfg['name']
    mos_direct = os.path.exists(os.path.join(dutdir, 'models.spice'))
    L = ['* %s post-layout testbench: corner %s (%s, %g V, %g C), period %g ns' % (top, a.corner, lib, vdd, temp, T),
         '.lib %s/libs.tech/ngspice/models/cornerMOSlv.lib %s' % (PDK, lib)]
    if mos_direct:
        L.append('.include %s/models.spice' % dutdir)
    L += ['.include %s/dut.spice' % dutdir,
          '.option temp=%g tnom=27 klu reltol=%g abstol=%g vntol=%g chgtol=%g method=%s maxord=2 noacct'
          % (temp, a.reltol, a.abstol, a.vntol, a.chgtol, a.method)]
    if a.gmin:
        L.append('.option gmin=%g' % a.gmin)
    for s in supplies:
        L.append('V%s vdd_%s 0 %g' % (s.lower(), s.lower(), vdd))
    tiehi = bool(cfg.get('tie_high'))                # a source on a node nothing else touches aborts ngspice with KLU
    if tiehi:
        L.append('Vtiehi tiehi 0 %g' % vdd)
    L += src + loads
    L.append('xdut ' + ' '.join(conn[p] for p in pins) + ' ' + top)
    L += ics
    for s in supplies:
        L.append('.ic v(vdd_%s)=%g' % (s.lower(), vdd))
    if tiehi:
        L.append('.ic v(tiehi)=%g' % vdd)
    saves = ['v(%s)' % n for pm in pmeta for n in [pm['clk']] + pm['douts']] + ['i(v%s)' % s.lower() for s in supplies] + \
            (['i(vtiehi)'] if tiehi else []) + ['v(%s)' % e for e in extra]
    L.append('.save ' + ' '.join(saves))
    tran = 'tran %gp %gn 0 %gp uic' % (a.tstep_ps, tend, a.tmax_ps)
    # stop/resume at every rising edge: a wall-clock stamp goes to tb.log and the waveforms so far to tb.raw,
    # so `check` can be run on a simulation that is still running (it reports completed=false).
    # Only stops before the end of the simulation: a `resume` after the run has ended starts a new, empty run
    # and wrnodev would then record the state at t=0.
    stops = ['%.6gn' % x for x in tk[1:] if x < tend - 1e-6]
    L += ['.control', 'pre_osdi %s/libs.tech/ngspice/osdi/psp103.osdi' % PDK,
          'set num_threads=%d' % a.threads, 'set filetype=binary',
          STAMP, 'stop when time > %.6gn' % tk[0], tran,
          'foreach tt ' + ' '.join(stops), '  delete all', '  stop when time > $tt',
          '  ' + STAMP, '  write tb.raw', '  resume', 'end',
          'delete all', STAMP, 'write tb.raw', 'resume', STAMP,
          'write tb.raw', 'wrnodev final.ic', 'rusage time', 'quit', '.endc', '.end']
    open(os.path.join(a.out, 'tb.spice'), 'w').write('\n'.join(L) + '\n')
    meta = dict(cfg=os.path.abspath(a.cfg), macro=top, dut=dutdir, corner=a.corner, lib=lib, vdd=vdd, temp=temp,
                period_ns=T, setup_frac=sf, slew_ns=slew, load_pf=a.load_pf, idle_ns=a.idle_ns, t0_ns=t0, tk_ns=tk, tend_ns=tend,
                ops=ops, words=words, bits=bits, mux=mux, supplies=supplies, douts=pmeta[0]['douts'], ports=pmeta,
                pairs=len(pairs), pair_signatures={str(k): v for k, v in sigcount.items()},
                bitcell_pairs=[[x.lower(), y.lower()] for i, (x, y, sig) in enumerate(pairs)
                               if sig == cellsig and i not in ref_cells],
                reference_cells=len(ref_cells), reference_bitlines_missing=ref_missing,
                word_lines={w.lower(): len(rows[w]) for w in wl_nodes}, frozen_word_lines=frozen_wl,
                reduced=(dict(kind='cone', keep_pins=cone['keep_pins'], mos=cone['mos_out'], mos_whole=cone['mos_in'])
                         if cone else None),
                options=dict(reltol=a.reltol, abstol=a.abstol, vntol=a.vntol, chgtol=a.chgtol, method=a.method,
                             tstep_ps=a.tstep_ps, tmax_ps=a.tmax_ps, threads=a.threads, uic=True))
    json.dump(meta, open(os.path.join(a.out, 'tb.json'), 'w'))
    print('wrote %s/tb.spice: %d cycles, tend %.2f ns, %d cross-coupled pairs (%d with the modal signature), %d word lines'
          % (a.out, len(ops), tend, len(pairs), sigcount[cellsig] if pairs else 0, len(wl_nodes)))


# ----------------------------------------------------------------------------- raw file
def read_raw(path):
    f = open(path, 'rb')
    names, npts, nvars = [], 0, 0
    while True:
        line = f.readline().decode('latin1')
        if line.startswith('No. Variables:'):
            nvars = int(line.split(':')[1])
        elif line.startswith('No. Points:'):
            npts = int(line.split(':')[1])
        elif line.startswith('Variables:'):
            for _ in range(nvars):
                names.append(f.readline().decode('latin1').split()[1].lower())
        elif line.startswith('Binary:'):
            break
        elif line == '':
            raise ValueError('no binary section')
    import numpy as np
    data = np.fromfile(f, dtype='<f8', count=npts * nvars).reshape(-1, nvars)
    return names, data


def check(a):
    import numpy as np
    meta = json.load(open(os.path.join(a.dir, 'tb.json')))
    names, d = read_raw(os.path.join(a.dir, 'tb.raw'))
    col = {n: i for i, n in enumerate(names)}
    t = d[:, col['time']] * 1e9
    vdd, T, bits = meta['vdd'], meta['period_ns'], meta['bits']
    w0 = T * (0.5 + meta.get('setup_frac', 0.5)) / 2      # cycle window starts between the previous falling edge and the input change
    tk, ops = meta['tk_ns'], meta['ops']
    tend_sim = float(t[-1])
    res = dict(macro=meta['macro'], corner=meta['corner'], vdd=vdd, temp=meta['temp'], period_ns=T,
               completed=bool(tend_sim >= meta['tend_ns'] - 1e-3), sim_end_ns=tend_sim)
    pmeta = meta.get('ports') or [dict(clk='clk', douts=meta['douts'], skew_ns=0.0)]
    nports = len(pmeta)
    douts = [np.stack([d[:, col['v(%s)' % n]] for n in pm['douts']], axis=1) for pm in pmeta]
    hexw = (bits + 3) // 4
    fullmask = (1 << bits) - 1
    km = [sum(1 << i for i in pm['kept_bits']) if 'kept_bits' in pm else fullmask for pm in pmeta]   # compared bits
    kbits = [pm.get('kept_bits', list(range(bits))) for pm in pmeta]
    if meta.get('reduced'):
        res['reduced'] = dict(meta['reduced'], compared_bits=[len(k) for k in kbits],
                              note='energy and leakage are those of the kept transistors only')

    def sample(ts, p=0):
        return np.array([np.interp(ts, t, douts[p][:, i]) for i in range(bits)])

    def word(v):
        return sum(1 << i for i in range(bits) if v[i] > vdd / 2)

    def crossing(sig, t_from, t_to, rising):
        m = (t >= t_from) & (t <= t_to)
        tt, ss = t[m], sig[m]
        s = (ss > vdd / 2)
        idx = np.nonzero(s[1:] != s[:-1])[0]
        last = None
        for j in idx:
            if bool(s[j + 1]) == rising:
                last = tt[j] + (vdd / 2 - ss[j]) * (tt[j + 1] - tt[j]) / (ss[j + 1] - ss[j])
        return last        # the last crossing in the window (after any glitch)

    cyc = norm_ops(ops, nports)
    exp, mem = model_run_mp(cyc, meta['words'], bits)
    bg = {}
    cycles, errors = [], []
    tcq_r, tcq_f = [], []
    prev = [sample(tk[0] + pm['skew_ns'], p) for p, pm in enumerate(pmeta)]
    prevgot = [None] * nports
    for k in range(len(ops)):
        if tk[k + 1] + max(pm['skew_ns'] for pm in pmeta) > tend_sim + 1e-6:
            break
        precs = []
        for p, pm in enumerate(pmeta):
            o = cyc[k][p]
            te, ts = tk[k] + pm['skew_ns'], tk[k + 1] + pm['skew_ns']
            v = sample(ts, p)
            got = word(v) & km[p]
            margin = float(np.min(np.abs(v[kbits[p]] - vdd / 2)))
            e = exp[k][p]
            want = None
            if e == 'bg':
                if o['addr'] in bg:
                    want = bg[o['addr']]
                else:
                    bg[o['addr']] = got
            elif e is not None:
                want = e & km[p]
            elif prevgot[p] is not None:
                want = 'hold'
            ok = True
            if want == 'hold':
                ok = (got == prevgot[p])
            elif want is not None:
                ok = (got == want)
            rec = dict(op=o['op'], addr=o.get('addr'), got='%0*x' % (hexw, got),
                       expect=('%0*x' % (hexw, want)) if isinstance(want, int) else want,
                       ok=bool(ok), min_margin_v=round(margin, 4))
            if not ok:
                rec['wrong_bits'] = bin(got ^ (want if isinstance(want, int) else prevgot[p])).count('1')
            if o['op'] in ('read', 'wthru'):          # clock-to-output of the bits that toggle
                dl = []
                for i in kbits[p]:
                    was, now = prev[p][i] > vdd / 2, v[i] > vdd / 2
                    if was != now:
                        c = crossing(douts[p][:, i], te, ts, now)
                        if c is not None:
                            dl.append(c - te)
                            (tcq_r if now else tcq_f).append(c - te)
                if dl:
                    rec['tcq_max_ns'] = round(max(dl), 4)
                    rec['tcq_min_ns'] = round(min(dl), 4)
                    rec['toggled_bits'] = len(dl)
            precs.append(rec)
            prev[p] = v
            prevgot[p] = got
        note = ops[k].get('note', '')
        if nports == 1:
            rec = dict(k=k, note=note, **precs[0])
        else:
            rec = dict(k=k, op='|'.join(r['op'] for r in precs), note=note, ok=all(r['ok'] for r in precs), ports=precs)
        if not rec['ok']:
            errors.append(k)
        cycles.append(rec)
    # second, independent source of expected values: the macro's own Verilog model run in Icarus Verilog
    orp = os.path.join(a.dir, 'oracle.json')
    oracle_bad = []
    if not os.path.exists(orp):
        import subprocess
        try:
            r = subprocess.run([sys.executable, os.path.join(os.path.dirname(os.path.abspath(__file__)), 'verilog_oracle.py'),
                                '--dir', a.dir], capture_output=True, text=True, timeout=600)
            if r.returncode:
                res['verilog_oracle'] = 'unverified: ' + (r.stderr.strip() or r.stdout.strip())[-200:]
        except (OSError, subprocess.SubprocessError) as e:
            res['verilog_oracle'] = 'unverified: %s' % e
    if os.path.exists(orp):
        oj = json.load(open(orp))
        known = compared = 0
        for rec in cycles:
            ow = oj['cycles'].get(str(rec['k']))
            if ow is None:
                continue
            compared += 1
            for pi, (r, o) in enumerate(zip(rec['ports'] if 'ports' in rec else [rec], ow)):
                o = o.lower()
                r['verilog'] = o
                bad = 0
                for j, (gd, od) in enumerate(zip(r['got'], o)):   # a digit the model does not know (x) is not compared
                    if od in '0123456789abcdef':
                        nib = (km[pi] >> (4 * (hexw - 1 - j))) & 15
                        known += bin(nib).count('1')
                        bad += bin((int(gd, 16) ^ int(od, 16)) & nib).count('1')
                if bad:
                    r['verilog_wrong_bits'] = bad
                    oracle_bad.append(rec['k'])
        res['verilog_oracle'] = dict(simulator=oj.get('simulator'), cycles_compared=compared, known_bits_compared=known,
                                     mismatching_cycles=sorted(set(oracle_bad)), ok=not oracle_bad)
    # word lines that rise in each cycle (address -> row map of the layout, and the input of reduce_netlist.py)
    wl = [w for w in meta.get('word_lines', {}) if 'v(xdut.%s)' % w in col]
    if wl:
        wv = np.stack([d[:, col['v(xdut.%s)' % w]] for w in wl], axis=1)
        ever = set()
        for rec in cycles:
            k = rec['k']
            m = (t >= tk[k] - w0) & (t <= tk[k] - w0 + T)
            act = [wl[i] for i in np.nonzero(wv[m].max(axis=0) > vdd / 2)[0]]
            rec['word_lines_active'] = act
            ever |= set(act)
        m0 = t < tk[0] - w0
        res['word_lines'] = dict(total=len(wl), active_in_stimulus=sorted(ever),
                                 max_v_before_first_cycle=round(float(wv[m0].max()), 4) if m0.any() else None,
                                 max_v_of_never_active=round(float(np.delete(wv, [wl.index(w) for w in ever], axis=1).max()), 4)
                                 if len(ever) < len(wl) else None)
    fz = [w for w in meta.get('frozen_word_lines', []) if 'v(xdut.%s)' % w in col]
    if meta.get('frozen_word_lines'):
        # From the first clock edge on: before it the run settles from all nodes at 0 V (UIC), and word lines move
        # with the supplies of their drivers (0.24 V on a prebuilt macro at the typical corner). That bump is
        # reported; a frozen row is wrong only if its word line moves while the memory is operated.
        run = t >= tk[0] - w0
        fmax = max(float(d[run, col['v(xdut.%s)' % w]].max()) for w in fz) if fz else None
        fstart = max(float(d[~run, col['v(xdut.%s)' % w]].max()) for w in fz) if fz and (~run).any() else None
        res['frozen_word_lines'] = dict(n=len(meta['frozen_word_lines']), watched=len(fz), max_v=fmax,
                                        max_v_before_first_cycle=fstart,
                                        quiet=bool(fz and len(fz) == len(meta['frozen_word_lines']) and fmax < 0.1 * vdd))
    # supply energy
    isum = np.zeros(len(t))
    per_supply = {}
    for s in meta['supplies']:
        cur = -d[:, col['i(v%s)' % s.lower()]]
        per_supply[s] = cur
        isum += cur
    if 'i(vtiehi)' in col:
        isum += -d[:, col['i(vtiehi)']]
    cum = np.concatenate([[0.0], np.cumsum(0.5 * (isum[1:] + isum[:-1]) * np.diff(t) * 1e-9)]) * vdd   # joules

    def energy(t1, t2):
        return float(np.interp(t2, t, cum) - np.interp(t1, t, cum))
    leak_w = None
    idle = meta['idle_ns']
    if idle > 0 and res['completed']:
        tl = tk[len(ops)]
        w1 = energy(tl + 0.6 * idle, tl + 0.8 * idle) / (0.2 * idle * 1e-9)
        w2 = energy(tl + 0.8 * idle, tl + idle) / (0.2 * idle * 1e-9)
        leak_w = energy(tl + 0.6 * idle, tl + idle) / (0.4 * idle * 1e-9)
        res['leakage_tail_uw'] = round(leak_w * 1e6, 4)
        res['leakage_tail_windows_uw'] = [round(w1 * 1e6, 4), round(w2 * 1e6, 4)]
        for s in meta['supplies']:
            c = per_supply[s]
            m = t >= tl + 0.6 * idle
            res['leakage_tail_ua_' + s] = round(float(np.trapezoid(c[m], t[m]) / (t[m][-1] - t[m][0])) * 1e6, 5)
    en = collections.defaultdict(list)
    for rec in cycles:
        k = rec['k']
        e = energy(tk[k] - w0, tk[k] - w0 + T)
        rec['energy_pj'] = round(e * 1e12, 4)
        if leak_w is not None:
            rec['energy_dyn_pj'] = round((e - leak_w * T * 1e-9) * 1e12, 4)
        if k >= 2:
            en[rec['op']].append(rec.get('energy_dyn_pj', rec['energy_pj']))
    res['energy_pj'] = {op: dict(n=len(v), mean=round(sum(v) / len(v), 4), min=min(v), max=max(v)) for op, v in en.items()}
    res['energy_minus_leakage'] = leak_w is not None
    if tcq_r:
        res['tcq_rise_ns'] = dict(max=round(max(tcq_r), 4), min=round(min(tcq_r), 4), n=len(tcq_r))
    if tcq_f:
        res['tcq_fall_ns'] = dict(max=round(max(tcq_f), 4), min=round(min(tcq_f), 4), n=len(tcq_f))
    # the energy window of cycle k is [t_k - w0, t_k - w0 + T]: per-operation energies are only meaningful if the
    # access (up to the last output change) ends inside it; at periods close to the clock-to-output delay the
    # tail of an access falls into the window of the next cycle
    tq_all = tcq_r + tcq_f
    res['energy_window_ns_from_edge'] = [round(-w0, 4), round(T - w0, 4)]
    res['energy_window_contains_access'] = bool(tq_all and max(tq_all) < T - w0)
    # internal state at the end
    fic = os.path.join(a.dir, 'final.ic')
    internal = None
    if os.path.exists(fic) and res['completed']:
        fv = {}
        for line in open(fic):
            m = re.match(r'\.ic\s+v\((\S+)\)\s*=\s*(\S+)', line.strip(), re.I)
            if m:
                fv[m.group(1).lower()] = float(m.group(2))
        flipped = bad = 0
        if any(abs(fv.get('vdd_%s' % s_.lower(), 0.0) - vdd) > 1e-3 for s_ in meta['supplies']):
            # decks generated before the stop list was fixed (no idle tail): wrnodev ran after a spurious restart
            res['internal_check'] = dict(ok=None, status='unverified: final.ic does not hold the end state of the run '
                                         '(supplies at 0 V in the file, recorded at t=0 after a spurious restart)')
            fv = None
        for x, y in (meta['bitcell_pairs'] if fv else []):
            vx, vy = fv['xdut.' + x], fv['xdut.' + y]
            lo, hi = min(vx, vy), max(vx, vy)
            if lo > 0.1 * vdd or hi < 0.9 * vdd:
                bad += 1
            elif vx > vy:
                flipped += 1                       # initial state was x=0, y=VDD
        # prediction from the pins: written words differ from their background in that many bits
        pred = None
        final_mem = mem
        if all(aw in bg for aw in final_mem) and all(m == km[0] for m in km):
            pred = sum(bin((final_mem[aw] ^ bg[aw]) & km[0]).count('1') for aw in final_mem)
        if fv:
            internal = dict(bitcell_pairs=len(meta['bitcell_pairs']), not_at_rails=bad, flipped=flipped,
                            predicted_flips=pred, ok=bool(bad == 0 and pred is not None and flipped == pred))
            if meta.get('reference_cells') or meta.get('reference_bitlines_missing'):
                internal['reference_cells_left_out'] = meta.get('reference_cells', 0)
                internal['reference_bitlines_missing'] = meta.get('reference_bitlines_missing', [])
            if bad == 0 and pred is None:
                # the stimulus writes a word it never read before: the flip count cannot be predicted from the pins
                internal['ok'] = None
                internal['status'] = 'unverified: flip count not predictable (a written word was not read first)'
            res['internal_check'] = internal
    # vendor clock-to-output: is every read output already at its final value at t_k + tcq(Liberty)?
    try:
        cfgj = json.load(open(meta['cfg']))
        libf = (cfgj.get('liberty') or {}).get(meta['corner'])
        if libf:
            lj = json.load(open(os.path.join(os.path.dirname(meta['cfg']), libf)))
            tq = max(lj['cell_rise_ns'], lj['cell_fall_ns'])
            if tq < T:
                okc = tot = 0
                for c in cycles:
                    for p, r in enumerate(c['ports'] if 'ports' in c else [c]):
                        if r['op'] in ('read', 'wthru'):
                            tot += 1
                            okc += int(word(sample(tk[c['k']] + pmeta[p]['skew_ns'] + tq, p)) & km[p] == int(r['got'], 16))
                res['liberty_tcq_ns'] = round(tq, 4)
                res['reads_settled_at_liberty_tcq'] = '%d of %d' % (okc, tot)
    except (OSError, KeyError, ValueError) as e:
        res['liberty_tcq_check'] = 'unverified: %s' % e
    nread = sum(1 for c in cycles for r in (c['ports'] if 'ports' in c else [c]) if r['op'] in ('read', 'wthru'))
    res['cycles_checked'] = len(cycles)
    res['reads_checked'] = nread
    res['errors'] = errors
    res['functional_pass'] = bool(res['completed'] and not errors and len(cycles) == len(ops))
    res['pass'] = bool(res['functional_pass'] and (internal is None or internal['ok'] is not False) and not oracle_bad
                       and ('frozen_word_lines' not in res or res['frozen_word_lines']['quiet']))
    res['cycles'] = cycles
    # run statistics
    for fn, key in (('ngspice.time', None),):
        p = os.path.join(a.dir, fn)
        if os.path.exists(p):
            txt = open(p).read()
            m = re.search(r'Elapsed \(wall clock\) time.*: (\S+)', txt)
            res['wall_clock'] = m.group(1) if m else None
            m = re.search(r'Maximum resident set size \(kbytes\): (\d+)', txt)
            res['peak_rss_mib'] = round(int(m.group(1)) / 1024, 1) if m else None
    log = os.path.join(a.dir, 'tb.log')
    if os.path.exists(log):
        st = [float(l) for l in open(log) if re.match(r'^\d{10}\.\d+\s*$', l)]
        if len(st) > 2:
            res['wall_s_start_to_first_edge'] = round(st[1] - st[0], 1)
            per = [round(y - x, 1) for x, y in zip(st[1:], st[2:])]
            res['wall_s_per_cycle'] = dict(mean=round(sum(per) / len(per), 1), max=max(per), n=len(per))
    json.dump(res, open(os.path.join(a.dir, 'result.json'), 'w'), indent=1)
    brief = {k: v for k, v in res.items() if k != 'cycles'}
    print(json.dumps(brief))
    return res


def leak(a):
    """DC operating point with all inputs at their final levels, node set from final.ic of a finished run
    (leak.spice). With --hold-ns, instead a transient of that length from the final state (.ic, uic), every input at
    its final level, and the mean supply currents over its last tenth (leak_hold.spice: `meas` lines named
    `hold_v<supply>`).

    Why the hold: a .nodeset only starts the DC solution, which may then settle elsewhere. On the reduced netlists
    of the prebuilt 2P 1024x16 / 1024x32 and of rs_2p_1024x32d10 at typical it settled in a state that draws
    110 uA per kept bit (hundreds of nodes rail to rail from their nodeset): read current, not leakage. A 10 us
    hold stays in the run's state and settles: on healthy points it gave the DC currents within 0.1 % (prebuilt
    2P 512x32 and rs_2p_512x32d10, f4, typical; 2 us was still 4 % above), and 0.38 / 0.43 uA where the DC point
    gave 220 / 184 uA. Starting the DC solution from the hold's end is no cure: it broke a healthy point."""
    meta = json.load(open(os.path.join(a.dir, 'tb.json')))
    hold = getattr(a, 'hold_ns', None)
    tb = open(os.path.join(a.dir, 'tb.spice')).read().split('\n')
    out = []
    for l in tb:
        if l.startswith('.tran') or l.startswith('.ic') or l.startswith('.save'):
            continue
        m = re.match(r'^(V\S+ \S+ 0) PWL\((.*)\)$', l)
        if m:
            l = '%s %s' % (m.group(1), m.group(2).split()[-1])
        if l.strip() == '.control':
            break
        out.append(l)
    ns = []
    for line in open(os.path.join(a.dir, 'final.ic')):
        m = re.match(r'\.ic\s+(v\(\S+\))\s*=\s*(\S+)', line.strip(), re.I)
        # only nodes inside the macro: a top-level node that sees nothing but its voltage source has no matrix
        # diagonal, and ngspice with KLU aborts on a .nodeset for it
        if m and m.group(1).lower().startswith('v(xdut.'):
            ns.append('.%s %s=%s' % ('ic' if hold else 'nodeset', m.group(1), m.group(2)))
    out += ns
    # Nodes that only see capacitors (floating layout shapes: 13,132 of the 42,491 nodes of the 64x64 macro) make
    # the DC matrix singular.  rshunt puts 1e15 ohm from every node to ground: on a netlist without such nodes the
    # supply currents change by 0.004 % (runs/leak_rshunt_check: cone netlist with and without).
    out.append('.option rshunt=1e15')
    sups = [s.lower() for s in meta['supplies']] + (['tiehi'] if any(l.startswith('Vtiehi ') for l in tb) else [])
    if hold:
        name = 'leak_hold.spice'
        out.append('.save ' + ' '.join('i(v%s)' % s for s in sups))
        out += ['.control', 'pre_osdi %s/libs.tech/ngspice/osdi/psp103.osdi' % PDK, 'set num_threads=1',
                'tran 100p %gn 0 %gn uic' % (hold, max(1.0, hold / 100.0))]
        out += ['meas tran hold_v%s avg i(v%s) from=%gn to=%gn' % (s, s, 0.9 * hold, hold) for s in sups]
        out += ['wrnodev leak_hold.ic', 'rusage time', 'quit', '.endc', '.end']
    else:
        name = 'leak.spice'
        out += ['.control', 'pre_osdi %s/libs.tech/ngspice/osdi/psp103.osdi' % PDK, 'op',
                'print %s' % ' '.join('i(v%s)' % s for s in sups),
                'wrnodev leak_op.ic', 'rusage time', 'quit', '.endc', '.end']
    open(os.path.join(a.dir, name), 'w').write('\n'.join(out) + '\n')
    print('wrote %s/%s (%d %s)' % (a.dir, name, len(ns), 'initial conditions' if hold else 'nodesets'))


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest='cmd', required=True)
    g = sub.add_parser('gen')
    g.add_argument('--cfg', required=True)
    g.add_argument('--corner', required=True, choices=list(CORNERS))
    g.add_argument('--period', type=float, required=True, help='ns')
    g.add_argument('--out', required=True)
    g.add_argument('--ops')
    g.add_argument('--slew', type=float, default=0.05)
    g.add_argument('--setup-frac', type=float, default=0.25, help='inputs change this fraction of T before the rising edge')
    g.add_argument('--load-pf', type=float, default=0.005)
    g.add_argument('--idle-ns', type=float, default=0.0)
    g.add_argument('--port-skew', type=float, default=0.0, help='ns added to every time of port p, times p')
    g.add_argument('--t0', type=float, default=0.0)
    g.add_argument('--tstep-ps', type=float, default=10.0)
    g.add_argument('--tmax-ps', type=float, default=200.0, help='largest internal time step')
    g.add_argument('--threads', type=int, default=1)
    g.add_argument('--reltol', type=float, default=1e-3)
    g.add_argument('--abstol', type=float, default=1e-12)
    g.add_argument('--vntol', type=float, default=1e-6)
    g.add_argument('--chgtol', type=float, default=1e-17,
                   help='ngspice default 1e-14 C disables time-step control on fF nodes (inverter chain: +21 %% delay)')
    g.add_argument('--gmin', type=float, default=0.0)
    g.add_argument('--method', default='trap')
    g.add_argument('--save', default='')
    c = sub.add_parser('check')
    c.add_argument('--dir', required=True)
    lk = sub.add_parser('leak')
    lk.add_argument('--dir', required=True)
    lk.add_argument('--hold-ns', type=float, help='a transient of this length from the final state, not the DC point')
    a = ap.parse_args()
    {'gen': gen, 'check': check, 'leak': leak}[a.cmd](a)


if __name__ == '__main__':
    main()
