#!/usr/bin/env python3
"""Verify OS backward-compatibility contracts for built release binaries.

Enforces three platform compatibility gates:
  1. Linux (--linux-bin, --max-glibc 2.35):
     Scans dynamic symbol versions via `objdump -T` and fails if any `GLIBC_X.Y`
     symbol exceeds `--max-glibc` (default 2.35 for Ubuntu 22.04 LTS).
  2. macOS (--macos-bin, --max-minos 11.0):
     Inspects Mach-O load commands via `otool -l` (`LC_BUILD_VERSION` / `LC_VERSION_MIN_MACOSX`)
     and fails if the recorded minimum macOS version exceeds `--max-minos`
     (default 11.0 Big Sur, covering macOS 12 Monterey 2021 & macOS 13 Ventura 2022+).
  3. Windows 7 (--win7-bin):
     Parses PE32/PE32+ import directory tables directly in pure Python (no external tools)
     and fails if the executable statically imports known Windows 8/10+ APIs or dynamic MSVC CRT.
"""
from __future__ import annotations

import argparse
import re
import struct
import subprocess
import sys
from pathlib import Path

FORBIDDEN_WIN7_DLLS = {
    "bcryptprimitives.dll",
    "api-ms-win-core-synch-l1-2-0.dll",
    "api-ms-win-core-memory-l1-1-5.dll",
    "api-ms-win-core-path-l1-1-0.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "msvcp140.dll",
}

FORBIDDEN_WIN7_FUNCS = {
    "GetSystemTimePreciseAsFileTime",
    "WaitOnAddress",
    "WakeByAddressSingle",
    "WakeByAddressAll",
    "ProcessPrng",
    "VirtualAlloc2",
    "VirtualAllocFromApp",
    "SetThreadDescription",
    "GetThreadDescription",
    "CompareObjectHandles",
    "PathCchCanonicalizeEx",
    "PrefetchVirtualMemory",
    "DiscardVirtualMemory",
    "OfferVirtualMemory",
}


def parse_ver(s: str) -> tuple[int, ...]:
    return tuple(int(p) for p in s.strip().split("."))


def check_linux_glibc(bin_path: Path, max_glibc: str) -> list[str]:
    if not bin_path.is_file():
        return [f"Linux binary not found: {bin_path}"]
    out = subprocess.check_output(["objdump", "-T", str(bin_path)], text=True, stderr=subprocess.STDOUT)
    versions = sorted(set(re.findall(r"GLIBC_(\d+\.\d+(?:\.\d+)?)", out)), key=parse_ver)
    cap = parse_ver(max_glibc)
    bad = [v for v in versions if parse_ver(v) > cap]
    if bad:
        return [
            f"Linux binary {bin_path.name} requires GLIBC > {max_glibc}: found {bad} "
            f"(all versions: {versions})"
        ]
    top = versions[-1] if versions else "none(static)"
    print(f"[COMPAT-OK] Linux {bin_path.name}: max GLIBC = {top} (<= {max_glibc})")
    return []


def check_macos_minos(bin_path: Path, max_minos: str) -> list[str]:
    if not bin_path.is_file():
        return [f"macOS binary not found: {bin_path}"]
    out = subprocess.check_output(["otool", "-l", str(bin_path)], text=True, stderr=subprocess.STDOUT)
    found: list[str] = []
    lines = out.splitlines()
    for i, line in enumerate(lines):
        s = line.strip()
        if s == "cmd LC_BUILD_VERSION":
            for j in range(i + 1, min(i + 10, len(lines))):
                m = re.match(r"^\s*minos\s+(\d+\.\d+(?:\.\d+)?)", lines[j])
                if m:
                    found.append(m.group(1))
                    break
        elif s == "cmd LC_VERSION_MIN_MACOSX":
            for j in range(i + 1, min(i + 8, len(lines))):
                m = re.match(r"^\s*version\s+(\d+\.\d+(?:\.\d+)?)", lines[j])
                if m:
                    found.append(m.group(1))
                    break
    if not found:
        return [f"macOS binary {bin_path.name}: could not find LC_BUILD_VERSION/LC_VERSION_MIN_MACOSX"]
    cap = parse_ver(max_minos)
    bad = [v for v in found if parse_ver(v) > cap]
    if bad:
        return [
            f"macOS binary {bin_path.name} has minos > {max_minos}: found {bad} "
            f"(set MACOSX_DEPLOYMENT_TARGET={max_minos} before building)"
        ]
    print(f"[COMPAT-OK] macOS {bin_path.name}: minos = {found} (<= {max_minos})")
    return []


def _rva_to_offset(rva: int, sections: list[tuple[int, int, int, int]]) -> int | None:
    for vaddr, vsize, raw_ptr, raw_size in sections:
        span = max(vsize, raw_size)
        if vaddr <= rva < vaddr + span:
            off = raw_ptr + (rva - vaddr)
            return off
    return None


