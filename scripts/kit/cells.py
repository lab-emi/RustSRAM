# klayout -b -r cells.py -rd gds=<file> : bounding boxes of memory-specific cells and the placement tree (read-only)
import pya, collections
ly = pya.Layout(); ly.read(gds)
t = ly.top_cells()[0]
print("top", t.name, t.dbbox())
for c in ly.each_cell():
    if c.name.startswith("RM_") or c.name.startswith("RSC_"):
        bb = c.dbbox()
        kids = collections.Counter()
        for i in c.each_inst():
            kids[i.cell.name] += (i.na * i.nb) if i.is_regular_array() else 1
        kids = {k: v for k, v in kids.items() if k.startswith("RM_") or k.startswith("RSC_")}
        print("%-44s %8.3f x %8.3f  at (%.3f, %.3f)  kids %s" % (c.name, bb.width(), bb.height(), bb.left, bb.bottom, dict(kids)))
