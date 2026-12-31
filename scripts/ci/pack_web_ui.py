#!/usr/bin/env python3
"""Pack or verify `web/dist` into `rust/crates/cad-web/assets/web-ui.pack`.

The pack allows pure-Rust CI builds, `maturin sdist`, and downstream Source builds
without Node.js installed to embed the exact compressed Web UI assets.

Next to the pack, `web-ui.inputs.json` records the pack's SHA-256 and the
production dependency tree (`npm install --omit=dev --omit=optional` semantics)
of `web/package-lock.json` it was built from. `--check` compares both, so a
dependency bump that lands without a rebuilt pack (a dependabot PR) fails even
where no `web/dist` exists, while a self-consistent but stale pack would pass
the content checks alone.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import re
import struct
import sys
from pathlib import Path

PACK_MAGIC = b"CWPK\x01\x00\x00\x00"
REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DIST_DIR = REPO_ROOT / "web" / "dist"
DEFAULT_PACK_PATH = REPO_ROOT / "rust" / "crates" / "cad-web" / "assets" / "web-ui.pack"
DEFAULT_LOCK_PATH = REPO_ROOT / "web" / "package-lock.json"
INPUTS_NAME = "web-ui.inputs.json"

MIME_BY_EXT: dict[str, str] = {
    "html": "text/html; charset=utf-8",
    "htm": "text/html; charset=utf-8",
    "js": "application/javascript; charset=utf-8",
    "mjs": "application/javascript; charset=utf-8",
    "css": "text/css; charset=utf-8",
    "svg": "image/svg+xml",
    "json": "application/json; charset=utf-8",
    "txt": "text/plain; charset=utf-8",
    "woff2": "font/woff2",
    "woff": "font/woff",
    "png": "image/png",
    "jpg": "image/jpeg",
    "jpeg": "image/jpeg",
    "ico": "image/x-icon",
    "wasm": "application/wasm",
}

GZIP_EXTS = frozenset({"html", "htm", "js", "mjs", "css", "svg", "json", "txt"})

# Root-absolute asset references emitted by Vite: `src="/assets/.."` / `href="/assets/.."`
# in index.html and `url(/assets/..)` (fonts, images) in CSS.
_HTML_ASSET_REF_RE = re.compile(r"""(?:src|href)\s*=\s*["'](/assets/[^"'?#\s]+)""")
_CSS_ASSET_REF_RE = re.compile(r"""url\(\s*["']?(/assets/[^"')?#\s]+)""")


def _sha256_etag(raw: bytes) -> str:
    return f'"{hashlib.sha256(raw).hexdigest()}"'


def _mime_and_gzip(disk_path: Path) -> tuple[str, bool]:
    ext = disk_path.suffix.lstrip(".").lower()
    return MIME_BY_EXT.get(ext, "application/octet-stream"), ext in GZIP_EXTS


def _collect_dist_entries(dist_dir: Path) -> list[tuple[str, str, str, bool, bytes, bytes]]:
    if not (dist_dir / "index.html").is_file():
        raise FileNotFoundError(f"Missing {dist_dir / 'index.html'}; build web UI first")
    entries: list[tuple[str, str, str, bool, bytes, bytes]] = []
    for path in sorted(dist_dir.rglob("*")):
        if not path.is_file():
            continue
        if any(part.startswith(".") or part.endswith(("~", ".swp")) for part in path.parts):
            continue
        rel = path.relative_to(dist_dir).as_posix()
        url_path = f"/{rel}"
        raw = path.read_bytes()
        mime, is_gzip = _mime_and_gzip(path)
        etag = _sha256_etag(raw)
        payload = gzip.compress(raw, compresslevel=9, mtime=0) if is_gzip else raw
        entries.append((url_path, mime, etag, is_gzip, payload, raw))
    entries.sort(key=lambda item: item[0])
    return entries


def _encode_pack(entries: list[tuple[str, str, str, bool, bytes, bytes]]) -> bytes:
    buf = bytearray(PACK_MAGIC)
    buf.extend(struct.pack("<I", len(entries)))
    for url_path, mime, etag, is_gzip, payload, _raw in entries:
        for text in (url_path, mime, etag):
            encoded = text.encode("utf-8")
            buf.extend(struct.pack("<I", len(encoded)))
            buf.extend(encoded)
        buf.append(1 if is_gzip else 0)
        buf.extend(struct.pack("<I", len(payload)))
        buf.extend(payload)
    return bytes(buf)


def _decode_pack(blob: bytes) -> list[tuple[str, str, str, bool, bytes, bytes]]:
    if len(blob) < len(PACK_MAGIC) + 4 or blob[: len(PACK_MAGIC)] != PACK_MAGIC:
        raise ValueError("Invalid web-ui.pack magic/version header")
    pos = len(PACK_MAGIC)
    (count,) = struct.unpack_from("<I", blob, pos)
    pos += 4

    def _read_u32() -> int:
        nonlocal pos
        if pos + 4 > len(blob):
            raise ValueError("Truncated web-ui.pack length prefix")
        (val,) = struct.unpack_from("<I", blob, pos)
        pos += 4
        return val

    def _read_bytes(n: int) -> bytes:
        nonlocal pos
        if pos + n > len(blob):
            raise ValueError("Truncated web-ui.pack payload")
        chunk = blob[pos : pos + n]
        pos += n
        return chunk

    out: list[tuple[str, str, str, bool, bytes, bytes]] = []
    for _ in range(count):
        url_path = _read_bytes(_read_u32()).decode("utf-8")
        mime = _read_bytes(_read_u32()).decode("utf-8")
        etag = _read_bytes(_read_u32()).decode("utf-8")
        if pos >= len(blob):
            raise ValueError("Truncated web-ui.pack gzip flag")
        flag = blob[pos]
        pos += 1
        if flag not in (0, 1):
            raise ValueError(f"Invalid gzip flag {flag} for {url_path}")
        is_gzip = flag == 1
        payload = _read_bytes(_read_u32())
        raw = gzip.decompress(payload) if is_gzip else payload
        if _sha256_etag(raw) != etag:
            raise ValueError(f"ETag/content mismatch inside web-ui.pack for {url_path}")
        out.append((url_path, mime, etag, is_gzip, payload, raw))
    if pos != len(blob):
        raise ValueError(f"Trailing bytes in web-ui.pack: {len(blob) - pos}")
    return out


def _dangling_asset_refs(entries: list[tuple[str, str, str, bool, bytes, bytes]]) -> list[str]:
    """Return `referrer -> /assets/..` links whose target is not embedded in the pack.

    Catches half-updated packs (e.g. a font dependency bump that rewrote the CSS
    `@font-face` URLs but left the new `.woff2` files out) even when no `web/dist`
    is present to diff against (sdist / pure-Rust builds).
    """
    present = {item[0] for item in entries}
    dangling: list[str] = []
    for url_path, _mime, _etag, _gz, _payload, raw in entries:
        if url_path.endswith((".html", ".htm")):
            pattern = _HTML_ASSET_REF_RE
        elif url_path.endswith(".css"):
            pattern = _CSS_ASSET_REF_RE
        else:
            continue
        for ref in pattern.findall(raw.decode("utf-8", errors="replace")):
            if ref not in present:
                dangling.append(f"{url_path} -> {ref}")
    return sorted(set(dangling))


def _inputs_path(pack_path: Path) -> Path:
    return pack_path.with_name(INPUTS_NAME)


def _production_lock_tree(lock_path: Path) -> dict[str, str]:
    """`{lockfile key: version}` of what `npm ci --omit=dev --omit=optional` installs.

    Uses npm's own lockfile (v2/v3 `packages`) flags rather than guessing which
    packages reach the bundle: `dev`/`devOptional` are build-time only and
    `optional` entries are per-platform binaries whose version follows their parent.
    """
    data = json.loads(lock_path.read_text(encoding="utf-8"))
    packages = data.get("packages")
    if not isinstance(packages, dict):
        raise ValueError(f"{lock_path}: no `packages` map (lockfileVersion >= 2 required)")
    tree: dict[str, str] = {}
    for key, meta in packages.items():
        if not key or meta.get("dev") or meta.get("devOptional") or meta.get("optional"):
            continue
        if meta.get("link"):
            continue
        version = meta.get("version")
        if not isinstance(version, str) or not version:
            raise ValueError(f"{lock_path}: `{key}` has no resolved version")
        tree[key] = version
    return dict(sorted(tree.items()))


def _installed_mismatches(lock_path: Path, tree: dict[str, str]) -> list[str]:
    """Packages whose installed `node_modules` copy differs from the lockfile.

    A `web/dist` built before `npm ci` caught up with the lockfile would otherwise
    be stamped with dependency versions it was not built from.
    """
    mismatches: list[str] = []
    for key, locked in tree.items():
        manifest = lock_path.parent / key / "package.json"
        if not manifest.is_file():
            mismatches.append(f"{key}: not installed (lockfile {locked})")
            continue
        installed = json.loads(manifest.read_text(encoding="utf-8")).get("version")
        if installed != locked:
            mismatches.append(f"{key}: installed {installed}, lockfile {locked}")
    return mismatches


def _inputs_problems(pack_path: Path, lock_path: Path | None) -> list[str]:
    """Why the committed pack does not attest the current pack bytes / lockfile."""
    inputs_path = _inputs_path(pack_path)
    has_lock = lock_path is not None and lock_path.is_file()
    if not inputs_path.is_file():
        # sdist / downstream Source builds ship neither the lockfile nor a dist.
        return [f"missing {inputs_path.name} next to {pack_path.name}"] if has_lock else []
    recorded = json.loads(inputs_path.read_text(encoding="utf-8"))
    problems: list[str] = []
    actual_sha = hashlib.sha256(pack_path.read_bytes()).hexdigest()
    if recorded.get("pack_sha256") != actual_sha:
        problems.append(f"{inputs_path.name} pack_sha256 does not match {pack_path.name}")
    if has_lock:
        assert lock_path is not None
        locked = _production_lock_tree(lock_path)
        built = recorded.get("production_dependencies")
        if not isinstance(built, dict):
            built = {}
        for key in sorted(set(locked) | set(built)):
            if locked.get(key) != built.get(key):
                problems.append(
                    f"{key}: pack built from {built.get(key, 'absent')}, "
                    f"lockfile has {locked.get(key, 'absent')}"
                )
    return problems


def _write_pack(dist_dir: Path, pack_path: Path, lock_path: Path | None = None) -> int:
    tree: dict[str, str] | None = None
    if lock_path is not None and lock_path.is_file():
        tree = _production_lock_tree(lock_path)
        mismatches = _installed_mismatches(lock_path, tree)
        if mismatches:
            print(
                "ERROR: node_modules does not match the lockfile; run `npm ci && npm run build` first: "
                + ", ".join(mismatches),
                file=sys.stderr,
            )
            return 1
    entries = _collect_dist_entries(dist_dir)
    pack_bytes = _encode_pack(entries)
    pack_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = pack_path.with_suffix(".pack.tmp")
    tmp_path.write_bytes(pack_bytes)
    tmp_path.replace(pack_path)
    if tree is not None:
        record = {
            "pack_sha256": hashlib.sha256(pack_bytes).hexdigest(),
            "production_dependencies": tree,
        }
        _inputs_path(pack_path).write_text(
            json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
    print(f"Packed {len(entries)} files from {dist_dir} -> {pack_path} ({len(pack_bytes)} bytes)")
    return 0


def _check_pack(dist_dir: Path, pack_path: Path, lock_path: Path | None = None) -> int:
    if not pack_path.is_file():
        print(f"ERROR: Missing asset pack {pack_path}", file=sys.stderr)
        return 1
    packed = _decode_pack(pack_path.read_bytes())
    paths = [item[0] for item in packed]
    if "/index.html" not in paths:
        print("ERROR: web-ui.pack missing /index.html", file=sys.stderr)
        return 1
    dangling = _dangling_asset_refs(packed)
    if dangling:
        print(
            "ERROR: web-ui.pack references assets it does not embed: " + ", ".join(dangling),
            file=sys.stderr,
        )
        return 1
    stale_inputs = _inputs_problems(pack_path, lock_path)
    if stale_inputs:
        print(
            "ERROR: web-ui.pack is not built from the current web/package-lock.json "
            "(run `npm ci && npm run build && python3 ../scripts/ci/pack_web_ui.py --write` in web/): "
            + "; ".join(stale_inputs),
            file=sys.stderr,
        )
        return 1
    if (dist_dir / "index.html").is_file():
        expected = _collect_dist_entries(dist_dir)
        actual_cmp = [(p, m, e, gz, raw) for (p, m, e, gz, _pl, raw) in packed]
        expect_cmp = [(p, m, e, gz, raw) for (p, m, e, gz, _pl, raw) in expected]
        if actual_cmp != expect_cmp:
            print(
                f"ERROR: {pack_path} is out of date with {dist_dir}; run `python3 scripts/ci/pack_web_ui.py --write`",
                file=sys.stderr,
            )
            return 1
    print(f"OK: {pack_path} verified ({len(packed)} entries)")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true", help="Write web-ui.pack from web/dist")
    mode.add_argument("--check", action="store_true", help="Verify web-ui.pack integrity and parity")
    parser.add_argument("--dist", type=Path, default=DEFAULT_DIST_DIR)
    parser.add_argument("--pack", type=Path, default=DEFAULT_PACK_PATH)
    parser.add_argument("--lock", type=Path, default=DEFAULT_LOCK_PATH)
    args = parser.parse_args()
    if args.write:
        return _write_pack(args.dist, args.pack, args.lock)
    return _check_pack(args.dist, args.pack, args.lock)


if __name__ == "__main__":
    raise SystemExit(main())
