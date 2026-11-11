# klayout -b -r pins.py -rd gds=<file> -rd cells=A,B : own shapes and texts of the named cells on pin, text and metal layers (read-only)
import pya
ly = pya.Layout(); ly.read(gds)
want = [(10,2),(10,25),(30,2),(30,25),(63,0),(50,0),(50,2),(50,25),(25,0),(8,2),(8,25)]
for name in cells.split(","):
    c = ly.cell(name)
    print("==", name, c.dbbox())
    for li in ly.layer_indexes():
        info = ly.get_info(li)
        if (info.layer, info.datatype) not in want: continue
        for s in c.shapes(li).each():
            if s.is_text():
                print("   %d/%d text %-14s at (%.3f, %.3f)" % (info.layer, info.datatype, s.text_string, s.text_dpos.x, s.text_dpos.y))
            else:
                b = s.dbbox()
                print("   %d/%d box (%.3f, %.3f; %.3f, %.3f) %s" % (info.layer, info.datatype, b.left, b.bottom, b.right, b.top, "" if s.is_box() else "polygon"))
