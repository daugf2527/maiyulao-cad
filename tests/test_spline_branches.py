"""Independent integrals for returning and self-intersecting polynomial branches."""
import pytest
from test_spline_conservation import cli

ezdxf = pytest.importorskip("ezdxf")


def branches(space, kind, gap, reverse):
    # Bernstein coefficients of u, u^2 and u^3, u=2t-1.
    u = [-1, -1/3, 1/3, 1]
    sq = [1, -1/3, -1/3, 1]
    cube = [-1, 1, -1, 1]
    curves = []
    if kind == "self":
        # (u^2, u^3 - gap*u) has a loop from -sqrt(gap) to +sqrt(gap).
        curves.append((sq, [z-gap*x for x, z in zip(u, cube)]))
        area = 8/15 * max(gap, 0)**2.5
    elif kind == "same":
        # Both curves bend upwards. Only their difference, u^2-gap, matters.
        curves.append((u, [y+.1*z for y, z in zip(sq, cube)]))
        curves.append((u, [2*y+.1*z-gap for y, z in zip(sq, cube)]))
        area = 4/3 * max(gap, 0)**1.5
    elif kind in ("three", "mixed"):
        # The odd gap u^3-gap*u changes sign at the center of two lobes.
        curves.append((u, sq) if kind == "three" else ([-1, 0, 1], [1, -1, 1]))
        curves.append((u, [y+z-gap*x for x, y, z in zip(u, sq, cube)]))
        area = max(gap, 0)**2/2
    else:
        # y=x^3 and (v^2, k*v+c). Choose both roots of v^6=k*v+c.
        a, b = -gap, .75
        k = (b**6-a**6)/(b-a)
        c = a**6-k*a
        curves.append((u, cube))
        curves.append(([1, -1, 1], [k*x+c for x in (-1, 0, 1)]))
        area = abs((b**8-a**8)/4 - 2*k*(b**3-a**3)/3 - c*(b*b-a*a))
    if reverse:
        curves.reverse()
    for i, (xs, ys) in enumerate(curves):
        points = [(10*x, 10*y) for x, y in zip(xs, ys)]
        if reverse and i == 0:
            points.reverse()
        n = len(points)
        space.add_open_spline(points, degree=n-1, knots=[2]*n + [7]*n)
    return 100*area


@pytest.mark.parametrize("placed", [False, True])
@pytest.mark.parametrize("kind", ["same", "three", "mixed", "self", "fold"])
@pytest.mark.parametrize("gap", [.25, .01, .0001, 0., -.01])
def test_branch_integrals(tmp_path, placed, kind, gap):
    doc = ezdxf.new("R2013", units=4)
    space = doc.blocks.new("BRANCH") if placed else doc.modelspace()
    expected = branches(space, kind, gap, placed)
    if placed:
        doc.modelspace().add_blockref("BRANCH", (112, -70), dxfattribs={
            "rotation": 37, "xscale": -2, "yscale": .75,
        })
        expected *= 1.5
    path = tmp_path / "branch.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    count = (2 if kind in ("three", "mixed") else 1) if expected else 0
    assert result["total"] == count
    assert result["total_net_area"] == pytest.approx(expected, rel=2e-6, abs=0.)
    for row in result["loops"]:
        assert row["area"] == pytest.approx(expected/count, rel=2e-6, abs=0.)
        assert row["measurement"]["area_method"] == "integrated_edges"
        assert result["area_certainty"] == "approximate"
