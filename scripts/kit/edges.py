import pya
# klayout -zz -r edges.py -rd gds=<file> : metal and well extents at the edges of a kit array (read-only)
ly = pya.Layout(); ly.read(gds)
top = ly.top_cell()
dbu = ly.dbu
def flat(l, dt=0):
    li = ly.find_layer(l, dt)
    r = pya.Region(top.begin_shapes_rec(li)) if li is not None else pya.Region()
    r.merge(); return r
print("top", top.name, top.bbox().to_s())
for l,n in [(8,'M1'),(10,'M2'),(30,'M3'),(50,'M4'),(31,'NWell'),(25,'SRAM'),(1,'Activ'),(5,'GatPoly')]:
    r = flat(l)
    if r.is_empty(): print(n,"empty"); continue
    b = r.bbox(); print(f"{n}: n={r.count()} x {b.left*dbu:.3f}..{b.right*dbu:.3f} y {b.bottom*dbu:.3f}..{b.top*dbu:.3f}")
print("M3 polygons with left edge < -1.0 (y<5):")
k=0
for p in flat(30).each():
    b=p.bbox()
    if b.left*dbu < -1.0 and b.bottom*dbu < 5.0:
        print(f"   x {b.left*dbu:.3f}..{b.right*dbu:.3f} y {b.bottom*dbu:.3f}..{b.top*dbu:.3f}"); k+=1
        if k>=14: break
print("M2 polygons bottom < -1.0, x<6:")
k=0
for p in flat(10).each():
    b=p.bbox()
    if b.bottom*dbu < -1.0 and b.left*dbu < 6:
        print(f"   x {b.left*dbu:.3f}..{b.right*dbu:.3f} y {b.bottom*dbu:.3f}..{b.top*dbu:.3f}"); k+=1
        if k>=14: break
print("M2 left of 0:")
for p in flat(10).each():
    b=p.bbox()
    if b.left*dbu < 0.0 and b.bottom*dbu < 3: print(f"   x {b.left*dbu:.3f}..{b.right*dbu:.3f} y {b.bottom*dbu:.3f}..{b.top*dbu:.3f}")
print("M1 extremes:")
for p in flat(8).each():
    b=p.bbox()
    if (b.left*dbu < -1.3 or b.bottom*dbu < -1.2) and b.bottom*dbu<3 and b.left*dbu<3: print(f"   M1 x {b.left*dbu:.3f}..{b.right*dbu:.3f} y {b.bottom*dbu:.3f}..{b.top*dbu:.3f}")
print("NWell near left/bottom:")
for p in flat(31).each():
    b=p.bbox()
    if b.bottom*dbu<3 and b.left*dbu<3: print(f"   NW x {b.left*dbu:.3f}..{b.right*dbu:.3f} y {b.bottom*dbu:.3f}..{b.top*dbu:.3f}")
