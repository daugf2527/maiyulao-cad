#!/usr/bin/env python3
"""Document identity spike harness (eval-only, standard library only, Windows and Linux).

Subcommands:
  generate        write a synthetic R12 XREF closure: host.dxf plus child{i}.dxf padded with
                  999 comment lines to a target size, child_alt.dxf and manifest.json
  run             time cold CLI requests (one process per request) or hot MCP requests (one
                  server) and aggregate the `identity.summary` trace when the binary emits it
  relocate-check  copy a closure to two directories, compare identities, then edit and restore
                  one XREF child in the first copy

The trace contract is parsed by name: CADPEEK_TRACE_JSONL records whose node is TRACE_NODE carry
the SUMMARY_FIELDS. Without the trace only wall-clock time is reported. Output JSON never
contains absolute paths; the binary is reported by file name only. Each CLI process and each MCP
reply wait is bounded by CHILD_TIMEOUT_S; failures quote the tail of the child's stderr.

Usage:
  python scripts/eval/identity_spike.py generate --out closure --total-mib 64
  python scripts/eval/identity_spike.py run --bin rust/cadpeek_rs/target/debug/maiyulao-cad \
      --closure closure --mode mcp --verb query --runs 30 --warmup 3 --out summary.json
  python scripts/eval/identity_spike.py relocate-check --bin <bin> \
      --source tests/fixtures/public_dwgs/xref_office
"""
from __future__ import annotations

import argparse
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

TRACE_NODE = "identity.summary"
SUMMARY_FIELDS = (
    "verb",
    "transport",
    "identity_computes",
    "identity_cold_paths",
    "host_hashes",
    "child_hashes",
    "hashed_bytes",
    "stats",
    "xref_replays",
    "child_parses",
    "identity_us",
    "total_us",
)
COUNT_FIELDS = SUMMARY_FIELDS[2:]
MCP_PROTOCOL_VERSION = "2024-11-05"
VERBS = ("query", "inspect", "measure", "audit")
XREF_OFFICE = ("new-office-layout-with-xref.dwg", "Landscaping_REV1.dwg", "title-block.dwg")
PAD_TEXT = ("identity spike padding " * 9)[:200]
PAD_ENTRY = len(PAD_TEXT) + 5  # "999\n" + text + "\n"
# Liveness bound in seconds for one CLI process and for one MCP reply; not a performance assertion.
CHILD_TIMEOUT_S = 600
STDERR_TAIL = 400


class SpikeError(RuntimeError):
    """Execution failure (exit code 2)."""


def _dxf(*items: object) -> str:
    """One group code or value per line."""
    return "".join(f"{item}\n" for item in items)


R12_HEADER = _dxf(
    "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70", "4",
    "0", "ENDSEC",
)


def write_r12_host(path: Path, child_names: list[str]) -> None:
    """R12 host: one XREF block (70=4, group 1 = file name) and one INSERT per child, plus a LINE."""
    blocks = "".join(
        _dxf("0", "BLOCK", "8", "0", "2", f"CHILD{i}", "70", "4", "10", "0.0", "20", "0.0",
             "30", "0.0", "3", f"CHILD{i}", "1", name, "0", "ENDBLK", "8", "0")
        for i, name in enumerate(child_names)
    )
    inserts = "".join(
        _dxf("0", "INSERT", "8", "0", "2", f"CHILD{i}", "10", f"{i * 100}.0", "20", "0.0",
             "30", "0.0")
        for i in range(len(child_names))
    )
    text = (
        R12_HEADER
        + _dxf("0", "SECTION", "2", "BLOCKS") + blocks + _dxf("0", "ENDSEC")
        + _dxf("0", "SECTION", "2", "ENTITIES") + inserts
        + _dxf("0", "LINE", "8", "0", "10", "0.0", "20", "0.0", "30", "0.0", "11", "10.0",
               "21", "10.0", "31", "0.0")
        + _dxf("0", "ENDSEC", "0", "EOF")
    )
    Path(path).write_bytes(text.encode("ascii"))


