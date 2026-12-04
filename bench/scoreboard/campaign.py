#!/usr/bin/env python3
"""One macro of the scoreboard through the measurement method of bench/prebuilt/scripts: step by step, resumable.

  campaign.py prebuilt <words>x<bits>      <step>... [--jobs N] [--relaxed-slow ns] [--relaxed-typ ns]
  campaign.py prebuilt 2p:<words>x<bits>   <step>...   (a prebuilt macro with two read/write ports)
  campaign.py compiled <spec.toml>         <step>... [--jobs N] [--relaxed-slow ns] [--relaxed-typ ns]

A macro with two ports (prebuilt `2p:`, compiled `ports = "2rw"`) has both ports in every cone (the same bits of
each), word lines of both ports in every active row, and the two-port stimulus of sram_tb.py.

Steps, in this order (a step whose output exists is not repeated; remove the output to repeat it):
  prepare   extract the layout (magic, flat), prepare the netlist, write the configuration
  rows      the word lines the stimulus selects, from a run of the row decoder's cone alone
  reduce    gate capacitances; the cones of 4 and of 2 outputs; the rows the stimulus does not select frozen
  relaxed   runs at a relaxed period: slow corner (4 outputs), typical and fast corner (2 and 4 outputs, idle tail)
  scan      the shortest passing period at the slow corner: two rounds of points
  leak      static power at the typical and the fast corner (after relaxed)
  untied    compiled macros only, after relaxed: the netlist without the ties and with every output kept (the whole
            macro), against the tied cone of four
  collect   the numbers of this macro -> results/<name>.json

Both sides go through the same scripts with the same options. What differs is the description of the pins
(cfg/<name>.json) and, for a compiled macro, the stimulus without the write-through cycle it does not have.

Reduced netlists (stated with every number that comes from them):
  * compiled macros only: the completion reports of the bits outside the cone are tied to "done" first
    (tie_netlist.py). A read of a compiled macro waits for every bit, so without that the cone of any output is
    the whole macro. The step `untied` runs one small macro both ways.
  * cone: the transistors that can influence the kept outputs, the rest as measured gate capacitance
    (cone_netlist.py); energy of the whole word by linear extrapolation from 2 and 4 kept outputs (cone_energy.py);
  * frozen rows: bitcells of rows the stimulus never selects lose their inverters and keep their access
    transistors (reduce_netlist.py --frozen pass); the testbench fails a run in which a frozen word line moves.
Leakage is not measured from a reduced netlist: see leakage.py.

RUSTSRAM_PDK_ROOT is the installed PDK (.../ihp-sg13g2). Run directories: bench/scoreboard/runs/ (not in git).
"""
import argparse, collections, glob, json, math, os, re, shutil, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..'))
S = os.path.join(ROOT, 'bench', 'prebuilt', 'scripts')
RUNS = os.path.join(HERE, 'runs')
CFG = os.path.join(HERE, 'cfg')
RESULTS = os.path.join(HERE, 'results')
sys.path.insert(0, S)

SUPPLIES = {'prebuilt': ['VDD', 'VDDARRAY'], 'compiled': ['VDD']}
# Points of the first round of the period scan, as factors on the clock-to-output delay of the relaxed run.
# A prebuilt macro is limited by its output (the next edge samples it: 256x8 passes at 1.03 times that delay); a
# compiled one by the end of its access (about 1.3 to 1.8 times). Wherever the first round lands, the second
# refines between the longest failing and the shortest passing period.
SCAN = {'prebuilt': [1.01, 1.03, 1.06, 1.1], 'compiled': [1.3, 1.42, 1.54, 1.66]}


def RELAXED(a):
    """The runs at a relaxed period: (netlist, corner, period ns, idle tail ns). The typical and the fast corner
    get an idle tail: energy is taken net of idle power, and the leakage starts from the final state."""
    return (('f4', 'slow', a.relaxed_slow, 0), ('f4', 'typ', a.relaxed_typ, 20), ('f2', 'typ', a.relaxed_typ, 20),
            ('f4', 'fast', a.relaxed_typ, 20), ('f2', 'fast', a.relaxed_typ, 20))


def pdk():
    root = os.environ.get('RUSTSRAM_PDK_ROOT')
    if not root:
        sys.exit('set RUSTSRAM_PDK_ROOT to the installed PDK (.../ihp-sg13g2)')
    os.environ['PDK_ROOT'] = os.path.dirname(root.rstrip('/'))
    return root


def sh(cmd, **kw):
    print('+ ' + ' '.join(str(c) for c in cmd), flush=True)
    return subprocess.run([str(c) for c in cmd], check=True, **kw)


def py(script, *args, **kw):
    return sh([sys.executable, os.path.join(S, script)] + list(args), **kw)


# Length of the hold transient that measures leakage where the DC point fails (sram_tb.leak).
LEAK_HOLD_NS = 10000


