import ezdxf
for name,val in [("e","主卧室\\P24平米"),("f","主卧室\\P面积：24㎡"),("g","会议室\\P层高3.0m"),("h","OFFICE\\PS=18.5m2")]:
    doc=ezdxf.new(); doc.header["$INSUNITS"]=4; msp=doc.modelspace()
    for d in (0,240):
        msp.add_lwpolyline([(-d,-d),(6000+d,-d),(6000+d,4000+d),(-d,4000+d)],close=True,dxfattribs={"layer":"WALL"})
    msp.add_mtext(val,dxfattribs={"insert":(3000,2000),"char_height":250,"layer":"TEXT"})
    doc.saveas(f"{name}.dxf")