def write_r12_child(path: Path, target_bytes: int, variant: int = 0) -> int:
    """R12 child with three LINEs (offset by `variant`), padded at the start with 999 comment
    lines of 200 ASCII characters to `target_bytes` (within 5 bytes; exact for most targets).
    Returns the written size; targets smaller than the drawing itself get no padding."""
    body = R12_HEADER + _dxf("0", "SECTION", "2", "ENTITIES")
    for k in range(3):
        y = f"{variant * 1000 + k * 10}.0"
        body += _dxf("0", "LINE", "8", "0", "10", "0.0", "20", y, "30", "0.0", "11", "100.0",
                     "21", y, "31", "0.0")
    body += _dxf("0", "ENDSEC", "0", "EOF")
    pad = max(0, target_bytes - len(body))
    full, rest = divmod(pad, PAD_ENTRY)
    entry = f"999\n{PAD_TEXT}\n".encode("ascii")
    with open(path, "wb") as f:
        chunk = 4096
        for start in range(0, full, chunk):
            f.write(entry * min(chunk, full - start))
        if rest > 5:
            f.write(f"999\n{PAD_TEXT[:rest - 5]}\n".encode("ascii"))
        f.write(body.encode("ascii"))
    return Path(path).stat().st_size


def percentile(values, q: float) -> float:
    """Linear-interpolation percentile with q in [0, 100]."""
    data = sorted(values)
    if not data:
        raise ValueError("percentile of an empty sequence")
    if not 0 <= q <= 100:
        raise ValueError(f"q must be within [0, 100], got {q}")
    pos = (len(data) - 1) * q / 100
    lo = int(pos)
    hi = min(lo + 1, len(data) - 1)
    return data[lo] + (data[hi] - data[lo]) * (pos - lo)


def _summary_records(text: str) -> list[dict]:
    """Complete trace records whose node is TRACE_NODE and whose data has every contract field."""
    records = []
    for line in text.splitlines():
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(record, dict) or record.get("node") != TRACE_NODE:
            continue
        data = record.get("data")
        if isinstance(data, dict) and all(field in data for field in SUMMARY_FIELDS):
            records.append(record)
    return records


def parse_identity_summaries(text: str) -> list[dict]:
    """`identity.summary` data (contract fields in contract order) from JSONL text; blank or
    malformed lines, other nodes and incomplete records are skipped."""
    return [{field: r["data"][field] for field in SUMMARY_FIELDS} for r in _summary_records(text)]


def _number(value: float):
    return int(value) if float(value).is_integer() else round(value, 3)


def _p50_p90(values) -> dict:
    return {"p50": _number(percentile(values, 50)), "p90": _number(percentile(values, 90))}


def identity_p50_ratio(identity_us, total_us):
    """R2 statistic: the ratio of the two p50s (identity_us p50 / total_us p50), not the p50
    of per-request ratios. None when either list is empty or the total_us p50 is 0."""
    if not identity_us or not total_us:
        return None
    total_p50 = percentile(total_us, 50)
    if total_p50 == 0:
        return None
    return round(percentile(identity_us, 50) / total_p50, 4)


def _child_env(trace: Path | None, verify_content: bool) -> dict:
    """Hermetic environment: drop inherited CADPEEK_* / MAIYULAO_* settings."""
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}
    if trace is not None:
        env["CADPEEK_TRACE_JSONL"] = str(trace)
    if verify_content:
        env["CADPEEK_VERIFY_CONTENT"] = "1"
    return env


def _tail(data: bytes | None) -> str:
    """The last STDERR_TAIL characters of captured stderr (empty when nothing was captured)."""
    return (data or b"").decode("utf-8", "replace")[-STDERR_TAIL:]


def _run_child(cmd: list, env: dict, what: str) -> subprocess.CompletedProcess:
    """Run one child process with captured output, bounded by CHILD_TIMEOUT_S; a timeout is a
    SpikeError that quotes the stderr written so far."""
    try:
        return subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              timeout=CHILD_TIMEOUT_S)
    except subprocess.TimeoutExpired as exc:
        raise SpikeError(f"{what} timed out after {CHILD_TIMEOUT_S} s: {_tail(exc.stderr)}") from exc


def _resolve_bin(raw: str) -> str:
    path = Path(raw).expanduser().resolve()
    if not path.is_file():
        raise SpikeError(f"binary not found: {Path(raw).name}")
    return str(path)


