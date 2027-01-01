"""Python cad_eval must scope its XREF override to one call (#1439)."""
from concurrent.futures import ThreadPoolExecutor

import pytest

ezdxf = pytest.importorskip("ezdxf")


def test_eval_external_xrefs_are_request_local(tmp_path, monkeypatch):
    import cadpeek

    # Keep both generated drawings in the test directory. With resolution
    # disabled, only the explicitly opted-in call may include the second line.
    monkeypatch.delenv("CADPEEK_XREF_ROOT", raising=False)
    monkeypatch.delenv("MAIYULAO_XREF_ROOT", raising=False)
    monkeypatch.setenv("MAIYULAO_XREF_SANDBOX", "disabled")
    cadpeek.create({"units": "mm", "entities": [
        {"type": "line", "from": [0, 0], "to": [3, 2]},
    ]}, tmp_path / "part.dxf")
    host = ezdxf.new("R2010", units=4)
    host.add_xref_def(filename="part.dxf", name="PART")
    host.modelspace().add_blockref("PART", (10, 10))
    host.modelspace().add_line((0, 0), (2, 0))
    path = tmp_path / "host.dxf"
    host.saveas(path)

    def count(allow):
        result = cadpeek.cad_eval(
            'return cad.query("host.dxf", {types: ["LINE"]}).total;',
            workspace=tmp_path, allow_external_xrefs=allow,
        )
        return result["result"]

    def default_count():
        return cadpeek.query(path, types=["LINE"])["total"]

    assert default_count() == 1
    assert count(True) == 2
    assert default_count() == count(False) == 1
    failed = cadpeek.cad_eval("return (", workspace=tmp_path, allow_external_xrefs=True)
    assert not failed["ok"]
    assert default_count() == 1

    flags = [True, False] * 4
    with ThreadPoolExecutor(max_workers=2) as pool:
        assert list(pool.map(count, flags)) == [2, 1] * 4
    assert default_count() == 1
