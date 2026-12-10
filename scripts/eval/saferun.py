"""Safe subprocess runner for eval harnesses.

- own process group (start_new_session) -> timeout kills the whole tree (no orphans)
- RLIMIT_AS memory cap -> a decompression bomb dies with ENOMEM instead of eating swap
- peak RSS via os.wait4 rusage (no /usr/bin/time wrapper)
"""
import os
import resource
import signal
import subprocess
import time

DEFAULT_MEM_MB = int(os.environ.get("EVAL_MEM_MB", "4096"))


def _limits(mem_mb):
    def fn():
        b = mem_mb * 1024 * 1024
        resource.setrlimit(resource.RLIMIT_AS, (b, b))
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    return fn


def safe_run(argv, timeout=60, mem_mb=DEFAULT_MEM_MB, env=None, input_text=None):
    """Returns dict(rc, sec, rss_mb, out, err, killed)."""
    t0 = time.time()
    p = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         stdin=subprocess.PIPE if input_text is not None else subprocess.DEVNULL,
                         text=True, start_new_session=True, preexec_fn=_limits(mem_mb), env=env)
    killed = None
    peak = [0]
    import threading

    def sample():
        while p.poll() is None:
            try:
                with open(f"/proc/{p.pid}/status") as fh:
                    for line in fh:
                        if line.startswith("VmHWM:"):
                            peak[0] = max(peak[0], int(line.split()[1]) // 1024)
            except OSError:
                break
            time.sleep(0.1)
    th = threading.Thread(target=sample, daemon=True)
    th.start()
    try:
        out, err = p.communicate(input=input_text, timeout=timeout)
    except subprocess.TimeoutExpired:
        killed = "TIMEOUT"
        try:
            os.killpg(p.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        out, err = p.communicate()
    # p.returncode is set; rusage of reaped children is cumulative, so take ru_maxrss of
    # RUSAGE_CHILDREN as an upper bound only when running serially.
    rc = "TIMEOUT" if killed else p.returncode
    if rc == -signal.SIGKILL and not killed:
        rc = "SIGKILL"
    elif isinstance(rc, int) and rc < 0:
        rc = f"SIG{-rc}"
    return {"rc": rc, "sec": round(time.time() - t0, 2), "out": out or "", "err": (err or "")[-400:],
            "rss_mb": peak[0] or None}
