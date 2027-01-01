"""Exercise the extension in a separate process with a bounded deadline."""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest


WORKLOAD = r"""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import cadpeek
import os
import sys

path = Path(sys.argv[1])
expected = cadpeek.query(path, limit=2)["entities"]
assert expected

def job(i):
    if i % 4 == 0:
        cadpeek.clear_doc_cache()
    return cadpeek.query(path, limit=2)["entities"]

with ThreadPoolExecutor(max_workers=6) as executor:
    for entities in executor.map(job, range(24)):
        assert entities == expected
print(cadpeek.build_id(), flush=True)
"""


@pytest.mark.parametrize("threads", [1, 2, 4])
def test_private_python_pool_and_cache_clear(tmp_path, threads):
    trace = tmp_path / "runtime.jsonl"
    sample = Path(__file__).resolve().parent / "fixtures/public_dwgs/sample_AC1018.dwg"
    result = subprocess.run(
        [sys.executable, "-c", WORKLOAD, sample],
        env={**os.environ, "RAYON_NUM_THREADS": "8",
             "CADPEEK_PYTHON_THREADS": str(threads), "CADPEEK_TRACE_JSONL": str(trace)},
        check=True, capture_output=True, text=True, timeout=40,
    )
    print("pool", threads, result.stdout.strip())
    records = [json.loads(line) for line in trace.read_text().splitlines()]
    assert [r["data"]["threads"] for r in records if r["node"] == "runtime.python_pool"] == [threads]


def test_invalid_python_thread_count_refused():
    result = subprocess.run(
        [sys.executable, "-c", "import cadpeek; cadpeek.probe('dummy.dxf')"],
        env={**os.environ, "CADPEEK_PYTHON_THREADS": "0"},
        capture_output=True, text=True, timeout=10,
    )
    assert result.returncode != 0
    assert "Invalid CADPEEK_PYTHON_THREADS" in result.stderr


@pytest.mark.parametrize("invalid, workers", [("0", 1), ("bad", 6)])
def test_python_pool_retries_after_bad_configuration(tmp_path, invalid, workers):
    trace = tmp_path / "retry.jsonl"
    sample = Path(__file__).resolve().parent / "fixtures/public_dwgs/sample_AC1018.dwg"
    code = r"""
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
import cadpeek, os, sys

path, workers = sys.argv[1], int(sys.argv[2])
try:
    cadpeek.probe(path)
except RuntimeError as exc:
    assert "Invalid CADPEEK_PYTHON_THREADS" in str(exc)
else:
    raise AssertionError("invalid pool configuration was accepted")

os.environ["CADPEEK_PYTHON_THREADS"] = "2"
start = Barrier(workers, timeout=10)
def probe(_):
    start.wait()
    return cadpeek.probe(path)

with ThreadPoolExecutor(max_workers=workers) as executor:
    results = list(executor.map(probe, range(workers)))
assert all(results)
# Successful initialization stays cached, even if the environment later changes.
os.environ["CADPEEK_PYTHON_THREADS"] = "0"
assert cadpeek.probe(path)
"""
    subprocess.run(
        [sys.executable, "-c", code, sample, str(workers)],
        env={**os.environ, "CADPEEK_PYTHON_THREADS": invalid, "CADPEEK_TRACE_JSONL": str(trace)},
        check=True, timeout=40,
    )
    records = [json.loads(line) for line in trace.read_text().splitlines()]
    assert [r["data"]["threads"] for r in records if r["node"] == "runtime.python_pool"] == [2]


@pytest.mark.skipif(not hasattr(os, "fork"), reason="requires POSIX fork")
@pytest.mark.parametrize("entry", ["clear_cache", "eval"])
def test_forked_process_does_not_wait_for_parent_threads(entry):
    code = r"""
import cadpeek, os, signal, sys
try:
    cadpeek.probe("missing.dxf")
except FileNotFoundError:
    pass
pid = os.fork()
if pid == 0:
    signal.alarm(5)
    try:
        if sys.argv[1] == "eval":
            cadpeek.cad_eval("return 1;", allow_external_xrefs=True)
        else:
            cadpeek.clear_doc_cache()
    except RuntimeError as exc:
        os._exit(0 if "spawn" in str(exc) else 1)
    os._exit(1)
assert os.waitpid(pid, 0)[1] == 0
"""
    subprocess.run([sys.executable, "-c", code, entry], timeout=10, check=True)


@pytest.mark.parametrize("when", ["never", "before_import", "after_import"])
def test_extension_injects_domain_lexicon_ablation(when):
    """The kernel never reads the environment (#283); importing the extension must wire the switch up."""
    switch = "MAIYULAO_DISABLE_DOMAIN_LEXICONS"
    sample = Path(__file__).resolve().parent / "fixtures/public_dwgs/title_block-iso.dwg"
    code = f"""
import cadpeek, os, sys
if sys.argv[2] == "after_import":
    os.environ["{switch}"] = "1"
result = cadpeek.inspect(sys.argv[1])
assert result["bbox"]
print("title_block" if result.get("title_block") else "none")
"""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}
    if when == "before_import":
        env[switch] = "1"
    result = subprocess.run(
        [sys.executable, "-c", code, sample, when],
        env=env, check=True, capture_output=True, text=True, timeout=40,
    )
    assert result.stdout.strip() == ("title_block" if when == "never" else "none")