def end_current(d):
    """The supply current (A, all supplies) a finished run drew over the last tenth of a period before its end,
    the macro quiet (the relaxed typical and fast runs end with an idle tail); None without its raw file. A DC
    point that draws more than ten times this has left the run's state: on healthy points (2026-11-22) the DC
    point drew 0.4-0.7 times it, on the failed ones 200-1,000 times."""
    from sram_tb import read_raw
    raw, meta = os.path.join(d, 'tb.raw'), os.path.join(d, 'tb.json')
    if not (os.path.exists(raw) and os.path.exists(meta)):
        return None
    tb = json.load(open(meta))
    names, data = read_raw(raw)
    t = data[:, 0]
    m = t >= (tb['tend_ns'] - 0.1 * tb['period_ns']) * 1e-9
    cols = [k for k, n in enumerate(names) if n.startswith('i(v')]
    if not cols or not m.any():
        return None
    return -float(sum(data[m, k].mean() for k in cols))



def timeout_args():
    """`RUSTSRAM_RUN_TIMEOUT=<s>`: the wall-clock limit of one simulation (run_points.py
    --timeout, 28800 s by default). The relaxed runs of the prebuilt 2048x64 hit the
    default at every corner (2026-11-14, FAIL with no errors): its cone keeps 1024 rows."""
    t = os.environ.get('RUSTSRAM_RUN_TIMEOUT')
    return ['--timeout', str(int(t))] if t else []

