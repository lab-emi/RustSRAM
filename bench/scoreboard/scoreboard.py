#!/usr/bin/env python3
"""The scoreboard of compiled macros against the PDK's prebuilt macros.

  scoreboard.py cfg <spec.toml> <prepared dut dir> <cfg.json> <ops.json>
      The configuration and the stimulus of bench/prebuilt/scripts/sram_tb.py for a compiled macro: the pin roles
      of its interface, and the stimulus of the prebuilt macros without the operations the compiled macro does
      not have (write-through: a compiled macro keeps its output during a write).

Both sides of the scoreboard are measured by the scripts of bench/prebuilt/scripts (same extraction, same netlist
preparation, same testbench, same checks); this file only describes the compiled macro to them.
"""
import json, os, re, sys, tomllib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, '..', 'prebuilt', 'scripts'))


def cfg(spec_path, dut, cfg_out, ops_out):
    import sram_tb
    spec = tomllib.load(open(spec_path, 'rb'))
    if spec['product'] != 'sram' or spec['ports'] not in ('1rw', '2rw'):
        sys.exit('only SRAMs with one or two read/write ports are described here')
    if not spec.get('chip_enable'):
        sys.exit('the stimulus needs a chip enable (idle cycles)')
    words, bits, mux = spec['words'], spec['width'], spec.get('column_mux', 1)
    mask = spec.get('write_mask', 'none')
    if mask not in ('bit', 'none'):
        sys.exit('a %s mask has no counterpart in the stimulus of the prebuilt macros' % mask)
    two = spec['ports'] == '2rw'
    ports = []
    for p in (('A_', 'B_') if two else ('',)):
        port = dict(clk=p + 'CLK', men=p + 'CE', wen=p + 'WE', addr=p + 'ADDR_{i}', din=p + 'DIN_{i}',
                    dout=p + 'DOUT_{i}')
        if mask == 'bit':
            port['bm'] = p + 'MASK_{i}'
        ports.append(port)
    here = os.path.dirname(os.path.abspath(cfg_out))
    out = dict(name=spec['name'], dut=os.path.relpath(dut, here),
               words=words, bits=bits, mux=mux, ports=ports, supplies=['VDD'], grounds=['VSS', 'SUB'])
    # The macro's own Verilog model as the second source of expected values (verilog_oracle.py).
    model = os.path.join(os.path.dirname(os.path.abspath(dut)), 'build', spec['name'], spec['name'] + '.v')
    if os.path.exists(model):
        out['verilog'] = dict(files=[os.path.relpath(model, here)], defines=[])
    differences = ['no write-through: the output keeps its value during a write (the write-through cycle of the '
                   'prebuilt stimulus is left out)', 'no BIST interface']
    ops = []
    if two:
        for o in sram_tb.default_ops_2p(words, bits, mux):
            row = []
            for x in o['ports']:
                if x['op'] == 'wthru':
                    # The cycle stays (the stimulus of both sides has the same cycles); the write-through
                    # becomes a write.
                    x = dict(x, op='write')
                    differences.append('no write-through: the write-through of the prebuilt stimulus is a write here')
                row.append(x)
            ops.append(dict(o, ports=row))
    else:
        for o in sram_tb.default_ops(words, bits, mux):
            if o['op'] == 'wthru':
                continue
            if 'mask' in o and mask != 'bit':
                differences.append('no bit mask: the masked write of the prebuilt stimulus is a full write here')
                o = {k: v for k, v in o.items() if k != 'mask'}
            ops.append(o)
    out['differences_from_prebuilt'] = sorted(set(differences))
    # The bitlines of the reference columns (numbered after the data columns): their cells time the accesses and
    # hold no data, so the internal check of stored data leaves them out (sram_tb.reference_cells). The prebuilt
    # macros' replica cells are not the array's cell and drop out of that check by their device signature.
    reference = []
    for line in open(os.path.join(dut, 'nodemap.tsv')):
        t = line.rstrip('\n').split('\t')
        m = re.match(r'n_(?:[ab]_)?bl[tc](\d+)$', t[1], re.I) if len(t) >= 2 else None
        if m and int(m.group(1)) >= bits * mux:
            reference.append(t[1])
    if reference:
        out['reference_bitlines'] = sorted(reference)
    json.dump(out, open(cfg_out, 'w'), indent=1)
    json.dump(ops, open(ops_out, 'w'), indent=1)
    print('wrote %s and %s (%d cycles)' % (cfg_out, ops_out, len(ops)))


def main():
    if len(sys.argv) == 6 and sys.argv[1] == 'cfg':
        cfg(*sys.argv[2:])
    else:
        sys.exit(__doc__)


if __name__ == '__main__':
    main()
