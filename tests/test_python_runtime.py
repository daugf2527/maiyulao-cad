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
expected = cadpeek.query_entities(path, limit=2)["entities"]
assert expected

def job(i):
    if i % 4 == 0:
        cadpeek.clear_doc_cache()
    return cadpeek.query_entities(path, limit=2)["entities"]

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
        [sys.executable, "-c", "import cadpeek; cadpeek.probe_drawing('dummy.dxf')"],
        env={**os.environ, "CADPEEK_PYTHON_THREADS": "0"},
        capture_output=True, text=True, timeout=10,
    )
    assert result.returncode != 0
    assert "Invalid CADPEEK_PYTHON_THREADS" in result.stderr


@pytest.mark.skipif(not hasattr(os, "fork"), reason="requires POSIX fork")
def test_forked_process_does_not_wait_for_parent_threads():
    code = r"""
import cadpeek, os
try:
    cadpeek.probe_drawing("missing.dxf")
except FileNotFoundError:
    pass
pid = os.fork()
if pid == 0:
    try:
        cadpeek.clear_doc_cache()
    except RuntimeError as exc:
        os._exit(0 if "spawn" in str(exc) else 1)
    os._exit(1)
assert os.waitpid(pid, 0)[1] == 0
"""
    subprocess.run([sys.executable, "-c", code], timeout=10, check=True)