def generate(out: Path, total_mib: float, children: int = 1) -> dict:
    if total_mib <= 0 or children < 1:
        raise SpikeError("--total-mib must be > 0 and --children >= 1")
    out.mkdir(parents=True, exist_ok=True)
    names = [f"child{i}.dxf" for i in range(children)]
    write_r12_host(out / "host.dxf", names)
    target = int(total_mib * 2**20 / children)
    for name in names:
        write_r12_child(out / name, target)
    write_r12_child(out / "child_alt.dxf", 0, variant=1)
    files = ["host.dxf", *names, "child_alt.dxf"]
    manifest = {
        "host": "host.dxf",
        "children": names,
        "replacement": "child_alt.dxf",
        "total_mib": total_mib,
        "child_target_bytes": target,
        "bytes": {name: (out / name).stat().st_size for name in files},
    }
    (out / "manifest.json").write_bytes((json.dumps(manifest, indent=2) + "\n").encode("ascii"))
    return manifest


def _closure_bytes(closure: Path) -> int:
    manifest = closure / "manifest.json"
    if manifest.is_file():
        data = json.loads(manifest.read_text(encoding="utf-8"))
        return sum(data["bytes"][name] for name in [data["host"], *data["children"]])
    return sum(p.stat().st_size for p in closure.iterdir()
               if p.is_file() and p.name not in ("manifest.json", "child_alt.dxf"))


def _run_cli(binary, host, verb, total, verify_content, workdir):
    walls, traces = [], []
    for i in range(total):
        trace = workdir / f"trace-{i}.jsonl"
        cmd = [binary, verb, str(host), *(["--limit", "1"] if verb == "query" else []), "--json"]
        start = time.perf_counter()
        proc = _run_child(cmd, _child_env(trace, verify_content), verb)
        walls.append((time.perf_counter() - start) * 1000.0)
        if proc.returncode != 0:
            raise SpikeError(f"{verb} exited with {proc.returncode}: {_tail(proc.stderr)}")
        text = trace.read_text(encoding="utf-8") if trace.is_file() else ""
        records = _summary_records(text)
        traces.append(records[-1] if len(records) == 1 else None)
    return walls, traces


class McpClient:
    """Minimal newline-delimited JSON-RPC client for `<bin> mcp`. A reader thread queues the
    server's stdout lines so that every reply wait is bounded by CHILD_TIMEOUT_S; the server's
    stderr goes to stderr_path and error() quotes its tail."""

    def __init__(self, binary: str, env: dict, stderr_path: Path, workspace: Path):
        self.stderr_path = stderr_path
        self.stderr = open(stderr_path, "wb")
        self.proc = subprocess.Popen([binary, "mcp", "--workspace", str(workspace)],
                                     env=env, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=self.stderr)
        self.lines = queue.Queue()
        self.reader = threading.Thread(target=self._pump, daemon=True)
        self.reader.start()
        self.next_id = 0

    def _pump(self) -> None:
        for line in self.proc.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def error(self, message: str) -> SpikeError:
        """A SpikeError that quotes the tail of the server's stderr."""
        return SpikeError(f"{message}; server stderr: {_tail(self.stderr_path.read_bytes())}")

    def send(self, message: dict) -> None:
        try:
            self.proc.stdin.write(json.dumps(message).encode("utf-8") + b"\n")
            self.proc.stdin.flush()
        except OSError as exc:
            raise self.error(f"writing to the MCP server failed: {exc}") from exc

    def request(self, method: str, params: dict) -> dict:
        """Send one request and return the response with the same id (other lines are skipped);
        the wait for it is bounded by CHILD_TIMEOUT_S."""
        self.next_id += 1
        request_id = self.next_id
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        deadline = time.monotonic() + CHILD_TIMEOUT_S
        while True:
            try:
                line = self.lines.get(timeout=max(0.0, deadline - time.monotonic()))
            except queue.Empty:
                raise self.error(
                    f"MCP server sent no reply to {method} within {CHILD_TIMEOUT_S} s") from None
            if line is None:
                raise self.error(f"MCP server closed stdout before answering {method}")
            try:
                message = json.loads(line)
            except json.JSONDecodeError as exc:
                raise self.error(f"MCP stdout line is not JSON: {exc}") from exc
            if isinstance(message, dict) and message.get("id") == request_id:
                return message

    def close(self) -> None:
        if self.proc.stdin and not self.proc.stdin.closed:
            self.proc.stdin.close()
        try:
            self.proc.wait(timeout=60)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        # The server has exited, so its stdout reaches EOF and the reader thread ends.
        self.reader.join(timeout=CHILD_TIMEOUT_S)
        if self.proc.stdout:
            self.proc.stdout.close()
        self.stderr.close()


