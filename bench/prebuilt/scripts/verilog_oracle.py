#!/usr/bin/env python3
"""Expected outputs of a testbench run from the macro's own Verilog model, simulated with Icarus Verilog.

  verilog_oracle.py --dir <run dir with tb.json>

The SPICE checker (sram_tb.py check) judges the outputs with a small Python model of the memory.  This script
is the independent second source: it replays the same operations (tb.json) on the Verilog model named in the
macro configuration ("verilog": {"files": [...], "defines": [...]}) and writes <dir>/oracle.json with the
output word of every port after every cycle (x digits where the model does not know the value, e.g. words
that were never written).  `sram_tb.py check` compares both when oracle.json is present.
Zero-delay functional simulation: inputs are applied before the rising edge, outputs are read before the next.
"""
import argparse, collections, json, os, re, subprocess, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
try:
    from sram_tb import norm_ops
except ImportError:
    from sram_tb_mp import norm_ops


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--dir', required=True)
    a = ap.parse_args()
    meta = json.load(open(os.path.join(a.dir, 'tb.json')))
    cfg = json.load(open(meta['cfg']))
    base = os.path.dirname(meta['cfg'])
    vcfg = cfg.get('verilog')
    if not vcfg:
        sys.exit('no "verilog" entry in ' + meta['cfg'])
    files = [os.path.expanduser(f) if f.startswith('~') or os.path.isabs(f) else os.path.join(base, f) for f in vcfg['files']]
    pins = json.load(open(os.path.join(meta['dut'], 'pins.json')))['pins']
    skip = set(cfg.get('supplies', [])) | set(cfg.get('grounds', []))
    buses = collections.OrderedDict()
    for p in pins:
        if p in skip:
            continue
        m = re.match(r'^(.*)_(\d+)$', p)
        if m and (m.group(1) + '_0') in pins:
            buses[m.group(1)] = max(buses.get(m.group(1), 0), int(m.group(2)) + 1)
        else:
            buses[p] = 0                                  # scalar
    ports = cfg['ports']
    bits, words = meta['bits'], meta['words']
    abits = (words - 1).bit_length()
    full = (1 << bits) - 1
    cyc = norm_ops(meta['ops'], len(ports))

    def basename(pattern):
        return pattern.replace('_{i}', '')
    role_of = {}
    for pi, port in enumerate(ports):
        for role in ('clk', 'men', 'wen', 'ren', 'addr', 'din', 'bm', 'dout'):
            if role in port:
                role_of[basename(port[role])] = (pi, role)
    lowre = re.compile(cfg['tie_low_regex']) if cfg.get('tie_low_regex') else None
    decl, conn = [], []
    for name, width in buses.items():
        rng = '[%d:0] ' % (width - 1) if width else ''
        if name in role_of:
            pi, role = role_of[name]
            if role == 'dout':
                decl.append('wire %s%s;' % (rng, name))
            else:
                decl.append('reg %s%s = 0;' % (rng, name))
            conn.append('.%s(%s)' % (name, name))
        elif name in cfg.get('tie_high', []):
            conn.append('.%s(%s)' % (name, "{%d{1'b1}}" % max(width, 1)))
        elif lowre and lowre.match(name):
            conn.append('.%s(%s)' % (name, "{%d{1'b0}}" % max(width, 1)))
        else:
            sys.exit('pin without a role: ' + name)
    body = []
    last = [dict(addr=0, data=0, mask=full) for _ in ports]
    for k, row in enumerate(cyc):
        for pi, (port, o) in enumerate(zip(ports, row)):
            for key in ('addr', 'data', 'mask'):
                if key in o:
                    last[pi][key] = o[key]
                elif key == 'mask' and o['op'] in ('write', 'wthru'):
                    last[pi][key] = full
            vals = dict(men=0 if o['op'] == 'nop' else 1, wen=1 if o['op'] in ('write', 'wthru') or o.get('wen') else 0,
                        ren=1 if o['op'] in ('read', 'wthru') else 0)
            for role in ('men', 'wen', 'ren'):
                if role in port:
                    body.append("    %s = 1'b%d;" % (basename(port[role]), vals[role]))
            if 'addr' in port:
                body.append("    %s = %d'd%d;" % (basename(port['addr']), abits, last[pi]['addr']))
            if 'din' in port:
                body.append("    %s = %d'h%x;" % (basename(port['din']), bits, last[pi]['data']))
            if 'bm' in port:
                body.append("    %s = %d'h%x;" % (basename(port['bm']), bits, last[pi]['mask']))
        body.append('    #2;')
        for port in ports:
            body.append("    %s = 1'b1;" % basename(port['clk']))
        body.append('    #4;')
        for port in ports:
            body.append("    %s = 1'b0;" % basename(port['clk']))
        body.append('    #3;')
        fmt = ' '.join(['%h'] * len(ports))
        body.append('    $fdisplay(f, "%0d ' + fmt + '", ' + str(k) + ', ' + ', '.join(basename(p['dout']) for p in ports) + ');')
        body.append('    #1;')
    tb = ['`timescale 1ns/1ps', 'module oracle_tb;'] + ['  ' + d for d in decl] + \
         ['  %s dut (%s);' % (cfg['name'], ', '.join(conn)), '  integer f;', '  initial begin',
          '    f = $fopen("oracle.txt", "w");'] + body + ['    $fclose(f);', '    $finish;', '  end', 'endmodule']
    open(os.path.join(a.dir, 'oracle_tb.v'), 'w').write('\n'.join(tb) + '\n')
    defs = sum((['-D', d] for d in vcfg.get('defines', [])), [])
    r = subprocess.run(['iverilog', '-g2012', '-o', 'oracle.vvp'] + defs + ['oracle_tb.v'] + files, cwd=a.dir,
                       capture_output=True, text=True)
    if r.returncode:
        sys.exit('iverilog failed: ' + r.stderr[-2000:])
    r = subprocess.run(['vvp', 'oracle.vvp'], cwd=a.dir, capture_output=True, text=True)
    if r.returncode:
        sys.exit('vvp failed: ' + r.stderr[-2000:])
    out = {}
    for line in open(os.path.join(a.dir, 'oracle.txt')):
        t = line.split()
        out[int(t[0])] = t[1:]
    json.dump(dict(source=files, simulator='iverilog', cycles=out), open(os.path.join(a.dir, 'oracle.json'), 'w'), indent=1)
    print('wrote %s/oracle.json (%d cycles)' % (a.dir, len(out)))


main()
