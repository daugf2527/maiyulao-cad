#!/usr/bin/env python3
"""Verify zero project-folder & content-hash leakage across evaluation splits.

Usage:
  python scripts/eval/verify_split_disjoint.py --splits dev.txt holdout.txt [--hash]
"""
from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path


def file_sha256(p: Path) -> str:
    h = hashlib.sha256()
    with p.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def load_list(path: Path) -> list[Path]:
    items: list[Path] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        items.append(Path(line))
    return items


def check_disjoint(split_paths: list[Path], check_hash: bool = False) -> dict:
    parents_by_split: dict[str, set[str]] = {}
    hashes_by_split: dict[str, set[str]] = {}
    counts: dict[str, int] = {}

    for sp in split_paths:
        name = sp.stem
        files = load_list(sp)
        counts[name] = len(files)
        parents_by_split[name] = {str(p.parent) for p in files}
        if check_hash:
            hs: set[str] = set()
            for p in files:
                if p.is_file():
                    hs.add(file_sha256(p))
            hashes_by_split[name] = hs

    parent_overlaps = []
    hash_overlaps = []
    names = list(parents_by_split.keys())
    for i in range(len(names)):
        for j in range(i + 1, len(names)):
            a, b = names[i], names[j]
            po = sorted(parents_by_split[a] & parents_by_split[b])
            if po:
                parent_overlaps.append({"pair": [a, b], "overlap_count": len(po)})
            if check_hash:
                ho = sorted(hashes_by_split[a] & hashes_by_split[b])
                if ho:
                    hash_overlaps.append({"pair": [a, b], "overlap_count": len(ho)})

    return {
        "ok": not parent_overlaps and not hash_overlaps,
        "counts": counts,
        "parent_dir_overlaps": parent_overlaps,
        "content_hash_overlaps": hash_overlaps,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--splits", nargs="+", required=True, help="Split list files (.txt)")
    ap.add_argument("--hash", action="store_true", help="Also verify disjoint SHA-256 file hashes")
    args = ap.parse_args()
    res = check_disjoint([Path(p) for p in args.splits], check_hash=args.hash)
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0 if res["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
