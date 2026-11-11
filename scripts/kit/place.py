# klayout -b -r place.py -rd gds=<file> -rd cells=A,B,C : placements inside the named cells and their own shapes per layer (read-only)
import pya, collections
ly = pya.Layout(); ly.read(gds)
for name in cells.split(","):
    c = ly.cell(name)
    if c is None:
        print("no cell", name); continue
    print("==", name, c.dbbox())
    rows = []
    for i in c.each_inst():
        t = i.dtrans
        arr = (" array %dx%d a=(%g,%g) b=(%g,%g)" % (i.na, i.nb, i.da.x, i.da.y, i.db.x, i.db.y)) if i.is_regular_array() else ""
        rows.append("   %-40s %s (%.3f, %.3f)%s" % (i.cell.name, t.rot() if False else str(t).split(" ")[0], t.disp.x, t.disp.y, arr))
    lim = int(limit) if 'limit' in globals() else 40
    for r in rows[:lim]: print(r)
    if len(rows) > lim: print("   ... %d more" % (len(rows) - lim))
    per = collections.Counter()
    for li in ly.layer_indexes():
        n = c.shapes(li).size()
        if n:
            info = ly.get_info(li); per["%d/%d" % (info.layer, info.datatype)] = n
    print("   own shapes:", dict(per))
