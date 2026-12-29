import os, subprocess, sys, tempfile, re, zlib, json
from pathlib import Path
import ezdxf
from PIL import Image
BIN = os.environ["MAIYULAO_CAD_BIN"]
def build(kind, path, width=5, ltname="DASHED", layer_lt=None, closed=False, taper=None):
    doc = ezdxf.new("R2010", setup=True)
    msp = doc.modelspace()
    attrs = {"linetype": ltname, "ltscale": 20}
    if layer_lt:
        doc.layers.add("L1", linetype=layer_lt); attrs = {"layer":"L1","linetype":"BYLAYER","ltscale":20}
    pts = [(0,0),(1000,0)] if not closed else [(0,0),(1000,0),(1000,600),(0,600)]
    w0, w1 = (width, width) if taper is None else taper
    if kind == "cw":
        e = msp.add_lwpolyline(pts, dxfattribs=attrs, close=closed); e.dxf.const_width = width
    elif kind == "vw":
        e = msp.add_lwpolyline([(x,y,w0,w1) for x,y in pts], format="xyse", dxfattribs=attrs, close=closed)
    else:
        p = msp.add_polyline2d(pts, dxfattribs=attrs, close=closed)
        for v in p.vertices: v.dxf.start_width = w0; v.dxf.end_width = w1
    msp.add_point((0, 1500)); msp.add_point((0,-900))
    doc.saveas(path)
def png_runs(png):
    im = Image.open(png).convert("L"); w, h = im.size; px = im.load(); best = 0
    for y in range(h):
        dark = [px[x, y] < 128 for x in range(w)]
        if sum(dark) < w * 0.2: continue
        runs = sum(1 for i in range(1, w) if dark[i] and not dark[i - 1]) + int(dark[0])
        best = max(best, runs)
    return best
def pdf_dash(pdf):
    data = pdf.read_bytes(); out=[]
    for m in re.finditer(rb"stream\r?\n(.*?)endstream", data, re.S):
        try: s = zlib.decompress(m.group(1))
        except Exception: continue
        out += re.findall(rb"\[([\d. ]+)\]\s*[\d.]+\s*d", s)
    return sorted(set(out))[:3]
def run(tag, **kw):
    tmp = Path(tempfile.mkdtemp()); res = {}
    for kind in ("cw","vw","p2"):
        if kw.get("taper") and kind=="cw": continue
        dxf = tmp/f"{kind}.dxf"; build(kind, dxf, **kw)
        r = {}
        for ext in ("svg","png","pdf"):
            out = tmp/f"{kind}.{ext}"
            p = subprocess.run([BIN,"render",str(dxf),"-o",str(out),"--theme","light","--json"],capture_output=True,timeout=60,text=True)
            if p.returncode: r[ext]="ERR "+p.stderr[-200:]; continue
            j = json.loads(p.stdout) if p.stdout.strip().startswith("{") else {}
            deg = j.get("degraded_reasons") or j.get("degradation",{})
            if ext=="svg":
                t=out.read_text(); m=re.findall(r'stroke-dasharray="([^"]+)"',t); r[ext]=(m[:1], t.count("<path"), deg)
            elif ext=="png": r[ext]=(png_runs(out), deg)
            else: r[ext]=(pdf_dash(out), deg)
        res[kind]=r
        print(tag, kind, r, flush=True)
if __name__=="__main__":
  args = json.loads(sys.argv[1]) if len(sys.argv)>1 else {}
  run(sys.argv[2] if len(sys.argv)>2 else "case", **args)