class Macro:
    def __init__(self, side, what):
        self.side = side
        self.pdk = pdk()
        if side == 'prebuilt':
            lib = os.path.join(self.pdk, 'libs.ref', 'sg13g2_sram')
            self.two = what.startswith('2p:')
            size = what[3:] if self.two else what
            kind = '2P' if self.two else '1P'
            hits = glob.glob(os.path.join(lib, 'gds', 'RM_IHPSG13_%s_%s_c*.gds' % (kind, size)))
            if len(hits) != 1:
                sys.exit('no single prebuilt %s macro of size %s' % (kind, size))
            self.gds = hits[0]
            self.top = os.path.basename(self.gds)[:-4]
            m = re.match(r'RM_IHPSG13_%s_(\d+)x(\d+)_c(\d)(_bm_bist)?$' % kind, self.top)
            self.words, self.bits, self.c = int(m.group(1)), int(m.group(2)), int(m.group(3))
            self.bm = bool(m.group(4))
            self.name = ('pb2_%dx%d' if self.two else 'pb_%dx%d') % (self.words, self.bits)
            self.lib = lib
            self.ops = None
        else:
            import tomllib
            self.spec_path = os.path.abspath(what)
            spec = tomllib.load(open(self.spec_path, 'rb'))
            self.spec = spec
            self.top = self.name = spec['name']
            self.words, self.bits = spec['words'], spec['width']
            self.two = spec['ports'] == '2rw'
            # The labelled copy of the layout: same shapes on every mask, a text label on every routed net, so that
            # the extraction names the word lines. (`rustsram verify` checks that both extract to the same devices
            # and the same capacitance.)
            self.gds = os.path.join(RUNS, 'build', self.name, self.name + '.probe.gds')
            self.ops = os.path.join(CFG, self.name + '.ops.json')
        self.supplies = SUPPLIES[side]
        # Prefixes of the ports' pins.
        self.prefixes = ['A_', 'B_'] if self.two else (['A_'] if side == 'prebuilt' else [''])

    # ---- paths
    def run(self, suffix):
        return os.path.join(RUNS, '%s_%s' % (self.name, suffix))

    def cfg(self, variant=''):
        return os.path.join(CFG, '%s%s.json' % (self.name, variant))

    def keep(self, n):
        """Output pins of a cone: evenly spread bits, both ends included."""
        bits = sorted(set(round(i * (self.bits - 1) / (n - 1)) for i in range(n)))
        return ['%sDOUT_%d' % (p, b) for p in self.prefixes for b in bits]

    def ops_args(self):
        return ['--ops', self.ops] if self.ops else []

    # ---- steps
    def prepare(self, a):
        os.makedirs(RUNS, exist_ok=True)
        os.makedirs(CFG, exist_ok=True)
        if self.side == 'compiled' and not os.path.exists(self.gds):
            build = os.environ.get('RUSTSRAM_BUILD', os.path.join(ROOT, 'target', 'release', 'examples', 'build'))
            sh([build, self.pdk, os.path.join(RUNS, 'build'), self.spec_path])
        flat = self.run('magic_flat')
        if not os.path.exists(os.path.join(flat, self.top + '.spice')):
            sh([os.path.join(S, 'extract_magic.sh'), self.gds, self.top, flat, 'flat', a.extract_mem, '28800'])
        dut = self.run('dut')
        if not os.path.exists(os.path.join(dut, 'dut.spice')):
            py('prep_netlist.py', '--spice', os.path.join(flat, self.top + '.spice'),
               '--ext', os.path.join(flat, 'ext', self.top + '.ext'), '--top', self.top, '--out', dut)
        if self.side == 'compiled':
            sh([sys.executable, os.path.join(HERE, 'scoreboard.py'), 'cfg', self.spec_path, dut, self.cfg(), self.ops])
            return
        pins = json.load(open(os.path.join(dut, 'pins.json')))['pins']
        ports = []
        for p in self.prefixes:
            port = dict(clk=p + 'CLK', men=p + 'MEN', wen=p + 'WEN', ren=p + 'REN', addr=p + 'ADDR_{i}',
                        din=p + 'DIN_{i}', dout=p + 'DOUT_{i}')
            if self.bm:
                port['bm'] = p + 'BM_{i}'
            for role, pin in port.items():
                if pin.replace('{i}', '0') not in pins:
                    sys.exit('%s: pin %s (%s) is not a pin of the extracted netlist' % (self.top, pin, role))
            ports.append(port)
        if self.two:
            core = 'RM_IHPSG13_2P_core_behavioral%s_ideal.v' % ('_bm_bist' if self.bm else '')
        else:
            core = 'RM_IHPSG13_1P_core_behavioral%s.v' % ('_bm_bist' if self.bm else '')
        liberty = {}
        os.makedirs(os.path.join(RUNS, 'liberty'), exist_ok=True)
        for corner, tag in (('slow', 'slow_1p08V_125C'), ('typ', 'typ_1p20V_25C'), ('fast', 'fast_1p32V_m55C')):
            lib = os.path.join(self.lib, 'lib', '%s_%s.lib' % (self.top, tag))
            out = os.path.join(RUNS, 'liberty', '%s_%s.json' % (self.name, tag))
            if os.path.exists(lib):
                r = subprocess.run([sys.executable, os.path.join(S, 'liberty_ref.py'), lib], check=True,
                                   capture_output=True, text=True)
                open(out, 'w').write(r.stdout)
                liberty[corner] = os.path.relpath(out, CFG)
        cfg = dict(name=self.top, dut=os.path.relpath(dut, CFG), words=self.words, bits=self.bits, mux=self.c,
                   ports=ports, supplies=self.supplies, grounds=['VSS', 'SUB'], liberty=liberty,
                   verilog=dict(files=[os.path.join(self.lib, 'verilog', self.top + '.v'),
                                       os.path.join(self.lib, 'verilog', core)], defines=['FUNCTIONAL']))
        cfg['tie_high'] = [p + 'DLY' for p in self.prefixes if p + 'DLY' in pins]
        if not cfg['tie_high']:
            del cfg['tie_high']
        if any('_BIST_' in p for p in pins):
            cfg['tie_low_regex'] = '^[AB]_BIST_'
        json.dump(cfg, open(self.cfg(), 'w'), indent=1)
        print('wrote', self.cfg())

    def variant(self, tag, dut_pattern):
        cfg = json.load(open(self.cfg()))
        cfg['dut'] = os.path.relpath(dut_pattern, CFG)
        json.dump(cfg, open(self.cfg('_' + tag), 'w'), indent=1)
        return self.cfg('_' + tag)

    def gatecap(self, corner):
        out = self.run('gatecap_' + corner)
        if not os.path.exists(os.path.join(out, 'gatecap.json')):
            py('gate_cap.py', '--dut', self.run('dut'), '--corner', corner, '--out', out, stdout=subprocess.DEVNULL)
        return os.path.join(out, 'gatecap.json')

    def components(self):
        """Word lines of the whole netlist: {node: representative of its resistor-connected group}."""
        from sram_tb import find_pairs, find_rows
        src = os.path.join(self.run('dut'), 'dut.spice')
        pairs = find_pairs(src, tuple(self.supplies))
        rows = find_rows(src, pairs, tuple(self.supplies))
        parent = {}

        def find(x):
            while parent.get(x, x) != x:
                x = parent[x]
            return x
        for line in open(src):
            if line[:1] == 'R':
                t = line.split()
                ra, rb = find(t[1]), find(t[2])
                if ra != rb:
                    parent[max(ra, rb)] = min(ra, rb)
        return rows, find

    def rows(self, a):
        out = self.run('rows.json')
        if os.path.exists(out):
            return
        import numpy as np
        from sram_tb import read_raw
        rows, find = self.components()
        if not rows:
            sys.exit('no word lines found in the netlist')
        if self.side == 'compiled':
            # A compiled macro ends an access when every bit has been read: the cone of its word lines is the
            # whole macro. Its word lines have names instead (n_wl<row>, from the labelled layout), and the row
            # of a word is its address divided by the words per row.
            mux = self.spec.get('column_mux', 1)
            w = self.words
            groups = {find(n): n for n in rows}
            # nodemap.tsv of prep_netlist.py: the node of the prepared netlist, then its name in the extraction.
            # The word lines of a port: n_wl<row>, or n_a_wl<row> and n_b_wl<row> with two ports.
            heads = ['n_%swl' % p.lower() for p in self.prefixes]
            names = {}
            for line in open(os.path.join(self.run('dut'), 'nodemap.tsv')):
                node, _, label = line.rstrip('\n').partition('\t')
                low = label.lower()
                for h in heads:
                    if low.startswith(h) and low[len(h):].isdigit():
                        names[(h, int(low[len(h):]))] = node
            wanted = sorted(set(a_ // mux for a_ in (0, w - 1, w // 3)))
            missing = [(h, r) for h in heads for r in wanted if (h, r) not in names or find(names[(h, r)]) not in groups]
            if missing:
                sys.exit('no word line named n_wl<row> (per port) for %s' % missing)
            active = sorted(groups[find(names[(h, r)])] for h in heads for r in wanted)
            res = dict(word_lines=dict(total=len(rows), cells_per_word_line=sorted(set(len(v) for v in rows.values())),
                                       active_in_stimulus=active, word_lines_per_row=float(len(heads)), rows=wanted),
                       method='by name: the labelled layout names the word line of row r n_wl<r>, and a word is in row '
                              'address / words per row; a run with a wrong row fails (a frozen word line moves)',
                       ok=True)
            json.dump(res, open(out, 'w'), indent=1)
            print(json.dumps(res['word_lines'])[:300])
            return
        nodes = self.run('wl_nodes.txt')
        open(nodes, 'w').write('\n'.join(sorted(rows)) + '\n')
        dut = self.run('wl_typ_dut')
        py('cone_netlist.py', '--dut', self.run('dut'), '--keep-nodes', '@' + nodes, '--gate-cap', self.gatecap('typ'),
           '--supplies', ','.join(self.supplies), '--out', dut, stdout=subprocess.DEVNULL)
        cfg = self.variant('wl', dut)
        # The three addresses of the stimulus, read once each.
        w = self.words
        ops = [dict(op='nop'), dict(op='nop'), dict(op='read', addr=0), dict(op='read', addr=w - 1),
               dict(op='read', addr=w // 3), dict(op='nop')]
        if self.two:
            # Both ports read the same address in one cycle: the word lines of both ports of the row.
            ops = [dict(ports=[o, dict(o)]) for o in ops]
        ops_file = self.run('wl_ops.json')
        json.dump(ops, open(ops_file, 'w'))
        run = self.run('wl_run')
        shutil.rmtree(run, ignore_errors=True)
        py('sram_tb.py', 'gen', '--cfg', cfg, '--corner', 'typ', '--period', str(a.relaxed_typ), '--out', run,
           '--ops', ops_file, '--save', ','.join('xdut.' + n.lower() for n in sorted(rows)), stdout=subprocess.DEVNULL)
        sh([os.path.join(S, 'run_ngspice.sh'), run, 'tb.spice', '8G', '14400'])
        names, data = read_raw(os.path.join(run, 'tb.raw'))
        meta = json.load(open(os.path.join(run, 'tb.json')))
        vdd = meta['vdd']
        col = {n: i for i, n in enumerate(names)}
        # From the first clock edge on: before it, a word line may rise while the macro powers up (every word line
        # of the prebuilt two-port 256x8 does).
        live = data[:, 0] >= meta['tk_ns'][0] * 1e-9
        active = sorted(n for n in rows if data[live, col['v(xdut.%s)' % n.lower()]].max() > 0.5 * vdd)
        cells = sorted(set(len(rows[n]) for n in rows))
        # Three addresses in three rows; a row may be driven as several word lines (from the middle).
        per_row = len(active) / 3.0
        ok = len(active) >= 3 and per_row == int(per_row) and len(rows) % int(per_row) == 0
        res = dict(word_lines=dict(total=len(rows), cells_per_word_line=cells, active_in_stimulus=active,
                                   word_lines_per_row=per_row),
                   method='row decoder cone (cone_netlist.py --keep-nodes: every word line), typical corner, '
                          'three reads at the addresses of the stimulus; a word line is active when it passes VDD/2 '
                          'after the first clock edge',
                   ok=ok)
        json.dump(res, open(out, 'w'), indent=1)
        print(json.dumps(res['word_lines'])[:300])
        if not ok:
            os.rename(out, out + '.failed')
            sys.exit('%d active word lines for three addresses: not understood' % len(active))

    def reduce(self, a, untied=False):
        active = json.load(open(self.run('rows.json')))['word_lines']['active_in_stimulus']
        rows, find = self.components()
        active_groups = set(find(n) for n in active)
        from sram_tb import find_pairs, find_rows
        # (prefix of the netlist, corner, kept outputs, tied): `u` is the untied netlist of a compiled macro.
        jobs = [('f', corner, n, self.side == 'compiled')
                for corner, kept in (('slow', [4]), ('typ', [2, 4]), ('fast', [2, 4])) for n in kept]
        if untied:
            # Every output: the cone of four held the whole macro only while every bit's report fed the completion
            # (the drawn periphery from v5 reports once per leaf of the sense enable, and the cone of four of its
            # 64x64 kept 6,503 of 34,205 transistors).
            jobs = [('u', 'slow', self.bits, False), ('u', 'typ', self.bits, False)]
        for prefix, corner, n, tied in jobs:
            if True:
                out = self.run('%s%d_%s_dut' % (prefix, n, corner))
                if os.path.exists(os.path.join(out, 'reduce.json')):
                    continue
                source = self.run('dut')
                if tied:
                    # A compiled macro: the bits outside the cone report "done" (tie_netlist.py).
                    source = self.run('tied%d_dut' % n)
                    if not os.path.exists(os.path.join(source, 'tie.json')):
                        sh([sys.executable, os.path.join(HERE, 'tie_netlist.py'), '--dut', self.run('dut'),
                            '--ties', os.path.join(RUNS, 'build', self.name, self.name + '.ties.json'),
                            '--set', str(n), '--out', source])
                cone = self.run('cone%d_%s_dut' % (n, corner))
                py('cone_netlist.py', '--dut', source, '--keep-pins', ','.join(self.keep(n)),
                   '--gate-cap', self.gatecap(corner), '--supplies', ','.join(self.supplies), '--out', cone,
                   stdout=subprocess.DEVNULL)
                # The word lines of the cone that belong to an active row, by their names in the cone.
                src = os.path.join(cone, 'dut.spice')
                cone_rows = find_rows(src, find_pairs(src, tuple(self.supplies)), tuple(self.supplies))
                keep = sorted(w for w in cone_rows if find(w) in active_groups)
                if not keep:
                    sys.exit('no word line of the cone belongs to a row of the stimulus')
                py('reduce_netlist.py', '--dut', cone, '--keep', ','.join(keep), '--out', out, '--frozen', 'pass',
                   '--supplies', ','.join(self.supplies))
                shutil.copy(os.path.join(cone, 'cone.json'), os.path.join(out, 'cone.json'))
                if tied:
                    shutil.copy(os.path.join(source, 'tie.json'), os.path.join(out, 'tie.json'))
                shutil.rmtree(cone)
        if untied:
            self.variant(self.untied_tag(), self.run(self.untied_tag() + '_{corner}_dut'))
            return
        for n in (2, 4):
            self.variant('f%d' % n, self.run('f%d_{corner}_dut' % n))

    def untied_tag(self):
        """Name of the untied netlist: `u<bits>`, every output kept (before 2026-11-13: `u4`, the cone of four)."""
        return 'u%d' % self.bits

    def untied(self, a):
        """A compiled macro without the ties and with every output kept: the whole macro. One run at
        the slow and one at the typical corner at the relaxed periods, compared with the tied runs."""
        if self.side != 'compiled':
            sys.exit('only a compiled macro has ties')
        self.reduce(a, untied=True)
        tag = self.untied_tag()
        corners = (('slow', a.relaxed_slow, 0), ('typ', a.relaxed_typ, 20))
        # Both corners at once: a whole-macro run of the large sizes takes a day or more (2P 512x32 at slow,
        # 2026-11-20: 10 of 15 cycles in 24 h, about 2.2 h a cycle), and one after the other doubled that.
        # run_points.py skips a completed result, so a restart repeats only what did not finish.
        procs = []
        for corner, period, idle in corners:
            cmd = [sys.executable, os.path.join(S, 'run_points.py'), '--cfg', self.cfg('_' + tag), '--corner', corner,
                   '--periods', '%g' % period, '--idle-ns', str(idle), '--out', self.run('%s_%s' % (tag, corner)),
                   '--jobs', '1'] + self.ops_args() + timeout_args()
            print('+ ' + ' '.join(cmd), flush=True)
            procs.append(subprocess.Popen(cmd))
        for p in procs:
            p.wait()
        res = {}
        for corner, period, idle in corners:
            pair = {}
            for variant in (tag, 'f4'):
                r = json.load(open(os.path.join(self.run('%s_%s' % (variant, corner)), 'T%g' % period, 'result.json')))
                pair[variant] = dict(passed=r.get('pass'), mos=(r.get('reduced') or {}).get('mos'),
                                     tcq_ns=max((r.get('tcq_rise_ns') or {}).get('max', 0),
                                                (r.get('tcq_fall_ns') or {}).get('max', 0)),
                                     energy_pj={k: v['mean'] for k, v in (r.get('energy_pj') or {}).items()})
            res[corner] = pair
            print(corner, json.dumps(pair))
        json.dump(res, open(self.run('untied.json'), 'w'), indent=1)

    def points(self, variant, corner, periods, idle, jobs):
        out = self.run('%s_%s' % (variant, corner))
        py('run_points.py', '--cfg', self.cfg('_' + variant), '--corner', corner,
           '--periods', ','.join('%g' % p for p in periods), '--idle-ns', str(idle), '--out', out,
           '--jobs', str(jobs), *self.ops_args(), *timeout_args())
        return json.load(open(os.path.join(out, 'summary.json')))

    def relaxed(self, a):
        procs = []
        for variant, corner, period, idle in RELAXED(a):
            out = self.run('%s_%s' % (variant, corner))
            done = os.path.join(out, 'T%g' % period, 'result.json')
            # Only the result of a completed simulation counts (run_points.py repeats the others).
            if os.path.exists(done) and json.load(open(done)).get('completed', False):
                continue
            cmd = [sys.executable, os.path.join(S, 'run_points.py'), '--cfg', self.cfg('_' + variant), '--corner', corner,
                   '--periods', '%g' % period, '--idle-ns', str(idle), '--out', out, '--jobs', '1'] + self.ops_args() \
                + timeout_args()
            print('+ ' + ' '.join(cmd), flush=True)
            procs.append(subprocess.Popen(cmd))
            if len(procs) >= a.jobs:
                procs.pop(0).wait()
        for p in procs:
            p.wait()
        for variant, corner, period, _ in RELAXED(a):
            r = json.load(open(os.path.join(self.run('%s_%s' % (variant, corner)), 'T%g' % period, 'result.json')))
            print('%s %s T=%g: %s, errors %s' % (variant, corner, period, 'PASS' if r.get('pass') else 'FAIL',
                                                 r.get('errors')))

    def scan(self, a):
        relaxed = json.load(open(os.path.join(self.run('f4_slow'), 'T%g' % a.relaxed_slow, 'result.json')))
        if not relaxed.get('pass'):
            sys.exit('the relaxed run at the slow corner does not pass: no scan')
        tcq = max((relaxed.get('tcq_rise_ns') or {}).get('max', 0), (relaxed.get('tcq_fall_ns') or {}).get('max', 0))
        if not tcq:
            sys.exit('no clock-to-output delay in the relaxed run')
        grid = lambda t: round(t / 0.05) * 0.05
        first = sorted(set(grid(tcq * f) for f in SCAN[self.side]))
        s = self.points('f4', 'slow', first, 0, a.jobs)
        for _ in range(2):
            lo = s['longest_failing_ns'] if s['longest_failing_ns'] is not None else grid(tcq * 0.99)
            hi = s['shortest_passing_ns']
            if hi is None or hi <= lo or (hi - lo) / hi <= a.resolution:
                break
            more = sorted(set(grid(lo + (hi - lo) * k / 4.0) for k in (1, 2, 3)) - {lo, hi})
            if not more:
                break
            s = self.points('f4', 'slow', more, 0, a.jobs)
        print(json.dumps({k: v for k, v in s.items() if k != 'points'}))

    def core_leakage(self, corner):
        """Supply power in watts of the two inverters of one bitcell that holds a value, at a corner: what a
        frozen cell no longer draws. The four transistors are the extracted ones of the first cell of the
        whole netlist; the two storage nodes start from the rails (.nodeset) and must end there."""
        from sram_tb import CORNERS, PDK, find_pairs
        out = self.run('core_' + corner)
        res = os.path.join(out, 'core.json')
        if os.path.exists(res):
            return json.load(open(res))['watts']
        rows, _ = self.components()
        src = os.path.join(self.run('dut'), 'dut.spice')
        pairs = find_pairs(src, tuple(self.supplies))
        x, y, _ = pairs[sorted(i for v in rows.values() for i in v)[0]]
        lib, vdd, temp = CORNERS[corner]
        rails = set(self.supplies) | {'VSS'}
        mos = []
        for line in open(src):
            if line[:1] == 'N':
                t = line.split()
                if t[2] in (x, y) and (t[1] in (x, y) or t[3] in (x, y)) and {t[1], t[3]} - {x, y} <= rails:
                    mos.append(line.strip())
        # Two inverters: a pull-up and a pull-down per storage node. A device drawn with fingers is extracted as
        # one transistor per finger (the pull-down of the two-port cell has two), so what is checked is that each
        # node has transistors to both rails and nothing else is between the nodes and the rails.
        kinds = set()
        for line in mos:
            t = line.split()
            drain_or_source = t[1] if t[1] in (x, y) else t[3]
            rail = (set((t[1], t[3])) - {x, y}).pop() if set((t[1], t[3])) - {x, y} else None
            kinds.add((drain_or_source, rail == 'VSS' or rail == 'SUB'))
        if len(mos) < 4 or len(kinds) != 4:
            sys.exit('%d transistors between the storage nodes of a cell and the rails (%s), expected a pull-up and a '
                     'pull-down for each node' % (len(mos), sorted(kinds)))
        os.makedirs(out, exist_ok=True)
        deck = ['* the two inverters of one bitcell, corner %s' % corner,
                '.lib %s/libs.tech/ngspice/models/cornerMOSlv.lib %s' % (PDK, lib),
                '.include %s' % os.path.join(self.run('dut'), 'models.spice'),
                '.option temp=%g tnom=27 gmin=1e-15 abstol=1e-15' % temp, 'vsup sup 0 %g' % vdd]
        ren = {s_: 'sup' for s_ in self.supplies}
        ren.update({'VSS': '0', 'SUB': '0', x: 'x', y: 'y'})
        for line in mos:
            t = line.split()
            deck.append(' '.join([t[0]] + [ren.get(n, n) for n in t[1:5]] + t[5:]))
        deck += ['.nodeset v(x)=0 v(y)=%g' % vdd, '.control',
                 'pre_osdi %s/libs.tech/ngspice/osdi/psp103.osdi' % PDK, 'op', 'let leak = -i(vsup)',
                 'let low = v(x)', 'let high = v(y)', 'print leak', 'print low', 'print high', 'quit', '.endc', '.end']
        open(os.path.join(out, 'core.spice'), 'w').write('\n'.join(deck) + '\n')
        r = subprocess.run(['ngspice', '-b', 'core.spice'], cwd=out, capture_output=True, text=True)
        open(os.path.join(out, 'core.log'), 'w').write(r.stdout + r.stderr)
        val = {m.group(1): float(m.group(2)) for m in re.finditer(r'^(leak|low|high) = (\S+)', r.stdout, re.M)}
        if set(val) != {'leak', 'low', 'high'} or abs(val['low']) > 0.05 * vdd or abs(val['high'] - vdd) > 0.05 * vdd \
                or not val['leak'] > 0:
            sys.exit('the cell core does not hold its state or draws no current: %s (see %s)' % (val, out))
        json.dump(dict(corner=corner, vdd=vdd, amperes=val['leak'], watts=val['leak'] * vdd, transistors=mos),
                  open(res, 'w'), indent=1)
        return val['leak'] * vdd

    def leak(self, a):
        """Static power of the whole macro at the typical and the fast corner, clock stopped after the stimulus:
        DC operating points of the two reduced netlists from the final state of their relaxed runs, extended
        linearly to every bit, plus what the frozen cells no longer draw (core_leakage). Where a DC point left the
        run's state (it draws more than ten times what the run drew at its quiet end), a 10 us hold transient from
        the final state measures that netlist instead; it agrees with the DC point within 0.1 % where both hold.
        `measured_2` / `measured_4` say which."""
        from sram_tb import CORNERS
        rows, find = self.components()
        active = set(find(n) for n in json.load(open(self.run('rows.json')))['word_lines']['active_in_stimulus'])
        cells = set(i for v in rows.values() for i in v)
        kept = set(i for w, v in rows.items() if find(w) in active for i in v)
        res = {}
        for corner in ('typ', 'fast'):
            vdd = CORNERS[corner][1]
            watts, how = {}, {}
            for n in (2, 4):
                d = os.path.join(self.run('f%d_%s' % (n, corner)), 'T%g' % a.relaxed_typ)
                log = os.path.join(d, 'leak.log')
                if not os.path.exists(log) or 'i(v' not in open(log).read():
                    py('sram_tb.py', 'leak', '--dir', d, stdout=subprocess.DEVNULL)
                    sh([os.path.join(S, 'run_ngspice.sh'), d, 'leak.spice', '12G', '14400'])
                amps = [float(m.group(1)) for m in re.finditer(r'^i\(v\S+\) = (\S+)', open(log).read(), re.M)]
                if not amps:
                    sys.exit('no supply current in ' + log)
                how[n] = 'dc'
                # The DC point may settle away from the run's state (sram_tb.leak): it then draws far more than
                # the run itself did at its end, with the macro quiet. Measure by the hold there instead.
                tail = end_current(d)
                if tail is None or -sum(amps) > 10 * tail:
                    hlog = os.path.join(d, 'leak_hold.log')
                    if not os.path.exists(hlog) or 'hold_v' not in open(hlog).read():
                        py('sram_tb.py', 'leak', '--dir', d, '--hold-ns', '%g' % LEAK_HOLD_NS, stdout=subprocess.DEVNULL)
                        sh([os.path.join(S, 'run_ngspice.sh'), d, 'leak_hold.spice', '12G', '14400'])
                    amps = [float(m.group(1)) for m in re.finditer(r'^hold_v\S+\s*=\s*(\S+)', open(hlog).read(), re.M)]
                    if not amps:
                        sys.exit('no supply current in ' + hlog)
                    how[n] = 'hold_%gns' % LEAK_HOLD_NS + ('' if tail is None else ' (dc point %.3g A, run end %.3g A)'
                                                          % (-sum(float(m.group(1)) for m in re.finditer(
                                                              r'^i\(v\S+\) = (\S+)', open(log).read(), re.M)), tail))
                watts[n] = -sum(amps) * vdd
            core = self.core_leakage(corner)
            per_bit = (watts[4] - watts[2]) / 2.0
            reduced = watts[2] + (self.bits - 2) * per_bit
            res[corner] = dict(kept_2_uw=watts[2] * 1e6, kept_4_uw=watts[4] * 1e6, per_bit_slice_uw=per_bit * 1e6,
                               measured_2=how[2], measured_4=how[4],
                               reduced_all_bits_uw=reduced * 1e6, cell_core_pw=core * 1e12,
                               cells=len(cells), cells_with_core=len(kept), cells_frozen=len(cells) - len(kept),
                               total_uw=(reduced + (len(cells) - len(kept)) * core) * 1e6)
            print(corner, json.dumps(res[corner]))
        json.dump(dict(method=self.leak.__doc__, corners=res), open(self.run('leak.json'), 'w'), indent=1)

    def collect(self, a):
        os.makedirs(RESULTS, exist_ok=True)
        out = dict(name=self.name, top=self.top, side=self.side, words=self.words, bits=self.bits,
                   ports=2 if self.two else 1)
        rows = json.load(open(self.run('rows.json')))
        out['word_lines'] = rows['word_lines']
        for n, corner in ((4, 'slow'), (4, 'typ'), (2, 'typ')):
            d = self.run('f%d_%s_dut' % (n, corner))
            out.setdefault('netlists', {})['f%d_%s' % (n, corner)] = dict(
                cone=json.load(open(os.path.join(d, 'cone.json'))).get('mos_out'),
                frozen={k: v for k, v in json.load(open(os.path.join(d, 'reduce.json'))).items()
                        if k in ('rows', 'frozen_cells', 'mos_out', 'frozen')})
        s = json.load(open(os.path.join(self.run('f4_slow'), 'summary.json')))
        relaxed = json.load(open(os.path.join(self.run('f4_slow'), 'T%g' % a.relaxed_slow, 'result.json')))
        out['slow'] = dict(shortest_passing_ns=s['shortest_passing_ns'], longest_failing_ns=s['longest_failing_ns'],
                           points=[dict(period_ns=p['period_ns'], **{'pass': p['pass']}) for p in s['points']],
                           clock_to_output_ns=max((relaxed.get('tcq_rise_ns') or {}).get('max', 0),
                                                  (relaxed.get('tcq_fall_ns') or {}).get('max', 0)),
                           relaxed_period_ns=a.relaxed_slow)
        e = os.path.join(self.run('energy_typ.json'))
        py('cone_energy.py', '--a', os.path.join(self.run('f2_typ'), 'T%g' % a.relaxed_typ),
           '--b', os.path.join(self.run('f4_typ'), 'T%g' % a.relaxed_typ), '--out', e, stdout=subprocess.DEVNULL)
        out['typ'] = dict(relaxed_period_ns=a.relaxed_typ, energy=json.load(open(e)))
        if self.side == 'compiled':
            # The linear extension from two and four kept outputs holds for the prebuilt macros (checked
            # against a whole-macro run) and for a compiled macro of 8 bits (5 % high). On a wide compiled
            # macro a kept output keeps the leaves of the distribution trees with it, and the extension counts
            # them once per bit: 64x64 came out 2.6 times too high. The energy of a compiled macro is therefore
            # the run without ties (step `untied`: every bit's periphery present); without that run it is not
            # a result.
            u = self.run('untied.json')
            typ = (json.load(open(u)).get('typ') or {}) if os.path.exists(u) else {}
            untied = typ.get(self.untied_tag())
            method = 'untied netlist, every output kept (the whole macro), typical corner'
            if untied is None and typ.get('u4'):
                # Results from before 2026-11-13: the cone of four, which held every bit while each reported.
                untied = typ['u4']
                method = 'untied cone of four outputs (every bit present), typical corner'
            out['typ']['energy_method'] = method if untied else 'none: the run without ties is missing'
            out['typ']['energy_from_cones_pj'] = {k: v.get('mean') for k, v in
                                                  out['typ']['energy'].get('whole_macro_energy_pj', {}).items()}
            # Only a simulation that reached its end counts. A run stopped by the wall-clock limit has the
            # energy of the cycles it got to and no check of the cells (rs_1p_512x64d8, rs_1p_1024x32d8,
            # rs_2p_1024x16, rs_2p_512x32 had theirs taken, 2026-11-18). `passed` is no test: the old cones
            # of four failed on undefined background bits by design and their energy stands.
            tag = self.untied_tag() if typ.get(self.untied_tag()) is not None else 'u4'
            done = [json.load(open(f)).get('completed') for f in
                    glob.glob(os.path.join(self.run('%s_typ' % tag), 'T*', 'result.json'))]
            if untied and not (done and all(done)):
                out['typ']['energy_method'] = method + ': the run did not complete (wall-clock limit?), ' \
                    'so not a result; RUSTSRAM_RUN_TIMEOUT raises the limit'
                untied = None
            if untied and untied.get('energy_pj'):
                out['typ']['energy']['whole_macro_energy_pj'] = {k: dict(mean=v) for k, v in
                                                                 untied['energy_pj'].items()}
                out['typ']['energy']['untied_mos'] = untied.get('mos')
            else:
                out['typ']['energy']['both_pass'] = False
        if os.path.exists(self.run('leak.json')):
            out['leakage'] = json.load(open(self.run('leak.json')))
        # Outline: the LEF of the macro.
        lef = (os.path.join(self.lib, 'lef', self.top + '.lef') if self.side == 'prebuilt'
               else os.path.join(RUNS, 'build', self.name, self.name + '.lef'))
        size = re.search(r'^\s*SIZE\s+([0-9.]+)\s+BY\s+([0-9.]+)', open(lef).read(), re.M)
        out['outline_um'] = [float(size.group(1)), float(size.group(2))]
        out['area_um2'] = round(float(size.group(1)) * float(size.group(2)), 2)
        if self.side == 'compiled':
            out['column_mux'] = self.spec.get('column_mux', 1)
            out['differences_from_prebuilt'] = json.load(open(self.cfg())).get('differences_from_prebuilt', [])
        if self.side == 'prebuilt':
            out['liberty'] = {}
            for f in glob.glob(os.path.join(RUNS, 'liberty', self.name + '_*.json')):
                out['liberty'][os.path.basename(f)[len(self.name) + 1:-5]] = json.load(open(f))
        path = os.path.join(RESULTS, self.name + '.json')
        json.dump(out, open(path, 'w'), indent=1)
        print('wrote', path)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('side', choices=['prebuilt', 'compiled'])
    ap.add_argument('what')
    ap.add_argument('steps', nargs='+', choices=['prepare', 'rows', 'reduce', 'relaxed', 'scan', 'leak', 'untied', 'collect'])
    ap.add_argument('--jobs', type=int, default=3)
    ap.add_argument('--relaxed-slow', type=float, default=0.0, help='ns; default by rows')
    ap.add_argument('--relaxed-typ', type=float, default=0.0, help='ns; default by rows')
    ap.add_argument('--resolution', type=float, default=0.03, help='stop the scan when pass and fail are this close')
    ap.add_argument('--extract-mem', default='14G')
    a = ap.parse_args()
    m = Macro(a.side, a.what)
    # Several streams may walk the same sizes (from both ends of a list); one macro is measured by one at a time.
    # Exit status 3: another stream holds the macro; its finished steps are skipped when a stream comes back to it.
    import fcntl
    os.makedirs(RUNS, exist_ok=True)
    held = open(os.path.join(RUNS, m.name + '.campaign.lock'), 'w')
    try:
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        print('%s %s is being measured by another stream' % (a.side, m.name), flush=True)
        sys.exit(3)
    # Relaxed periods: twice what a macro of this many words needs at the slow corner, by a coarse rule that
    # holds for both sides (the prebuilt macros state 5 to 9.4 ns clock to output; ours recover in 5 to 14 ns).
    grow = 1.0 + max(0.0, math.log2(m.words / 256.0)) * 0.35
    if not a.relaxed_slow:
        a.relaxed_slow = round(14.0 * grow)
    if not a.relaxed_typ:
        a.relaxed_typ = round(9.0 * grow)
    for step in a.steps:
        print('== %s %s: %s' % (a.side, m.name, step), flush=True)
        getattr(m, step)(a)


if __name__ == '__main__':
    main()
