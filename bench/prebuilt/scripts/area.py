#!/usr/bin/env python3
"""Macro area: LEF SIZE, and the GDS bounding boxes (klayout must be on PATH for the GDS part).
usage: area.py <macro.lef> <macro.gds> <topcell> <words> <bits>"""
import json, re, subprocess, sys, os, tempfile
lef, gds, top, words, bits = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), int(sys.argv[5])
t = open(lef).read()
m = re.search(r'MACRO\s+%s\b.*?SIZE\s+([0-9.]+)\s+BY\s+([0-9.]+)' % re.escape(top), t, re.S)
w, h = float(m.group(1)), float(m.group(2))
out = dict(macro=top, lef_size_um=[w, h], lef_area_um2=round(w * h, 4), bits=words * bits,
           um2_per_bit=round(w * h / (words * bits), 4), bits_per_um2=round(words * bits / (w * h), 5))
script = '''
import pya, json
ly = pya.Layout(); ly.read(gds)
c = ly.cell(top)
bb = c.dbbox()
res = {"gds_bbox_um": [bb.left, bb.bottom, bb.right, bb.top], "gds_bbox_area_um2": bb.width()*bb.height()}
for name, l, d in (("prboundary_189_4", 189, 4), ("prboundary_189_0", 189, 0), ("sram_marker_25_0", 25, 0)):
    li = ly.find_layer(l, d)
    if li is not None:
        r = pya.Region(c.begin_shapes_rec(li)); r.merge()
        b = r.bbox()
        res[name] = {"bbox_um": [b.left*ly.dbu, b.bottom*ly.dbu, b.right*ly.dbu, b.top*ly.dbu], "area_um2": r.area()*ly.dbu*ly.dbu}
print("AREA_JSON " + json.dumps(res))
'''
with tempfile.NamedTemporaryFile('w', suffix='.py', delete=False) as f:
    f.write(script)
try:
    r = subprocess.run(['klayout', '-b', '-r', f.name, '-rd', 'gds=' + gds, '-rd', 'top=' + top], capture_output=True, text=True)
    for line in r.stdout.split('\n'):
        if line.startswith('AREA_JSON '):
            out.update(json.loads(line[10:]))
finally:
    os.unlink(f.name)
print(json.dumps(out, indent=1))
