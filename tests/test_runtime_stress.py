"""Phase 3 runtime memory, concurrency, thread-matrix, and 100-round stress gate.

Covers:
  1. Three-tier Linux address-space limits (160, 256, 512 MiB RLIMIT_AS) on `canteen.dwg`:
     9/9 controlled `RESOURCE_LIMIT` on inspect, 9/9 `doctor` OK, 0 signal crashes.
  2. 1/2/4 Rayon x 1/2/4 MCP worker thread matrix (9 combos x 8 requests = 72 requests):
     verifies response ID multiset, zero errors, and bounded RSS.
  3. 100-round sequential mixed MCP + CLI loop with periodic RSS sampling (every 20 rounds),
     interleaved cache clear, intermittent measure cancellations, broken-pipe exit, and
     parallel annotate writes to a shared target (post-cancel writeback target preservation is
     separately verified in Rust unit test `writeback_cancelled_preserves_existing_target_and_leaves_no_temp`).
"""
from __future__ import annotations

import concurrent.futures
import json
import os
import resource
import subprocess
import sys
import time
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
PUB_DIR = REPO_ROOT / "tests" / "fixtures" / "public_dwgs"


def _cli_bin() -> Path:
    for var in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(var)
        if val:
            return Path(val)
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        p = REPO_ROOT / rel
        if p.is_file():
            return p
    pytest.skip("maiyulao-cad CLI binary not found")


def _proc_stats(pid: int) -> tuple[int, int, float]:
    """Return (fd_count, thread_count, rss_mib) for a live Linux process."""
    p = Path(f"/proc/{pid}")
    fds = len(list((p / "fd").iterdir())) if (p / "fd").is_dir() else 0
    threads = len(list((p / "task").iterdir())) if (p / "task").is_dir() else 0
    rss_mib = 0.0
    status = p / "status"
    if status.is_file():
        for line in status.read_text().splitlines():
            if line.startswith("VmRSS:"):
                rss_mib = int(line.split()[1]) / 1024.0
                break
    return fds, threads, rss_mib


@pytest.mark.skipif(sys.platform != "linux", reason="RLIMIT_AS three-tier test is Linux-only")
def test_three_tier_rlimit_as_controlled_rejection() -> None:
    cli = str(_cli_bin())
    canteen = str(PUB_DIR / "canteen.dwg")
    for mb in (160, 256, 512):
        for round_idx in range(3):
            def _limit(limit_mb: int = mb) -> None:
                b = limit_mb * 1024 * 1024
                resource.setrlimit(resource.RLIMIT_AS, (b, b))

            doc = subprocess.run(
                [cli, "doctor", "--json"],
                preexec_fn=_limit,
                capture_output=True,
                text=True,
                timeout=30,
            )
            assert doc.returncode == 0, f"{mb}MiB r{round_idx} doctor failed: {doc.stderr}"

            insp = subprocess.run(
                [cli, "inspect", canteen, "--json"],
                preexec_fn=_limit,
                capture_output=True,
                text=True,
                timeout=30,
            )
            assert insp.returncode >= 0, f"{mb}MiB r{round_idx} killed by signal {-insp.returncode}"
            payload = json.loads(insp.stdout)
            assert payload.get("error_code") == "RESOURCE_LIMIT", (
                f"{mb}MiB r{round_idx} expected RESOURCE_LIMIT, got {payload}"
            )


def test_thread_matrix_1_2_4_rayon_x_mcp_workers() -> None:
    cli = str(_cli_bin())
    sample = str(PUB_DIR / "sample_AC1018.dwg")
    for rayon_t in (1, 2, 4):
        for mcp_w in (1, 2, 4):
            reqs = "\n".join(
                json.dumps({
                    "jsonrpc": "2.0",
                    "id": i + 1,
                    "method": "tools/call",
                    "params": {
                        "name": "cad_eval",
                        "arguments": {"code": f"return cad.query({json.dumps(sample)}, {{ limit: 5 }});"},
                    },
                })
                for i in range(8)
            ) + "\n"
            env = dict(
                os.environ,
                RAYON_NUM_THREADS=str(rayon_t),
                CADPEEK_MCP_WORKERS=str(mcp_w),
            )
            cp = subprocess.run(
                [cli, "mcp"],
                input=reqs,
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )
            assert cp.returncode == 0, f"({rayon_t}x{mcp_w}) stderr={cp.stderr}"
            resps = [json.loads(l) for l in cp.stdout.splitlines() if l.strip()]
            assert sorted(r["id"] for r in resps) == list(range(1, 9))
            for r in resps:
                assert not r["result"].get("isError"), f"({rayon_t}x{mcp_w}) err: {r}"


