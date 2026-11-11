# klayout -b -r flat.py -rd gds=<file> -rd cell=<name> -rd box=x0,y0,x1,y1 : merged flattened shapes per layer inside a window (read-only)
import pya
ly = pya.Layout(); ly.read(gds)
c = ly.cell(cell)
x0, y0, x1, y1 = [float(v) for v in box.split(",")]
win = pya.DBox(x0, y0, x1, y1)
names = {(1,0):"Activ",(5,0):"GatPoly",(6,0):"Cont",(8,0):"Metal1",(19,0):"Via1",(10,0):"Metal2",(29,0):"Via2",(30,0):"Metal3",(49,0):"Via3",(50,0):"Metal4",(31,0):"NWell",(14,0):"pSD",(25,0):"SRAM",(10,29):"M2res",(30,29):"M3res",(16,0):"l16",(7,0):"nSD",(46,0):"PWellBlock",(67,0):"Metal5"}
for li in ly.layer_indexes():
    info = ly.get_info(li)
    key = (info.layer, info.datatype)
    if key not in names: continue
    reg = pya.Region(c.begin_shapes_rec_overlapping(li, pya.Box(int(x0/ly.dbu), int(y0/ly.dbu), int(x1/ly.dbu), int(y1/ly.dbu))))
    reg.merge()
    reg &= pya.Region(pya.Box(int(x0/ly.dbu), int(y0/ly.dbu), int(x1/ly.dbu), int(y1/ly.dbu)))
    out = []
    for p in reg.each():
        b = p.bbox()
        out.append("(%.3f,%.3f;%.3f,%.3f)%s" % (b.left*ly.dbu, b.bottom*ly.dbu, b.right*ly.dbu, b.top*ly.dbu, "" if p.is_box() else "*"))
    if out: print("%-10s %s" % (names[key], " ".join(sorted(out))))
