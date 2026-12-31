"""Python cad_eval must scope its XREF override to one call (#1439)."""
import os
import subprocess
import sys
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


FORK_WORKLOAD = r"""
import os, sys, threading, time
import cadpeek

# Initialize the extension in this (parent) process first.
assert cadpeek.cad_eval("return 1;")["result"] == 1
stop = threading.Event()

def churn(allow):
    # Keep other threads installing and restoring the per-call XREF policy while we fork.
    while not stop.is_set():
        assert cadpeek.cad_eval("return 2;", allow_external_xrefs=allow)["result"] == 2

workers = [threading.Thread(target=churn, args=(flag,)) for flag in (True, False, True)]
for worker in workers:
    worker.start()

failures = []
for allow in [True, False] * 10:
    pid = os.fork()
    if pid == 0:
        try:
            cadpeek.cad_eval("return 3;", allow_external_xrefs=allow)
        except RuntimeError as exc:
            os._exit(0 if "spawn" in str(exc) else 2)
        os._exit(3)
    deadline = time.monotonic() + 5
    while True:
        done, status = os.waitpid(pid, os.WNOHANG)
        if done:
            break
        if time.monotonic() > deadline:
            os.kill(pid, 9)
            os.waitpid(pid, 0)
            status = "hung"
            break
        time.sleep(0.01)
    if status != 0:
        failures.append((allow, status))

stop.set()
for worker in workers:
    worker.join(timeout=10)
assert failures == [], failures
# The parent keeps evaluating normally after its children were refused.
assert cadpeek.cad_eval("return 4;")["result"] == 4
print("ok", flush=True)
"""


@pytest.mark.skipif(not hasattr(os, "fork"), reason="requires POSIX fork")
def test_forked_child_refuses_cad_eval_before_touching_xref_policy():
    """A forked child must hit check_process() before any ScopedThreadSlot lock (#1440 review)."""
    result = subprocess.run(
        [sys.executable, "-W", "ignore::DeprecationWarning", "-c", FORK_WORKLOAD],
        capture_output=True, text=True, timeout=60,
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == "ok"
