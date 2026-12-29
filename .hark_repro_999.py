import json, math, os, subprocess, sys, tempfile
import ezdxf
from ezdxf.math import Matrix44
BIN = os.environ.get("MAIYULAO_CAD_BIN", "./rust/cadpeek_rs/target/ci/maiyulao-cad")
def cps_of(n):
    return [(i, 8.0 if i % 2 else -8.0) for i in range(n)] + [(n-1.0, -20.0), (0.0, -20.0)]
DEG = 3
def loop_of(angle, tmp, n=5, dump=False):
    CPS=cps_of(n); N=len(CPS)
    KNOTS = [0.0] * (DEG + 1) + [i / (N - DEG) for i in range(1, N - DEG)] + [1.0] * (DEG + 1)
    doc = ezdxf.new("R2010"); msp = doc.modelspace()
    sp = msp.add_spline(dxfattribs={"layer": "S"}); sp.dxf.degree = DEG
    sp.control_points = CPS; sp.knots = KNOTS
    msp.add_line(CPS[-1], CPS[0], dxfattribs={"layer": "S"})
    for e in msp: e.transform(Matrix44.z_rotate(angle))
    path = os.path.join(tmp, f"s{n}_{angle}.dxf"); doc.saveas(path)
    r = subprocess.run([BIN, "measure", path, "--loops", "--json"], capture_output=True, text=True, timeout=25)
    assert r.returncode == 0, r.stderr
    loops = json.loads(r.stdout)["loops"]
    if dump: print(json.dumps(loops[0],indent=1)[:3000])
    return loops[0]["area"], loops[0]["perimeter"], loops[0]["measurement"]["area_method"]
with tempfile.TemporaryDirectory() as tmp:
    for n in (5,20):
        for a in [0.0,0.05,0.3,0.4,0.7,1.0,1.15,1.35,1.5,math.pi/2]:
            v=loop_of(a,tmp,n); print(n,f"{a:.4f}",v)
