import sys, math, ezdxf
from ezdxf.math import Matrix44
n=int(sys.argv[1]); a=float(sys.argv[2]); out=sys.argv[3]
CPS=[(i, 8.0 if i % 2 else -8.0) for i in range(n)] + [(n-1.0, -20.0), (0.0, -20.0)]
N=len(CPS); D=3
K=[0.0]*(D+1)+[i/(N-D) for i in range(1,N-D)]+[1.0]*(D+1)
doc=ezdxf.new("R2010"); m=doc.modelspace()
sp=m.add_spline(dxfattribs={"layer":"S"}); sp.dxf.degree=D; sp.control_points=CPS; sp.knots=K
m.add_line(CPS[-1],CPS[0],dxfattribs={"layer":"S"})
for e in m: e.transform(Matrix44.z_rotate(a))
doc.saveas(out)
