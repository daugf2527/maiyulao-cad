"""`export_svg` must not replace the drawing it reads."""
import pytest

ezdxf = pytest.importorskip("ezdxf")
cadpeek = pytest.importorskip("cadpeek")


def test_export_svg_refuses_the_source_drawing(tmp_path):
    drawing = tmp_path / "plan.dxf"
    doc = ezdxf.new("R2010", units=4)
    doc.modelspace().add_line((0, 0), (100, 50))
    doc.saveas(drawing)
    before = drawing.read_bytes()

    with pytest.raises(Exception, match="refusing to overwrite source drawing"):
        cadpeek.export_svg(drawing, drawing)
    assert drawing.read_bytes() == before

    out = tmp_path / "plan.svg"
    assert cadpeek.export_svg(drawing, out)["ok"]
    assert out.is_file()