def _run_mcp(binary, host, verb, total, verify_content, workdir):
    trace = workdir / "trace-mcp.jsonl"
    client = McpClient(binary, _child_env(trace, verify_content), workdir / "mcp-stderr.log", host.parent)
    walls = []
    try:
        init = client.request("initialize", {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "identity_spike", "version": "0"},
        })
        if "result" not in init:
            raise client.error(f"initialize failed: {init.get('error')}")
        client.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        opts = {"limit": 1} if verb == "query" else {}
        code = f"return cad.{verb}({json.dumps(host.name)}, {json.dumps(opts)});"
        for _ in range(total):
            start = time.perf_counter()
            response = client.request("tools/call", {"name": "cad_eval", "arguments": {"code": code}})
            walls.append((time.perf_counter() - start) * 1000.0)
            result = response.get("result")
            if not isinstance(result, dict) or result.get("isError") is not False:
                raise client.error(f"cad_eval({verb}) failed: {response.get('error') or result}")
    finally:
        client.close()
    records = _summary_records(trace.read_text(encoding="utf-8")) if trace.is_file() else []
    traces = records if len(records) == total else [None] * total
    return walls, traces


def run(args) -> dict:
    binary = _resolve_bin(args.bin)
    closure = Path(args.closure)
    host = (closure / "host.dxf").resolve()
    if not host.is_file():
        raise SpikeError("closure has no host.dxf (run `generate` first)")
    if args.runs < 1 or args.warmup < 0:
        raise SpikeError("--runs must be >= 1 and --warmup >= 0")
    total = args.warmup + args.runs
    with tempfile.TemporaryDirectory(prefix="identity-spike-") as tmp:
        runner = _run_cli if args.mode == "cli" else _run_mcp
        walls, traces = runner(binary, host, args.verb, total, args.verify_content, Path(tmp))
    measured = traces[args.warmup:]
    present = all(record is not None for record in measured)
    data = [record["data"] for record in measured] if present else []
    summary = {
        "bin": Path(binary).name,
        "mode": args.mode,
        "verb": args.verb,
        "runs": args.runs,
        "warmup": args.warmup,
        "verify_content": bool(args.verify_content),
        "closure_bytes": _closure_bytes(closure),
        "wall_ms": _p50_p90(walls[args.warmup:]),
        "identity_us": _p50_p90([d["identity_us"] for d in data]) if present else None,
        "total_us": _p50_p90([d["total_us"] for d in data]) if present else None,
        "identity_p50_ratio": identity_p50_ratio([d["identity_us"] for d in data],
                                                 [d["total_us"] for d in data]),
        "counts": ({f: _number(percentile([d[f] for d in data], 50)) for f in COUNT_FIELDS}
                   if present else None),
        "trace_present": present,
        "platform": sys.platform,
    }
    if args.out:
        out = Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_bytes((json.dumps(summary, indent=2) + "\n").encode("ascii"))
        lines = "".join(json.dumps(record) + "\n" for record in traces if record is not None)
        out.with_suffix(".trace.jsonl").write_bytes(lines.encode("utf-8"))
    return summary


def _identity(binary: str, host: Path, field: str | None) -> tuple[str, str]:
    proc = _run_child([binary, "query", str(host), "--limit", "1", "--json"],
                      _child_env(None, False), "query")
    if proc.returncode != 0:
        raise SpikeError(f"query exited with {proc.returncode}: {_tail(proc.stderr)}")
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise SpikeError(f"query output is not JSON: {exc}") from exc
    candidates = [field] if field else ["doc_id", "snapshot_version"]
    for name in candidates:
        value = payload.get(name) if isinstance(payload, dict) else None
        if isinstance(value, str) and value:
            return name, value
    raise SpikeError(f"query output has no identity field among {candidates}")


