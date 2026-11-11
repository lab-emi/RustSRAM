import pya, sys, os
gds = os.environ["GDS"]; out = os.environ["OUT"]
w = int(os.environ.get("W", "2400"))
lv = pya.LayoutView()
lv.load_layout(gds, True)
lv.max_hier()
ly = lv.active_cellview().layout()
colors = {(8,0):0x3030ff,(10,0):0xff3030,(30,0):0x30b030,(50,0):0xd0a000,(67,0):0x9030c0,(31,0):0x808080,(1,0):0x207020,(5,0):0xc02080,(189,4):0x000000}
for lp in list(lv.each_layer()):
    key=(lp.source_layer, lp.source_datatype)
    if key in colors:
        lp.fill_color = colors[key]; lp.frame_color = colors[key]; lp.dither_pattern = 0 if key in ((189,4),(31,0)) else 3; lp.visible=True; lp.transparent=True
        if key in ((189,4),(31,0)): lp.dither_pattern = 1
    else:
        lp.visible = False
lv.set_config("background-color", "#ffffff")
lv.set_config("text-visible", "false")
box = os.environ.get("BOX")
if box:
    x0,y0,x1,y1 = [float(v) for v in box.split(",")]
    lv.zoom_box(pya.DBox(x0,y0,x1,y1))
    h = int(w*(y1-y0)/(x1-x0))
else:
    lv.zoom_fit()
    b = lv.box()
    h = int(w*b.height()/b.width())
lv.save_image(out, w, max(h,200))
