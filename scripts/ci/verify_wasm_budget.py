#!/usr/bin/env python3
"""First-load size budget for the browser (WASM) build (#783, phase 0).

The phase-0 decision in #783 fixes the compressed size a visitor downloads
before the first drawing at <= 8 MiB. This gate measures a built ``.wasm``
module the way a static host serves it (gzip, level 9) and fails when the
module is over budget, so the number cannot drift upwards unnoticed.

The check refuses anything that is not a WebAssembly binary (magic ``\\0asm``,
version 1). A missing, empty, truncated or mistaken file is a failure, never a
small number that passes.

Measure the module emitted by ``cargo build --release --target
wasm32-unknown-unknown``. It still carries the ``wasm-bindgen`` custom
sections that the ``wasm-bindgen`` CLI strips later, so the figure is an upper
bound for the shipped ``*_bg.wasm``. The gzip stream is written without a file
name or timestamp, which keeps the figure reproducible (``gzip -9 -n``).

Usage::

    python3 scripts/ci/verify_wasm_budget.py path/to/module.wasm [--max-gzip-bytes N]
"""
from __future__ import annotations

import argparse
import gzip
import sys
from dataclasses import dataclass
from pathlib import Path

MAX_FIRST_LOAD_GZIP_BYTES = 8 * 1024 * 1024
WASM_MAGIC = b"\0asm"
WASM_VERSION_1 = b"\x01\x00\x00\x00"


@dataclass(frozen=True)
class WasmSize:
    raw_bytes: int
    gzip_bytes: int


def measure(path: Path) -> WasmSize:
    """Return the raw and gzip-9 size of a WebAssembly binary.

    Raises ``ValueError`` when ``path`` is not a version-1 WebAssembly module
    and ``OSError`` when it cannot be read.
    """
    data = path.read_bytes()
    if len(data) < 8 or data[:4] != WASM_MAGIC:
        raise ValueError(f"{path} is not a WebAssembly binary (missing \\0asm magic)")
    if data[4:8] != WASM_VERSION_1:
        raise ValueError(f"{path} has unsupported WebAssembly version {data[4:8].hex()}")
    if len(data) == 8:
        raise ValueError(f"{path} is an empty WebAssembly module (header only)")
    return WasmSize(len(data), len(gzip.compress(data, compresslevel=9, mtime=0)))


def check(path: Path, max_gzip_bytes: int = MAX_FIRST_LOAD_GZIP_BYTES) -> tuple[list[str], WasmSize | None]:
    if max_gzip_bytes <= 0:
        return [f"[WASM-BUDGET] budget must be positive, got {max_gzip_bytes}"], None
    try:
        size = measure(path)
    except (OSError, ValueError) as exc:
        return [f"[WASM-BUDGET] cannot measure {path}: {exc}"], None
    if size.gzip_bytes > max_gzip_bytes:
        return [
            f"[WASM-BUDGET] {path} is {size.gzip_bytes:,} bytes gzip-9 "
            f"({size.gzip_bytes / 1048576:.2f} MiB) > {max_gzip_bytes:,} bytes "
            f"({max_gzip_bytes / 1048576:.2f} MiB) first-load budget (#783); "
            "split lazily loaded features out of the first module instead of raising the budget"
        ], size
    return [], size


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Browser WASM first-load size budget (#783)")
    ap.add_argument("wasm", type=Path, help="built .wasm module")
    ap.add_argument(
        "--max-gzip-bytes",
        type=int,
        default=MAX_FIRST_LOAD_GZIP_BYTES,
        help=f"gzip-9 budget in bytes (default {MAX_FIRST_LOAD_GZIP_BYTES:,} = 8 MiB)",
    )
    args = ap.parse_args(argv)
    errors, size = check(args.wasm, args.max_gzip_bytes)
    if errors:
        for e in errors:
            print(e, file=sys.stderr)
        return 1
    assert size is not None
    print(
        f"WASM BUDGET PASSED: {args.wasm} raw={size.raw_bytes:,} bytes, "
        f"gzip-9={size.gzip_bytes:,} bytes ({size.gzip_bytes / 1048576:.2f} MiB "
        f"<= {args.max_gzip_bytes / 1048576:.2f} MiB)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
