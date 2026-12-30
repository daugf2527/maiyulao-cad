#!/usr/bin/env python3
"""Pack or verify `web/dist` into `rust/crates/cad-web/assets/web-ui.pack`.

The pack allows pure-Rust CI builds, `maturin sdist`, and downstream Source builds
without Node.js installed to embed the exact compressed Web UI assets.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import re
import struct
import sys
from pathlib import Path

PACK_MAGIC = b"CWPK\x01\x00\x00\x00"
REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DIST_DIR = REPO_ROOT / "web" / "dist"
DEFAULT_PACK_PATH = REPO_ROOT / "rust" / "crates" / "cad-web" / "assets" / "web-ui.pack"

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


def _write_pack(dist_dir: Path, pack_path: Path) -> int:
    entries = _collect_dist_entries(dist_dir)
    pack_bytes = _encode_pack(entries)
    pack_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = pack_path.with_suffix(".pack.tmp")
    tmp_path.write_bytes(pack_bytes)
    tmp_path.replace(pack_path)
    print(f"Packed {len(entries)} files from {dist_dir} -> {pack_path} ({len(pack_bytes)} bytes)")
    return 0


def _check_pack(dist_dir: Path, pack_path: Path) -> int:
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
    args = parser.parse_args()
    if args.write:
        return _write_pack(args.dist, args.pack)
    return _check_pack(args.dist, args.pack)


if __name__ == "__main__":
    raise SystemExit(main())
