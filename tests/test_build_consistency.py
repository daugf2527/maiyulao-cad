"""Build consistency gate (v5 §9).

Verifies that the standalone CLI binary, the imported PyO3 `_rust_core` extension,
and the current Rust source tree share the exact same deterministic `build_id`
and `src_hash` — preventing stale `.so` / editable-install testing drift.
"""
from __future__ import annotations

import hashlib
import json
import os
import subprocess
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
CRATE_ROOT = REPO_ROOT / "rust" / "cadpeek_rs"


def _compute_source_hash(crate_root: Path) -> str:
    files: list[tuple[str, Path]] = []
    for top in ("Cargo.toml", "Cargo.lock", "build.rs"):
        p = crate_root / top
        if p.is_file():
            files.append((top, p))
    for root, src_dir in (
        (crate_root, crate_root / "src"),
        (crate_root.parent, crate_root.parent / "plugins"),
    ):
        for p in src_dir.rglob("*"):
            if not p.is_file():
                continue
            if any(
                part.startswith(".") or part == "target" or part.endswith("~") or part.endswith(".swp")
                for part in p.relative_to(root).parts
            ):
                continue
            rel = p.relative_to(root).as_posix()
            files.append((rel, p))

    crates_root = crate_root.parent / "crates"
    if crates_root.is_dir():
        for member_dir in sorted(crates_root.iterdir(), key=lambda p: p.name):
            if not member_dir.is_dir() or not (member_dir / "Cargo.toml").is_file():
                continue
            member = member_dir.name
            for top in ("Cargo.toml", "build.rs"):
                top_path = member_dir / top
                if top_path.is_file():
                    files.append((f"crates/{member}/{top}", top_path))
            member_src = member_dir / "src"
            if member_src.is_dir():
                for p in member_src.rglob("*"):
                    if not p.is_file():
                        continue
                    rel_parts = p.relative_to(member_dir).parts
                    if any(
                        part.startswith(".")
                        or part == "target"
                        or part.endswith("~")
                        or part.endswith(".swp")
                        for part in rel_parts
                    ):
                        continue
                    rel = p.relative_to(member_dir).as_posix()
                    files.append((f"crates/{member}/{rel}", p))

    files.sort(key=lambda item: item[0])

    h = hashlib.sha256()
    for rel, path in files:
        h.update(rel.encode("utf-8"))
        h.update(b"\x00")
        h.update(path.read_bytes())
        h.update(b"\x00")
    return h.hexdigest()


def _read_git_head(crate_root: Path) -> str:
    try:
        out = subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=str(crate_root),
            capture_output=True,
            text=True,
            check=False,
            timeout=10,
        )
        if out.returncode == 0 and out.stdout.strip():
            return out.stdout.strip()
    except OSError:
        pass
    return "nogit"


def _find_cli_binary() -> Path:
    for var in ("CADPEEK_CLI_BIN", "MAIYULAO_CAD_BIN", "CAD_BIN"):
        env_bin = os.environ.get(var)
        if env_bin:
            return Path(env_bin)
    return CRATE_ROOT / "target" / "release" / "maiyulao-cad"


def test_plugin_only_change_updates_build_fingerprint(tmp_path: Path):
    crate = tmp_path / "rust" / "cadpeek_rs"
    crate.mkdir(parents=True)
    plugin = crate.parent / "plugins" / "domains" / "example.rs"
    plugin.parent.mkdir(parents=True)
    original = _compute_source_hash(crate)
    plugin.write_text("fn area() {}", encoding="utf-8")
    first = _compute_source_hash(crate)
    assert first != original
    plugin.write_text("fn area() -> usize { 1 }", encoding="utf-8")
    assert _compute_source_hash(crate) != first
    plugin.rename(plugin.with_suffix(".rs.swp"))
    assert _compute_source_hash(crate) == original


def test_cli_pyo3_and_source_tree_build_id_match():
    from cadpeek import _rust_core

    expected_src_hash = _compute_source_hash(CRATE_ROOT)
    expected_git_head = _read_git_head(CRATE_ROOT)
    expected_build_id = f"{expected_git_head[:12]}-{expected_src_hash[:16]}"

    pyo3_build_id = _rust_core.build_id()
    pyo3_src_hash = _rust_core.build_src_hash()
    assert pyo3_src_hash == expected_src_hash, (
        f"PyO3 _rust_core is stale! imported={pyo3_build_id} ({pyo3_src_hash[:16]}) "
        f"vs current source={expected_build_id} ({expected_src_hash[:16]}). "
        "Rebuild with `maturin develop --release`."
    )
    assert pyo3_build_id == expected_build_id, (
        f"PyO3 build_id mismatch: {pyo3_build_id} != {expected_build_id}"
    )

    cli_bin = _find_cli_binary()
    assert cli_bin.is_file(), f"CLI binary missing: {cli_bin}"
    proc = subprocess.run(
        [str(cli_bin), "--version", "--json"],
        capture_output=True,
        text=True,
        check=True,
        timeout=15,
    )
    cli_info = json.loads(proc.stdout)
    assert cli_info["ok"] is True
    assert cli_info["src_hash"] == expected_src_hash, (
        f"CLI binary is stale! cli={cli_info['build_id']} vs current source={expected_build_id}. "
        "Rebuild with `cargo build --release --no-default-features --features cli --bin maiyulao-cad`."
    )
    assert cli_info["build_id"] == pyo3_build_id == expected_build_id, (
        f"CLI ({cli_info['build_id']}) != PyO3 ({pyo3_build_id}) != source ({expected_build_id})"
    )
