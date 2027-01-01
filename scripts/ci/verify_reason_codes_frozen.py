#!/usr/bin/env python3
"""Hard gate: published ``FROZEN_V*`` reason-code snapshots never change.

``rust/crates/cad-plugin-api/src/reason_codes.rs`` keeps one literal array for the
newest snapshot and writes every older snapshot as a prefix of a newer one
(``FROZEN_V10 = FROZEN_V11.split_at(110).0``). Appending a version therefore
legitimately rewrites the old "newest" line (``FROZEN_V11 = &[`` becomes
``FROZEN_V11 = FROZEN_V12.split_at(111).0``), so a line diff cannot tell an
append from an edit. This gate resolves every snapshot to its list of codes on
the base and on the head and compares the lists:

* every snapshot the base publishes must still exist and resolve to the exact
  same codes in the same order (renaming, reordering or deleting a published
  code fails, wherever in the file the edit happens);
* snapshot versions are contiguous (``V1..Vn``) and each one is a prefix of the
  next (append-only);
* ``REASON_CODES_VERSION`` equals the newest snapshot and never decreases.

Adding ``FROZEN_V{n+1}`` (and bumping ``REASON_CODES_VERSION`` to ``n+1``) passes.

The in-crate test ``rust/cadpeek_rs/tests/api_reason_codes_registry.rs`` pins V1
independently and checks the prefix chain inside one tree; it cannot see a code
renamed in both the newest array and its older prefixes at once. This gate
compares against the base tree to close that gap.

Usage::

    verify_reason_codes_frozen.py --base-ref FETCH_HEAD        # head = working tree
    verify_reason_codes_frozen.py --base-file OLD --head-file NEW
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

REGISTRY = "rust/crates/cad-plugin-api/src/reason_codes.rs"

_CONST = re.compile(r"^\s*pub\s+const\s+FROZEN_V(\d+)\b", re.M)
_ALIAS = re.compile(
    r"^\s*pub\s+const\s+FROZEN_V(\d+)\s*:\s*&\[\s*&str\s*\]\s*=\s*"
    r"FROZEN_V(\d+)\s*\.\s*split_at\(\s*(\d+)\s*\)\s*\.\s*0\s*;",
    re.M,
)
_LITERAL = re.compile(
    r"^\s*pub\s+const\s+FROZEN_V(\d+)\s*:\s*&\[\s*&str\s*\]\s*=\s*&\[(.*?)\]\s*;",
    re.M | re.S,
)
_VERSION = re.compile(r"^\s*pub\s+const\s+REASON_CODES_VERSION\s*:\s*u32\s*=\s*(\d+)\s*;", re.M)
_STRING = re.compile(r'"((?:[^"\\]|\\.)*)"')
_LINE_COMMENT = re.compile(r"//[^\n]*")


class GateError(Exception):
    pass


def parse_registry(text: str, label: str) -> tuple[int, dict[int, list[str]]]:
    """Return ``(REASON_CODES_VERSION, {n: codes of FROZEN_Vn})`` or raise."""
    versions = [int(m.group(1)) for m in _VERSION.finditer(text)]
    if len(versions) != 1:
        raise GateError(f"{label}: expected exactly one REASON_CODES_VERSION, found {len(versions)}")
    declared = [int(m.group(1)) for m in _CONST.finditer(text)]
    if len(declared) != len(set(declared)):
        raise GateError(f"{label}: duplicate FROZEN_V* declarations")

    literals: dict[int, list[str]] = {}
    for m in _LITERAL.finditer(text):
        body = _LINE_COMMENT.sub("", m.group(2))
        codes = _STRING.findall(body)
        leftover = _STRING.sub("", body).replace(",", "").strip()
        if leftover:
            raise GateError(f"{label}: FROZEN_V{m.group(1)} holds something other than string literals")
        literals[int(m.group(1))] = codes
    aliases = {int(m.group(1)): (int(m.group(2)), int(m.group(3))) for m in _ALIAS.finditer(text)}

    unparsed = set(declared) - set(literals) - set(aliases)
    if unparsed or set(literals) & set(aliases):
        # Fail closed: an unrecognized form could hide an edit from this gate.
        names = ", ".join(f"FROZEN_V{n}" for n in sorted(unparsed or set(literals) & set(aliases)))
        raise GateError(
            f"{label}: cannot resolve {names}; use `&[...]` or `FROZEN_Vk.split_at(N).0`"
        )

    resolved: dict[int, list[str]] = {}

    def resolve(n: int, seen: tuple[int, ...]) -> list[str]:
        if n in resolved:
            return resolved[n]
        if n in seen:
            raise GateError(f"{label}: FROZEN_V* alias cycle through FROZEN_V{n}")
        if n in literals:
            codes = literals[n]
        elif n in aliases:
            src, length = aliases[n]
            if src not in literals and src not in aliases:
                raise GateError(f"{label}: FROZEN_V{n} refers to undefined FROZEN_V{src}")
            parent = resolve(src, seen + (n,))
            if length > len(parent):
                raise GateError(
                    f"{label}: FROZEN_V{n} takes {length} codes from FROZEN_V{src}, which has {len(parent)}"
                )
            codes = parent[:length]
        else:
            raise GateError(f"{label}: FROZEN_V{n} is not defined")
        resolved[n] = codes
        return codes

    for n in declared:
        resolve(n, ())
    return versions[0], resolved


def check_chain(version: int, snaps: dict[int, list[str]], label: str) -> list[str]:
    errors: list[str] = []
    if not snaps:
        return [f"{label}: no FROZEN_V* snapshots found"]
    newest = max(snaps)
    missing = [n for n in range(1, newest + 1) if n not in snaps]
    if missing:
        errors.append(f"{label}: snapshot versions are not contiguous; missing " +
                      ", ".join(f"FROZEN_V{n}" for n in missing))
    if version != newest:
        errors.append(f"{label}: REASON_CODES_VERSION is {version} but the newest snapshot is FROZEN_V{newest}")
    ordered = sorted(snaps)
    for lo, hi in zip(ordered, ordered[1:]):
        a, b = snaps[lo], snaps[hi]
        if len(b) <= len(a) or b[:len(a)] != a:
            errors.append(f"{label}: FROZEN_V{hi} does not strictly extend FROZEN_V{lo} (append-only)")
    return errors


def compare(base_text: str, head_text: str) -> list[str]:
    base_version, base = parse_registry(base_text, "base")
    head_version, head = parse_registry(head_text, "head")
    errors = check_chain(head_version, head, "head")
    if head_version < base_version:
        errors.append(f"REASON_CODES_VERSION decreased from {base_version} to {head_version}")
    for n in sorted(base):
        if n not in head:
            errors.append(f"FROZEN_V{n} was deleted; published snapshots are permanent")
            continue
        old, new = base[n], head[n]
        if old == new:
            continue
        first = next((i for i, (x, y) in enumerate(zip(old, new)) if x != y), min(len(old), len(new)))
        was = old[first] if first < len(old) else "<end>"
        now = new[first] if first < len(new) else "<end>"
        errors.append(
            f"FROZEN_V{n} changed ({len(old)} -> {len(new)} codes); first difference at index {first}: "
            f"{was!r} -> {now!r}. Append a new FROZEN_V{max(head) + 1 if head else n + 1} instead"
        )
    return errors


def read_ref(ref: str, path: str) -> str:
    try:
        return subprocess.run(
            ["git", "show", f"{ref}:{path}"], check=True, capture_output=True, text=True
        ).stdout
    except subprocess.CalledProcessError as exc:
        raise GateError(f"cannot read {path} at {ref}: {exc.stderr.strip()}") from exc


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--base-ref", help="git revision holding the base registry (head = working tree)")
    src.add_argument("--base-file", type=Path, help="base registry file")
    ap.add_argument("--head-file", type=Path, help="head registry file (default: working tree)")
    ap.add_argument("--path", default=REGISTRY, help=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    try:
        base_text = read_ref(args.base_ref, args.path) if args.base_ref else args.base_file.read_text(encoding="utf-8")
        head_text = (args.head_file or Path(args.path)).read_text(encoding="utf-8")
        errors = compare(base_text, head_text)
    except (GateError, OSError) as exc:
        print(f"::error title=Frozen reason codes::{exc}")
        return 1
    for err in errors:
        print(f"::error title=Frozen reason codes::{err}")
    if errors:
        return 1
    print(f"Frozen reason-code snapshots intact ({args.path})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
