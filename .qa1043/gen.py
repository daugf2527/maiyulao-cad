import ezdxf, math, sys
d=ezdxf.new("R2018"); msp=d.modelspace()
# A: GIS-like long polylines in model space
for i in range(4000):
    pts=[(i*10+math.cos(k*0.01)*5, k*0.5, 0.2 if k%7==0 else 0) for k in range(400)]
    msp.add_lwpolyline(pts, format="xyb")
# B: block of polylines + empty texts, inserted many times
b=d.blocks.new("B")
for j in range(200):
    b.add_lwpolyline([(j,0,0.3),(j+1,1,0),(j+2,0,0),(j,0,0)], format="xyb")
    b.add_text("", dxfattribs={"insert":(j,0)})
    b.add_lwpolyline([(j,5)])
for k in range(1500):
    msp.add_blockref("B",(k*30.0, -500.0))
d.saveas(sys.argv[1])
