# klayout -b -r gds_info.py -rd gds=<file> [-rd top=<cell>] : hierarchy, layers, text labels of a GDS (read-only)
import pya, collections
ly = pya.Layout(); ly.read(gds)
tops = [c.name for c in ly.top_cells()]
print("dbu", ly.dbu, "cells", ly.cells(), "top", tops)
t = ly.cell(top) if 'top' in globals() else ly.top_cells()[0]
bb = t.dbbox(); print("top", t.name, "bbox_um", bb.left, bb.bottom, bb.right, bb.top, "area_um2", bb.width()*bb.height())
# flat instance counts per cell
cnt = collections.Counter()
def walk(c, mult):
    for inst in c.each_inst():
        n = inst.na * inst.nb if inst.is_regular_array() else 1
        cnt[inst.cell.name] += mult*n
        walk(inst.cell, mult*n)
walk(t, 1)
for k, v in sorted(cnt.items(), key=lambda kv: -kv[1])[:60]:
    print("  inst", v, k)
print("layers:")
for li in ly.layer_indexes():
    info = ly.get_info(li)
    nshape = 0; ntext = 0
    it = t.begin_shapes_rec(li)
    while not it.at_end():
        if it.shape().is_text(): ntext += 1
        else: nshape += 1
        it.next()
    print("  %d/%d shapes=%d texts=%d" % (info.layer, info.datatype, nshape, ntext))
# top-level text labels
labs = collections.Counter()
for li in ly.layer_indexes():
    info = ly.get_info(li)
    for s in t.shapes(li).each():
        if s.is_text(): labs[(info.layer, info.datatype)] += 1
print("top-cell texts per layer:", dict(labs))
