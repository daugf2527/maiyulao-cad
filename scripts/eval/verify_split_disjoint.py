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


def make_disjoint_splits(
    split_paths: list[Path],
    out_dir: Path,
    holdout_ratio: float = 0.30,
    seed: int = 42,
) -> dict:
    """Group all existing unique files by connected components of (parent_dir, sha256) and
    deterministically partition disjoint clusters into `dev_disjoint.txt` & `holdout_disjoint.txt`.
    """
    import random

    seen_paths: dict[str, Path] = {}
    for sp in split_paths:
        for p in load_list(sp):
            if p.is_file():
                seen_paths[str(p.resolve())] = p.resolve()

    files = sorted(seen_paths.values(), key=lambda x: str(x))
    n = len(files)
    parent_idx = list(range(n))

    def find(x: int) -> int:
        while parent_idx[x] != x:
            parent_idx[x] = parent_idx[parent_idx[x]]
            x = parent_idx[x]
        return x

    def union(a: int, b: int) -> None:
        ra, rb = find(a), find(b)
        if ra != rb:
            parent_idx[rb] = ra

    by_dir: dict[str, int] = {}
    by_hash: dict[str, int] = {}
    for i, p in enumerate(files):
        d = str(p.parent)
        if d in by_dir:
            union(i, by_dir[d])
        else:
            by_dir[d] = i
        h = file_sha256(p)
        if h in by_hash:
            union(i, by_hash[h])
        else:
            by_hash[h] = i

    clusters: dict[int, list[Path]] = {}
    for i, p in enumerate(files):
        clusters.setdefault(find(i), []).append(p)

    # Deterministically shuffle clusters (not individual files) so parent folders & hashes never split
    cluster_list = sorted(clusters.values(), key=lambda grp: str(grp[0]))
    rng = random.Random(seed)
    rng.shuffle(cluster_list)

    target_holdout = max(1, int(round(n * holdout_ratio))) if n >= 2 else 0
    dev_files: list[Path] = []
    holdout_files: list[Path] = []
    for grp in cluster_list:
        if len(holdout_files) < target_holdout and len(dev_files) + len(grp) < n:
            holdout_files.extend(grp)
        else:
            dev_files.extend(grp)

    out_dir.mkdir(parents=True, exist_ok=True)
    dev_out = out_dir / "dev_disjoint.txt"
    holdout_out = out_dir / "holdout_disjoint.txt"
    dev_out.write_text("\n".join(str(p) for p in sorted(dev_files)) + ("\n" if dev_files else ""), encoding="utf-8")
    holdout_out.write_text(
        "\n".join(str(p) for p in sorted(holdout_files)) + ("\n" if holdout_files else ""),
        encoding="utf-8",
    )
    verdict = check_disjoint([dev_out, holdout_out], check_hash=True)
    verdict["generated"] = {
        "dev_disjoint": str(dev_out),
        "holdout_disjoint": str(holdout_out),
        "clusters": len(cluster_list),
    }
    return verdict


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--splits", nargs="+", required=True, help="Split list files (.txt)")
    ap.add_argument("--hash", action="store_true", help="Also verify disjoint SHA-256 file hashes")
    ap.add_argument(
        "--make-disjoint",
        metavar="OUT_DIR",
        default=None,
        help="Re-partition all input splits into zero-leakage dev_disjoint.txt & holdout_disjoint.txt in OUT_DIR",
    )
    ap.add_argument("--holdout-ratio", type=float, default=0.30, help="Target holdout ratio for --make-disjoint")
    ap.add_argument("--seed", type=int, default=42, help="Deterministic seed for --make-disjoint")
    args = ap.parse_args()
    split_paths = [Path(p) for p in args.splits]
    if args.make_disjoint:
        res = make_disjoint_splits(
            split_paths,
            Path(args.make_disjoint),
            holdout_ratio=args.holdout_ratio,
            seed=args.seed,
        )
    else:
        res = check_disjoint(split_paths, check_hash=args.hash)
    print(json.dumps(res, ensure_ascii=False, indent=2))
    return 0 if res["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
