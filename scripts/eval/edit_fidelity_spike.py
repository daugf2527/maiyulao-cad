#!/usr/bin/env python3
"""Edit fidelity spike on a DWG corpus (eval-only, standard library plus common.py).

Three probes per drawing, each written to a scratch file under --out and deleted afterwards:
  whole_doc_writeback  add one POINT at (0, 0); measures whether the whole document survives a
                       native write and readback at all
  set_attribute        first attributed top-level INSERT (static blocks first), `set` its first
                       tag, then query the written file and compare the attribute value
  set_text_value       first top-level TEXT, `set` its value, then query the written file

Refusals are grouped by classify_refusal(); summarize() reports ok/total for the whole-document
probe and ok/candidates for the two rewrite probes (drawings without a candidate are excluded).
Output: <out>/spike.json with _meta, rows and summary; the summary is also printed to stdout.
Output JSON never contains absolute paths (files are relative to --corpus).

Usage:
  .venv/bin/python scripts/eval/edit_fidelity_spike.py --cli rust/cadpeek_rs/target/debug/maiyulao-cad
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

from common import OUT, PUBLIC_DIR, REPO, cad_bin, sha16

PROBES = ("whole_doc_writeback", "set_attribute", "set_text_value")
ATTR_VALUE = "SPIKE-ÄΩ-测试-01"
TEXT_VALUE = "SPIKE-ÄΩ-测试-02"
# Liveness bound in seconds for one CLI process, not a performance assertion; the whole public
# corpus (15 drawings, all three probes) takes about 13 s on a debug build.
CHILD_TIMEOUT_S = 300
DETAIL_LIMIT = 240
PAGE = 2000

# Ordered: the first matching rule wins.
REFUSAL_RULES = (
    (("external references are unsupported",), "xref_unsupported"),
    (("LOSSY_WRITE_REFUSED", "entity_attributes"), "legacy_multiline_attrib"),
    (("protected extension dictionary",), "protected_xdict"),
    (("expected a static XY INSERT",), "dynamic_or_anonymous_block"),
    (("LOSSY_WRITE_REFUSED",), "lossy_other"),
)


class SpikeError(RuntimeError):
    """Execution failure (exit code 2)."""


def classify_refusal(stderr: str) -> str:
    for needles, label in REFUSAL_RULES:
        if all(n in stderr for n in needles):
            return label
    return "other"


def summarize(rows: list[dict]) -> dict:
    def tally(probe):
        statuses = [r[probe]["status"] for r in rows]
        return statuses.count("OK"), sum(s != "NO_CANDIDATE" for s in statuses)

    refusals = {
        probe: dict(Counter(classify_refusal(r[probe]["detail"])
                            for r in rows if r[probe]["status"] == "REFUSED"))
        for probe in PROBES
    }
    whole_ok, _ = tally("whole_doc_writeback")
    attr_ok, attr_n = tally("set_attribute")
    text_ok, text_n = tally("set_text_value")
    return {
        "whole_doc_writeback": {"ok": whole_ok, "total": len(rows)},
        "set_attribute": {"ok": attr_ok, "candidates": attr_n},
        "set_text_value": {"ok": text_ok, "candidates": text_n},
        "refusal_classes": refusals,
    }


def _probe(status: str, detail: str = "") -> dict:
    return {"status": status, "detail": detail[:DETAIL_LIMIT]}


class Cli:
    def __init__(self, binary: str):
        self.binary = binary
        # Hermetic environment: drop inherited CADPEEK_* / MAIYULAO_* settings.
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("CADPEEK_", "MAIYULAO_"))}

    def run(self, args: list[str], stdin: str | None = None):
        """(parsed stdout JSON or None, stderr text)."""
        try:
            p = subprocess.run([self.binary, *args], input=stdin, capture_output=True, text=True,
                               encoding="utf-8", env=self.env, timeout=CHILD_TIMEOUT_S)
        except subprocess.TimeoutExpired as exc:
            raise SpikeError(f"{args[0]} timed out after {CHILD_TIMEOUT_S} s") from exc
        try:
            return json.loads(p.stdout), p.stderr.strip()
        except json.JSONDecodeError:
            return None, (p.stderr.strip() or p.stdout.strip())

    def query(self, path: Path, typ: str, *extra: str):
        """All Model-space rows of one type, paged: (rows, snapshot_version, error)."""
        rows, offset = [], 0
        while True:
            d, err = self.run(["query", str(path), "--type", typ, "--layout", "Model",
                               "--no-rotate", "--limit", str(PAGE), "--offset", str(offset),
                               *extra, "--json"])
            if d is None:
                return None, None, err or "query produced no JSON"
            rows += d.get("instances") or d.get("entities") or []
            if not d.get("truncated") or d.get("next_offset") is None:
                return rows, d.get("snapshot_version"), None
            offset = d["next_offset"]

    def edit(self, path: Path, snapshot, op: dict, out: Path, handle: str | None = None):
        """(True, None) when the edit was written, else (False, refusal text)."""
        spec = {"snapshot_version": snapshot, "operations": [op]}
        if handle is not None:
            spec["assertions"] = [{"type": "changed_handles", "handles": [handle]}]
        d, err = self.run(["annotate", str(path), "--edit", "-", "-o", str(out), "--json"],
                          json.dumps(spec, ensure_ascii=False))
        if d is None or not d.get("ok"):
            return False, err or json.dumps(d, ensure_ascii=False)
        return True, None


def attribute_candidates(inserts: list[dict]) -> list[dict]:
    """Attributed top-level INSERTs, static blocks first, then lowest MINSERT cell."""
    cands = [i for i in inserts
             if i.get("attribs") and len(i.get("insert_handle_path", [])) == 1]
    return sorted(cands, key=lambda i: (i.get("is_dynamic_block", False),
                                        i.get("minsert_row", 0) + i.get("minsert_col", 0)))


def probe_whole_doc(cli: Cli, path: Path, snapshot, scratch: Path) -> dict:
    ok, err = cli.edit(path, snapshot, {"op": "add", "type": "point", "at": [0, 0]},
                       scratch / "whole_doc.dwg")
    return _probe("OK") if ok else _probe("REFUSED", err)


def probe_attribute(cli: Cli, path: Path, inserts, snapshot, error, scratch: Path) -> dict:
    if inserts is None:
        return _probe("QUERY_FAIL", error)
    cands = attribute_candidates(inserts)
    if not cands:
        return {**_probe("NO_CANDIDATE", f"{len(inserts)} INSERT, none with ATTRIB"),
                "candidates": 0}
    target, out = cands[0], scratch / "set_attribute.dwg"
    tag = sorted(target["attribs"])[0]
    op = {"op": "set", "handle_hex": target["handle_hex"], "attributes": {tag: ATTR_VALUE}}
    ok, err = cli.edit(path, snapshot, op, out, target["handle_hex"])
    if not ok:
        result = _probe("REFUSED", err)
    else:
        back, _, berr = cli.query(out, "INSERT")
        got = [i for i in back or [] if i["handle_hex"] == target["handle_hex"]]
        value = got[0]["attribs"].get(tag) if got else None
        result = _probe("OK" if value == ATTR_VALUE else "READBACK_MISMATCH",
                        f"tag={tag} readback={value!r}" + (f" error={berr}" if berr else ""))
    return {**result, "candidates": len(cands)}


def probe_text(cli: Cli, path: Path, scratch: Path) -> dict:
    texts, snapshot, error = cli.query(path, "TEXT")
    if texts is None:
        return _probe("QUERY_FAIL", error)
    tops = [t for t in texts if not t.get("block_path")]
    if not tops:
        return _probe("NO_CANDIDATE", f"{len(texts)} TEXT, none top-level")
    target, out = tops[0], scratch / "set_text_value.dwg"
    op = {"op": "set", "handle_hex": target["handle_hex"], "value": TEXT_VALUE}
    ok, err = cli.edit(path, snapshot, op, out, target["handle_hex"])
    if not ok:
        return _probe("REFUSED", err)
    back, _, berr = cli.query(out, "TEXT", "--text", "SPIKE")
    hit = [t for t in back or [] if t["handle_hex"] == target["handle_hex"]]
    value = hit[0]["text"] if hit else None
    return _probe("OK" if value == TEXT_VALUE else "READBACK_MISMATCH",
                  f"readback={value!r}" + (f" error={berr}" if berr else ""))


def run_file(cli: Cli, path: Path, corpus: Path, out: Path) -> dict:
    row = {"file": path.relative_to(corpus).as_posix()}
    with tempfile.TemporaryDirectory(dir=out) as tmp:
        scratch = Path(tmp)
        # Rule packs are discovered by walking up from a drawing until a .git directory; the
        # boundary keeps context files above --out from changing readback queries.
        (scratch / ".git").mkdir()
        inserts, snapshot, error = cli.query(path, "INSERT")
        row["whole_doc_writeback"] = (_probe("QUERY_FAIL", error) if inserts is None
                                      else probe_whole_doc(cli, path, snapshot, scratch))
        row["set_attribute"] = probe_attribute(cli, path, inserts, snapshot, error, scratch)
        row["set_text_value"] = probe_text(cli, path, scratch)
    return row


def _display(path: Path) -> str:
    """Repo-relative path when inside the repository, else the bare name (no absolute paths)."""
    try:
        return path.relative_to(REPO).as_posix()
    except ValueError:
        return path.name


def check_out_dir(out: Path) -> None:
    """Refuse output directories inside the repository that git does not ignore."""
    try:
        rel = out.relative_to(REPO)
    except ValueError:
        return
    probe = subprocess.run(["git", "-C", str(REPO), "check-ignore", "-q",
                            str(rel / "spike.json")], capture_output=True, timeout=60)
    if probe.returncode != 0:
        raise SpikeError(f"--out {rel.as_posix()} is inside the repository but not ignored by git")


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--cli", help="maiyulao-cad binary (default: common.cad_bin())")
    parser.add_argument("--corpus", default=str(PUBLIC_DIR), help="directory scanned for *.dwg")
    parser.add_argument("--out", default=str(OUT / "edit_fidelity_spike"),
                        help="output directory for spike.json (default: .oracle_eval/edit_fidelity_spike)")
    return parser


def main(argv=None) -> int:
    args = build_parser().parse_args(argv)
    try:
        binary = Path(args.cli or cad_bin()).expanduser().resolve()
        if not binary.is_file():
            raise SpikeError(f"binary not found: {binary.name}")
        corpus = Path(args.corpus).expanduser().resolve()
        files = sorted(corpus.rglob("*.dwg"))
        if not files:
            raise SpikeError(f"no *.dwg under {_display(corpus)}")
        out = Path(args.out).expanduser().resolve()
        check_out_dir(out)
        out.mkdir(parents=True, exist_ok=True)
        cli = Cli(str(binary))
        rows = []
        for path in files:
            rows.append(run_file(cli, path, corpus, out))
            print(json.dumps(rows[-1], ensure_ascii=False), file=sys.stderr, flush=True)
    except SpikeError as exc:
        print(f"edit_fidelity_spike: {exc}", file=sys.stderr)
        return 2
    summary = summarize(rows)
    result = {"_meta": {"binary_sha16": sha16(binary), "corpus": _display(corpus),
                        "files": len(rows)},
              "rows": rows, "summary": summary}
    (out / "spike.json").write_text(json.dumps(result, ensure_ascii=False, indent=1) + "\n",
                                    encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False, indent=1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
