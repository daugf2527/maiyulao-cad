import sys, subprocess, tempfile, json, os
from pathlib import Path
sys.path.insert(0, ".hark_tmp")
from repro import build, png_runs
BIN=os.environ["MAIYULAO_CAD_BIN"]
tmp=Path(tempfile.mkdtemp())
for tag,kind,kw in [("cw30","cw",{"width":30}),("vw30","vw",{"width":30}),("p230","p2",{"width":30}),("taper28_32","vw",{"taper":[28,32]}),("cw5","cw",{"width":5}),("taper2_6","vw",{"taper":[2,6]})]:
    d=tmp/f"{tag}.dxf"; build(kind,d,**kw); pdf=tmp/f"{tag}.pdf"
    p=subprocess.run([BIN,"render",str(d),"-o",str(pdf),"--json"],capture_output=True,text=True)
    subprocess.run(["pdftoppm","-r","100","-png","-singlefile",str(pdf),str(tmp/tag)],check=True)
    print(tag,"pdf_raster_runs=",png_runs(tmp/f"{tag}.png"))
