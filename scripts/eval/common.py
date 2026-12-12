"""Shared paths and dataset resolution for the eval harness (eval-only, never shipped).

Environment:
  CAD_BIN            candidate binary (default: <repo>/rust/cadpeek_rs/target/release/maiyulao-cad)
  CADPEEK_EVAL_OUT   output root (default: <repo>/.oracle_eval, gitignored)
  CADPEEK_EVAL_DATA  directory holding private dataset lists <name>.txt (default: ~/.config/cadpeek-eval)
                     Private corpora and their paths must never be committed to this public repo.
"""
from __future__ import annotations

import hashlib
import os
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
OUT = Path(os.environ.get("CADPEEK_EVAL_OUT", REPO / ".oracle_eval"))
DXF_CACHE = OUT / "dxf"
PROBES = OUT / "probes"
DATA = Path(os.environ.get("CADPEEK_EVAL_DATA", Path.home() / ".config" / "cadpeek-eval"))
PUBLIC_DIR = REPO / "tests" / "fixtures" / "public_dwgs"


def cad_bin() -> str:
    return os.environ.get("CAD_BIN") or str(REPO / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")


def sha16(p) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()[:16]


def dataset(name: str) -> list[str]:
    """'public' -> license-clean fixtures in the repo; anything else -> DATA/<name>.txt (one path per line)."""
    if name == "public":
        return sorted(str(p) for p in PUBLIC_DIR.rglob("*.dwg"))
    lst = DATA / f"{name}.txt"
    if not lst.is_file():
        raise SystemExit(f"dataset list not found: {lst} (create it locally; never commit private paths)")
    paths = [line.strip() for line in lst.read_text(encoding="utf-8").splitlines() if line.strip()]
    missing = sum(not Path(path).is_file() for path in paths)
    if missing or not paths:
        raise SystemExit(f"dataset {name}: {missing} missing of {len(paths)} listed files")
    return paths


def dxf_for(dwg: str) -> Path:
    return DXF_CACHE / f"{sha16(dwg)}.dxf"


PROBES.mkdir(parents=True, exist_ok=True)