def _read_cstr(data: bytes, off: int) -> str:
    end = data.find(b"\x00", off)
    if end == -1:
        end = len(data)
    return data[off:end].decode("ascii", errors="replace")


def parse_pe_imports(data: bytes) -> dict[str, list[str]]:
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise ValueError("Not a valid PE/MZ executable")
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_off + 24 > len(data) or data[pe_off : pe_off + 4] != b"PE\x00\x00":
        raise ValueError("Missing PE signature")
    num_sections = struct.unpack_from("<H", data, pe_off + 6)[0]
    opt_hdr_size = struct.unpack_from("<H", data, pe_off + 20)[0]
    opt_off = pe_off + 24
    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == 0x20B:  # PE32+
        is_pe64 = True
        dd_off = opt_off + 112
    elif magic == 0x10B:  # PE32
        is_pe64 = False
        dd_off = opt_off + 96
    else:
        raise ValueError(f"Unsupported PE optional header magic: 0x{magic:x}")

    import_rva, import_size = struct.unpack_from("<II", data, dd_off + 8)
    sec_off = opt_off + opt_hdr_size
    sections: list[tuple[int, int, int, int]] = []
    for i in range(num_sections):
        base = sec_off + i * 40
        vsize, vaddr, raw_size, raw_ptr = struct.unpack_from("<IIII", data, base + 8)
        sections.append((vaddr, vsize, raw_ptr, raw_size))

    imports: dict[str, list[str]] = {}
    if import_rva == 0 or import_size == 0:
        return imports
    desc_off = _rva_to_offset(import_rva, sections)
    if desc_off is None:
        return imports

    while desc_off + 20 <= len(data):
        orig_first_thunk, _, _, name_rva, first_thunk = struct.unpack_from("<IIIII", data, desc_off)
        desc_off += 20
        if orig_first_thunk == 0 and name_rva == 0 and first_thunk == 0:
            break
        name_off = _rva_to_offset(name_rva, sections)
        if name_off is None:
            continue
        dll = _read_cstr(data, name_off)
        funcs: list[str] = []
        thunk_rva = orig_first_thunk if orig_first_thunk != 0 else first_thunk
        thunk_off = _rva_to_offset(thunk_rva, sections)
        if thunk_off is not None:
            step = 8 if is_pe64 else 4
            ord_mask = (1 << 63) if is_pe64 else (1 << 31)
            fmt = "<Q" if is_pe64 else "<I"
            while thunk_off + step <= len(data):
                val = struct.unpack_from(fmt, data, thunk_off)[0]
                thunk_off += step
                if val == 0:
                    break
                if val & ord_mask:
                    continue
                hint_off = _rva_to_offset(int(val & 0x7FFFFFFF), sections)
                if hint_off is not None and hint_off + 2 < len(data):
                    funcs.append(_read_cstr(data, hint_off + 2))
        imports[dll] = funcs
    return imports


def check_win7_pe(bin_path: Path) -> list[str]:
    if not bin_path.is_file():
        return [f"Windows binary not found: {bin_path}"]
    imports = parse_pe_imports(bin_path.read_bytes())
    errors: list[str] = []
    for dll, funcs in sorted(imports.items()):
        low = dll.lower()
        if low in FORBIDDEN_WIN7_DLLS:
            errors.append(f"Win7 binary {bin_path.name} statically imports forbidden DLL `{dll}`")
        bad_funcs = sorted(f for f in funcs if f in FORBIDDEN_WIN7_FUNCS)
        if bad_funcs:
            errors.append(
                f"Win7 binary {bin_path.name} statically imports Win8/10+ APIs from `{dll}`: {bad_funcs}"
            )
    if not errors:
        print(
            f"[COMPAT-OK] Win7 {bin_path.name}: {len(imports)} imported DLLs verified clean "
            f"({', '.join(sorted(imports.keys()))})"
        )
    return errors


def main() -> int:
    ap = argparse.ArgumentParser(description="Verify OS backward-compatibility of release binaries")
    ap.add_argument("--linux-bin", type=Path)
    ap.add_argument("--max-glibc", default="2.35")
    ap.add_argument("--macos-bin", type=Path)
    ap.add_argument("--max-minos", default="11.0")
    ap.add_argument("--win7-bin", type=Path)
    args = ap.parse_args()

    errors: list[str] = []
    if args.linux_bin:
        errors.extend(check_linux_glibc(args.linux_bin, args.max_glibc))
    if args.macos_bin:
        errors.extend(check_macos_minos(args.macos_bin, args.max_minos))
    if args.win7_bin:
        errors.extend(check_win7_pe(args.win7_bin))

    if not (args.linux_bin or args.macos_bin or args.win7_bin):
        ap.error("Specify at least one of --linux-bin, --macos-bin, or --win7-bin")

    if errors:
        for e in errors:
            print(f"[COMPAT-FAIL] {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