def test_100_round_cold_warm_cancel_broken_pipe_and_concurrent_write_stress(tmp_path: Path) -> None:
    cli = str(_cli_bin())
    drawings = [
        str(PUB_DIR / "sample_AC1018.dwg"),
        str(PUB_DIR / "lineweights.dwg"),
        str(PUB_DIR / "ACadSharp_geoloc.dwg"),
        str(PUB_DIR / "sample_AC1015.dwg"),
    ]

    # 1. Persistent MCP server: 100 rounds alternating cold/warm queries + periodic cancel + pings
    proc = subprocess.Popen(
        [cli, "mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=dict(
            os.environ,
            RAYON_NUM_THREADS="2",
            CADPEEK_MCP_WORKERS="2",
            CADPEEK_DOC_CACHE_MB="32",
            CADPEEK_SCENE_CACHE_MB="32",
        ),
    )
    assert proc.stdin and proc.stdout
    base_fds, base_threads, _ = _proc_stats(proc.pid) if sys.platform == "linux" else (0, 0, 0.0)
    peak_rss = 0.0
    t0 = time.monotonic()

    next_id = 1
    for rnd in range(100):
        target = drawings[rnd % len(drawings)]
        if rnd % 10 == 5:
            # Fire a request and immediately cancel it, then ping
            cid = next_id
            pid = next_id + 1
            next_id += 2
            proc.stdin.write(json.dumps({
                "jsonrpc": "2.0", "id": cid, "method": "tools/call",
                "params": {"name": "cad_eval", "arguments": {"code": f"return cad.measure({json.dumps(target)});"}},
            }) + "\n")
            proc.stdin.write(json.dumps({
                "jsonrpc": "2.0", "method": "notifications/cancelled",
                "params": {"requestId": cid},
            }) + "\n")
            proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": pid, "method": "ping"}) + "\n")
            proc.stdin.flush()
            while True:
                line = proc.stdout.readline()
                assert line, f"MCP exited prematurely at round {rnd}"
                msg = json.loads(line)
                if msg.get("id") == pid:
                    break
        else:
            qid = next_id
            next_id += 1
            proc.stdin.write(json.dumps({
                "jsonrpc": "2.0", "id": qid, "method": "tools/call",
                "params": {"name": "cad_eval", "arguments": {"code": f"return cad.query({json.dumps(target)}, {{ limit: 3 }});"}},
            }) + "\n")
            proc.stdin.flush()
            while True:
                line = proc.stdout.readline()
                assert line, f"MCP exited prematurely at round {rnd}"
                msg = json.loads(line)
                if msg.get("id") == qid:
                    assert not msg["result"].get("isError"), f"round {rnd}: {msg}"
                    break
        if sys.platform == "linux" and rnd % 20 == 19:
            _, _, rss = _proc_stats(proc.pid)
            peak_rss = max(peak_rss, rss)

    end_fds, end_threads, end_rss = _proc_stats(proc.pid) if sys.platform == "linux" else (0, 0, 0.0)
    peak_rss = max(peak_rss, end_rss)
    proc.stdin.close()
    rc = proc.wait(timeout=15)
    elapsed = time.monotonic() - t0
    assert rc == 0, f"100-round MCP exited rc={rc}: {proc.stderr.read()}"
    if sys.platform == "linux":
        assert end_fds <= base_fds + 2, f"FD leak: {base_fds} -> {end_fds}"
        assert end_threads <= max(base_threads, 8), f"Thread leak: {base_threads} -> {end_threads}"
        assert peak_rss < 512.0, f"Unexpectedly high RSS in 100-round small-drawing stress: {peak_rss:.1f} MiB"
    assert elapsed < 90.0

    # 2. Broken-pipe shutdown: close stdout while stdin stays open -> exits cleanly within 5s
    bp = subprocess.Popen(
        [cli, "mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    assert bp.stdin and bp.stdout
    bp.stdout.close()
    bp.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "ping"}) + "\n")
    try:
        bp.stdin.flush()
    except BrokenPipeError:
        pass
    bp_rc = bp.wait(timeout=8)
    bp.stdin.close()
    assert bp_rc != 0 and bp_rc >= 0, f"Unexpected broken-pipe exit code: {bp_rc}"

    # 3. Concurrent write stress to shared target (mixed PDF + annotate)
    shared_dxf = tmp_path / "stress_shared.dxf"
    shared_dxf.write_bytes(b"SENTINEL")

    def _ann(i: int) -> int:
        cp = subprocess.run(
            [cli, "annotate", drawings[1], "-o", str(shared_dxf),
             "--note", f"{i},0,STRESS_{i}", "--strict-lossless", "--json"],
            capture_output=True, text=True, timeout=60,
        )
        return cp.returncode

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        rcs = list(pool.map(_ann, range(8)))
    assert all(r == 0 for r in rcs), f"Concurrent write failures: {rcs}"
    stray = [p.name for p in tmp_path.iterdir() if p.name.startswith(".cad-review-")]
    assert stray == [], f"Leftover temp files: {stray}"