def relocate_check(args) -> dict:
    binary = _resolve_bin(args.bin)
    source = Path(args.source)
    manifest = source / "manifest.json"
    defaults = XREF_OFFICE
    if manifest.is_file():
        data = json.loads(manifest.read_text(encoding="utf-8"))
        defaults = (data["host"], data["children"][0], data["replacement"])
    host_name = args.host or defaults[0]
    child_name = args.child or defaults[1]
    replacement_name = args.replacement or defaults[2]
    for name in (host_name, child_name, replacement_name):
        if not (source / name).is_file():
            raise SpikeError(f"source has no {name}")
    replacement = (source / replacement_name).read_bytes()
    with tempfile.TemporaryDirectory(prefix="identity-relocate-") as tmp:
        root = Path(tmp)
        # Stop upward context discovery at the temporary root.
        (root / ".git").mkdir()
        dest_a = Path(args.dest_a) if args.dest_a else root / "a"
        dest_b = Path(args.dest_b) if args.dest_b else root / "b" / "deeper" / "nested"
        for dest, custom in ((dest_a, args.dest_a), (dest_b, args.dest_b)):
            if custom:
                # A custom destination lies outside the temporary root: stop upward context
                # discovery at the destination itself.
                dest.mkdir(parents=True, exist_ok=True)
                (dest / ".git").mkdir(exist_ok=True)
            shutil.copytree(source, dest, dirs_exist_ok=True)
        field, a = _identity(binary, dest_a / host_name, None)
        _, b = _identity(binary, dest_b / host_name, field)
        child = dest_a / child_name
        original = child.read_bytes()
        child.write_bytes(replacement)
        try:
            _, edited = _identity(binary, dest_a / host_name, field)
        finally:
            child.write_bytes(original)
        _, restored = _identity(binary, dest_a / host_name, field)
    return {
        "field": field,
        "relocated_equal": a == b,
        "child_edit_changed": edited != a,
        "revert_restored": restored == a,
        "values": {"a": a, "b": b, "edited": edited, "restored": restored},
    }


def _emit(result: dict, out: str | None) -> None:
    text = json.dumps(result, indent=2) + "\n"
    if out:
        Path(out).parent.mkdir(parents=True, exist_ok=True)
        Path(out).write_bytes(text.encode("ascii"))
    sys.stdout.write(text)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Document identity spike harness.")
    sub = parser.add_subparsers(dest="command", required=True)

    gen = sub.add_parser("generate", help="write a synthetic R12 XREF closure")
    gen.add_argument("--out", required=True, help="output directory")
    gen.add_argument("--total-mib", type=float, required=True, help="total child size in MiB")
    gen.add_argument("--children", type=int, default=1, help="number of XREF children (default 1)")

    timing = sub.add_parser("run", help="time cold CLI or hot MCP requests on a closure")
    timing.add_argument("--bin", required=True, help="maiyulao-cad binary")
    timing.add_argument("--closure", required=True, help="directory written by `generate`")
    timing.add_argument("--mode", choices=("cli", "mcp"), required=True)
    timing.add_argument("--verb", choices=VERBS, default="query")
    timing.add_argument("--runs", type=int, default=30, help="measured requests (default 30)")
    timing.add_argument("--warmup", type=int, default=3, help="discarded requests (default 3)")
    timing.add_argument("--verify-content", action="store_true",
                        help="set CADPEEK_VERIFY_CONTENT=1 (full re-hash on every read)")
    timing.add_argument("--out", help="summary JSON path; traces go to <out>.trace.jsonl")

    reloc = sub.add_parser("relocate-check",
                           help="identity across two copies, after a child edit, after revert")
    reloc.add_argument("--bin", required=True, help="maiyulao-cad binary")
    reloc.add_argument("--source", required=True, help="closure directory to copy")
    reloc.add_argument("--host", help="host file name (default: manifest or xref_office host)")
    reloc.add_argument("--child", help="child to edit (default: manifest or xref_office child)")
    reloc.add_argument("--replacement", help="file whose bytes replace the child")
    reloc.add_argument("--dest-a", help="first copy directory (default: temporary)")
    reloc.add_argument("--dest-b", help="second copy directory (default: temporary, nested)")
    reloc.add_argument("--out", help="result JSON path")
    return parser


def main(argv=None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.command == "generate":
            _emit(generate(Path(args.out), args.total_mib, args.children), None)
        elif args.command == "run":
            _emit(run(args), None)
        else:
            _emit(relocate_check(args), args.out)
    except SpikeError as exc:
        print(f"identity_spike: {exc}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
