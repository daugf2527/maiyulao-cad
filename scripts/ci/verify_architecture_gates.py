#!/usr/bin/env python3
"""Automated architecture & anti-bypass CI gates for maiyulao-cad (R1 P0 -> P2).

Enforces physical guardrails directly against Rust source files (excluding comments
and `#[cfg(test)]` modules), compiled release binary size, and Python shim limits:

  --phase p0:
    1. Kernel zero reverse-dependency: pure kernel modules MUST have 0 `domains::` calls.
    2. Kernel zero unregistered CJK / vendor lexicons:
       - 0 CJK string literals in pure kernel modules (except whitelisted format-standard
         unit/dim symbols in `format_units.rs` / `topology.rs` and <=3 CLI help descriptions).
       - 0 vendor class prefixes (`TCH_`, `TIANZHENG`, `AECC_`) in pure kernel modules.
    3. Unified ablation switch: no stray private `MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN` bypasses
       outside the central `RuntimeConfig` (`cad-runtime/src/runtime_config.rs`), which hosts
       inject into `cad_kernel::domain_lexicons_disabled()`; also scanned in
       `rust/crates/cad-sidecar/src`; the sidecar `project_graph.rs` holds 0 CJK
       literals and 0 `Regex::new` (lexicons injected from `domains/project_lexicon.rs`).
    4. Release binary size cap: `<= 50.0 MiB` (`52_428_800` bytes; accounts for pure-Rust `hayro-interpret` PDF engine + embedded `cad-vm` JS/TS compiler + `ezpz` 2D constraint solver; `vello_cpu` is opt-in via `vello-experimental`) when `--check-binary` is passed.
    5. Thin Python shim: `src/cadpeek/__init__.py <= 200` lines.

  --phase p1 (adds on top of p0):
    6. Core crate boundaries enforced across workspace crates.
    7. Production `impl CustomObjectEnabler >= 4` and `impl DomainAnalyzer >= 3`.
    8. `Instant::now()` wall-clock cutoffs == 0 in kernel geometry/layout modules.

  --phase p2 (adds on top of p1):
    9. Physical `rust/crates/cad-kernel` crate with zero domain dependencies.
   10. Production `EntityType::Insert(` expansion confined to <= 1 kernel module (`expander.rs`).
   11. `rust/cadpeek_rs/src/lib.rs <= 6000` lines.
   12. Model and viewport area paths use shared preparation and stitching.
   13. Industrial Rust engineering standards mechanical ratchets (#286):
       - `[P2-NO-BROAD-ALLOW]` (#281)
       - `[P2-WORKSPACE-ZERO-UNWRAP]` (#284)
       - `[P2-NO-NEW-THREAD-LOCAL]` (#261)
       - `[P2-CENTRALIZED-ENV-CONFIG]` (#283)
       - `[P2-NO-NAN-UNSAFE-SORT]` (#276)
       - `[P2-NO-NEW-TOO-MANY-ARGS]` (#266)
       - `[P2-MAX-NEW-FN-LINES]` (#266)
       - `[P2-STRING-ERROR-BUDGET-RATCHET]` (#263)
       - `[P2-MAP-ERR-STRING-ERASURE-RATCHET]` (#263)
       - `[P2-ERROR-CLASSIFY-GUESS-RATCHET]` (#263)
       - `[P2-NO-NEW-SCORE-MAGIC]` (#278)
       - `[P2-PUBLIC-REPO-HYGIENE]` (MIT public hygiene)
   14. `[P2-WASM-PORTABLE-VM]` (#783): `cad-vm` and its browser probe use no std API that
       compiles for wasm32-unknown-unknown but panics or returns Unsupported at run time
       (`std::time::{Instant,SystemTime}`, `std::thread`, `std::fs`, `std::process`, `std::net`, `rayon`).
   15. `[P2-SHADOW-PARSER-FULL]` (#1370): direct CAD/PDF parser dependencies in any repository
       Cargo manifest are restricted to existing consumers. `workspace = true` aliases resolve
       against the owning workspace (`\\` separators and a unique case-folded match accepted, as
       Cargo does on Windows); an explicit `package.workspace` that is absolute (drive-qualified
       included), leaves the repository, or does not open a scanned in-repo `[workspace]`
       manifest (symlink/junction targets checked on disk) fails closed, and so does an
       inherited alias the workspace does not define.
"""
from __future__ import annotations

import argparse
import os
import posixpath
import re
import sys
from collections.abc import Iterator
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SRC_ROOT = REPO / "rust/cadpeek_rs/src"
KERNEL_CRATE_ROOT = REPO / "rust/crates/cad-kernel"
SCENE_IR_CRATE_ROOT = REPO / "rust/crates/cad-scene-ir"
SCENE_IR_SRC_ROOT = SCENE_IR_CRATE_ROOT / "src"
CAD_VM_SRC_ROOT = REPO / "rust/crates/cad-vm/src"
SIDECAR_SRC_ROOT = REPO / "rust/crates/cad-sidecar/src"
RUNTIME_SRC_ROOT = REPO / "rust/crates/cad-runtime/src"
DOMAINS_PLUGIN_ROOT = REPO / "rust/plugins/domains"
JSON_PROJECTION_CRATE_ROOT = REPO / "rust/crates/cad-json-projection"
# Code moved out of the main crate stays under the rules written for the main crate.
MAIN_CRATE_SRC_ROOTS = (SRC_ROOT, DOMAINS_PLUGIN_ROOT, JSON_PROJECTION_CRATE_ROOT / "src")
SIDECAR_PROJECT_GRAPH = SIDECAR_SRC_ROOT / "project_graph.rs"
DEFAULT_BIN = REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"

MAX_RELEASE_BYTES = 50 * 1024 * 1024
MAX_PY_SHIM_LINES = 200

# Pure kernel modules in `rust/cadpeek_rs/src` that MUST NEVER call `domains::`
# (All `rust/crates/cad-kernel/src/**/*.rs` and `rust/crates/cad-scene-ir/src/**/*.rs`
# are scanned automatically in `check_p0`.)
PURE_KERNEL_NO_DOMAINS = [
    "rich_ir/mod.rs",
    "rich_ir/normalize.rs",
    "rich_ir/style.rs",
    "rich_ir/transform.rs",
    "rich_ir/explode_bridge.rs",
    "cad_protocol.rs",
    "render.rs",
    "pdf_export.rs",
    "svg_labels.rs",
    "topology.rs",
    "batch_frames.rs",
    "inspect_engine.rs",
    "measure_search.rs",
    "plugin_host.rs",
    "response_envelope.rs",
    "command_dispatch.rs",
    "command_dispatch/query.rs",
    "command_dispatch/measure.rs",
    "project_audit.rs",
    "symbol_takeoff.rs",
    "elicitation_eval.rs",
    "native_enablers_bridge.rs",
    "pyo3_bindings.rs",
    "bin/cadpeek_rs.rs",
]

# Kernel modules in `rust/cadpeek_rs/src` that MUST have 0 production CJK string literals
STRICT_ZERO_CJK_KERNEL = [
    "rich_ir/mod.rs",
    "rich_ir/normalize.rs",
    "rich_ir/style.rs",
    "rich_ir/transform.rs",
    "rich_ir/explode_bridge.rs",
    "cad_protocol.rs",
    "render.rs",
    "pdf_export.rs",
    "svg_labels.rs",
    "batch_frames.rs",
    "lib.rs",
    "dimensions_scale.rs",
    "inspect_engine.rs",
    "titleblock_tables.rs",
    "measure_search.rs",
    "pyo3_bindings.rs",
]

# Kernel modules in `rust/cadpeek_rs/src` that MUST NOT hardcode vendor class strings (`TCH_`, `TIANZHENG`, `TARCH`, `AECC_`)
STRICT_ZERO_VENDOR_KERNEL = [
    "rich_ir/mod.rs",
    "rich_ir/normalize.rs",
    "cad_protocol.rs",
    "render.rs",
    "pdf_export.rs",
    "topology.rs",
    "batch_frames.rs",
    "lib.rs",
    "dimensions_scale.rs",
    "inspect_engine.rs",
    "titleblock_tables.rs",
    "measure_search.rs",
    "pyo3_bindings.rs",
]

VENDOR_RE = re.compile(r'"[^"]*(?<![A-Za-z0-9])(?:TCH_|TIANZHENG|TARCH|AECC_)[^"]*"')
STR_LIT_RE = re.compile(r'"([^"\\]*(?:\\.[^"\\]*)*)"')

_BLOCK_COMMENT_RE = re.compile(r"/\*.*?\*/", re.S)
_TEST_ATTR_RE = re.compile(r"^#\[\s*(?:cfg\s*\(\s*test\s*\)|test)\s*\]$")
# Every Rust literal that can hide quotes, braces or `//`: raw strings (`r#"…"#`),
# plain/byte strings, and char/byte literals including `'"'`, `'{'`, `'\''`,
# `'\x7f'` and `'\u{1F600}'`. Lifetimes (`'a`) never match: they have no closing quote.
_RUST_LIT_RE = re.compile(
    r'r(?P<raw_hashes>#+)"[\s\S]*?"(?P=raw_hashes)|r"[^"]*"|"(?:\\[\s\S]|[^"\\])*"'
    r"|'(?:\\(?:u\{[0-9A-Fa-f_]{1,8}\}|x[0-9A-Fa-f]{2}|[\s\S])|[^'\\\n])'"
)
_LINE_COMMENT_OR_LIT_RE = re.compile(rf"{_RUST_LIT_RE.pattern}|//.*$")
_FN_DECL_RE = re.compile(
    r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?"
    r"(?:extern\s+(?:\"[^\"]*\"\s+)?)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)

_PROD_LINES_CACHE: dict[Path, tuple[int, int, list[tuple[int, str]], str]] = {}


def _strip_line_comment(line: str) -> str:
    if "//" not in line:
        return line
    if '"' not in line and "'" not in line:
        return line.split("//", 1)[0]
    return _LINE_COMMENT_OR_LIT_RE.sub(lambda m: "" if m.group(0).startswith("//") else m.group(0), line)


def _brace_delta(line: str) -> tuple[int, int]:
    if "{" not in line and "}" not in line:
        return 0, 0
    s = _RUST_LIT_RE.sub("", line) if ('"' in line or "'" in line) else line
    return s.count("{"), s.count("}")


def strip_tests_and_comments(text: str) -> list[tuple[int, str]]:
    """Return production `(lineno, code)` pairs excluding `#[cfg(test)]`/`#[test]` items and comments."""
    cleaned = (
        _BLOCK_COMMENT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), text)
        if "/*" in text
        else text
    )
    out: list[tuple[int, str]] = []
    in_test_attr = False
    skip_brace_depth = 0
    for idx, raw in enumerate(cleaned.splitlines(), 1):
        line = _strip_line_comment(raw)
        if skip_brace_depth > 0:
            if "{" in line or "}" in line:
                opened, closed = _brace_delta(line)
                skip_brace_depth += opened - closed
            continue
        if in_test_attr:
            s = line.strip()
            if not s or s.startswith("#["):
                continue
            opened, closed = _brace_delta(line)
            if opened > 0:
                skip_brace_depth = opened - closed
                in_test_attr = False
            elif s.endswith(";"):
                in_test_attr = False
            continue
        if "#[" in line and _TEST_ATTR_RE.match(line.strip()):
            in_test_attr = True
            continue
        out.append((idx, line))
    return out


def _read_prod_entry(path: Path) -> tuple[list[tuple[int, str]], str]:
    st = path.stat()
    cached = _PROD_LINES_CACHE.get(path)
    if cached is not None and cached[0] == st.st_mtime_ns and cached[1] == st.st_size:
        return cached[2], cached[3]
    lines = strip_tests_and_comments(path.read_text(encoding="utf-8"))
    blob = "\n".join(code for _, code in lines)
    _PROD_LINES_CACHE[path] = (st.st_mtime_ns, st.st_size, lines, blob)
    return lines, blob


def read_prod_lines(path: Path) -> list[tuple[int, str]]:
    """Read and strip a Rust source file with `(mtime_ns, size)` memoization."""
    return _read_prod_entry(path)[0]


def read_prod_blob(path: Path) -> str:
    """Return joined production code text for `path` (memoized alongside `read_prod_lines`)."""
    return _read_prod_entry(path)[1]


_CJK_RE = re.compile(r"[\u4e00-\u9fff]")


def has_cjk(s: str) -> bool:
    return not s.isascii() and bool(_CJK_RE.search(s))


def main_crate_sources() -> list[Path]:
    return sorted(p for root in MAIN_CRATE_SRC_ROOTS for p in root.rglob("*.rs"))


def check_p0(check_binary: bool, binary_path: Path) -> list[str]:
    errors: list[str] = []

    # 1. Pure kernel modules MUST have 0 `domains::` references (including all `cad-kernel/src/*.rs`)
    for rel in PURE_KERNEL_NO_DOMAINS:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in read_prod_lines(p):
            if "domains::" in code:
                errors.append(f"[KERNEL-DOMAIN] {rel}:{ln} references `domains::`: {code.strip()[:100]}")
    for crate_src in (KERNEL_CRATE_ROOT / "src", SCENE_IR_SRC_ROOT):
        if not crate_src.is_dir():
            continue
        for p in sorted(crate_src.rglob("*.rs")):
            if p.name == "tests.rs":
                continue
            rel = p.relative_to(REPO).as_posix()
            check_cjk = p.name not in ("format_units.rs", "scale_consensus.rs")
            for ln, code in read_prod_lines(p):
                if "domains::" in code:
                    errors.append(f"[KERNEL-DOMAIN] {rel}:{ln} references `domains::`: {code.strip()[:100]}")
                if '"' in code:
                    if VENDOR_RE.search(code):
                        errors.append(f"[KERNEL-VENDOR] {rel}:{ln} hardcodes vendor class token: {code.strip()[:100]}")
                    if check_cjk and not code.isascii():
                        for lit in STR_LIT_RE.findall(code):
                            if has_cjk(lit):
                                errors.append(f"[KERNEL-CJK] {rel}:{ln} contains CJK literal {lit!r}")

    if CAD_VM_SRC_ROOT.is_dir():
        for p in sorted(CAD_VM_SRC_ROOT.rglob("*.rs")):
            rel = p.relative_to(REPO).as_posix()
            for ln, code in read_prod_lines(p):
                if "domains::" in code:
                    errors.append(f"[KERNEL-DOMAIN] {rel}:{ln} references `domains::`: {code.strip()[:100]}")
                if '"' in code:
                    if VENDOR_RE.search(code):
                        errors.append(f"[KERNEL-VENDOR] {rel}:{ln} hardcodes vendor class token: {code.strip()[:100]}")
                    if not code.isascii():
                        for lit in STR_LIT_RE.findall(code):
                            if has_cjk(lit):
                                errors.append(f"[KERNEL-CJK] {rel}:{ln} contains CJK literal {lit!r}")

    # 2. Strict zero CJK literals in pure kernel modules
    for rel in STRICT_ZERO_CJK_KERNEL:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in read_prod_lines(p):
            if '"' in code and not code.isascii():
                for lit in STR_LIT_RE.findall(code):
                    if has_cjk(lit):
                        errors.append(f"[KERNEL-CJK] {rel}:{ln} contains CJK literal {lit!r}")

    # 2a. Sidecar project graph holds no lexicon: 0 CJK literals and 0 regex construction
    if SIDECAR_PROJECT_GRAPH.exists():
        rel = SIDECAR_PROJECT_GRAPH.relative_to(REPO).as_posix()
        for ln, code in strip_tests_and_comments(SIDECAR_PROJECT_GRAPH.read_text(encoding="utf-8")):
            for lit in STR_LIT_RE.findall(code):
                if has_cjk(lit):
                    errors.append(f"[SIDECAR-LEXICON] {rel}:{ln} contains CJK literal {lit!r}")
            if "Regex::new" in code:
                errors.append(
                    f"[SIDECAR-LEXICON] {rel}:{ln} builds a regex; project lexicons belong in rust/plugins/domains/project_lexicon.rs"
                )

    # 2b. Format-standard CJK + English scope-cue allowlist cap
    fmt_cjk = 0
    for p in (
        KERNEL_CRATE_ROOT / "src/format_units.rs",
        SRC_ROOT / "format_units.rs",
        SRC_ROOT / "topology.rs",
    ):
        if not p.exists():
            continue
        for _, code in read_prod_lines(p):
            for lit in STR_LIT_RE.findall(code):
                if has_cjk(lit):
                    fmt_cjk += 1
    if fmt_cjk > 55:
        errors.append(f"[FORMAT-CJK-CAP] format_units.rs + topology.rs CJK literals={fmt_cjk} > 55")

    fmt_units_path = KERNEL_CRATE_ROOT / "src/format_units.rs"
    if fmt_units_path.exists():
        en_scope_tokens = {
            "GENERAL NOTE", "ALL DIMENSION", "DETAIL ", "SECTION ",
            "ELEV", "EL.", "COORD", "STATION", "SLOPE",
        }
        # Standard ISO/ASME/GB non-numeric dimension annotation tokens.
        en_modifier_tokens = {
            "EQ", "EQUAL", "TYP", "TYPICAL", "REF", "MIN", "MAX", "NTS", "N.T.S",
            "VARIES", "VAR", "SIM", "MATCH", "VIF", "VERIFY", "HOLD", "TBD", "UNO", "CLR", "CL",
        }
        en_registered = en_scope_tokens | en_modifier_tokens
        en_keyword_re = re.compile(r"^[A-Z][A-Z .]*$")
        en_hits = 0
        en_keywords = 0
        for ln, code in strip_tests_and_comments(fmt_units_path.read_text(encoding="utf-8")):
            for lit in STR_LIT_RE.findall(code):
                if lit in en_scope_tokens:
                    en_hits += 1
                if sum(c.isalpha() for c in lit) >= 2 and en_keyword_re.match(lit):
                    en_keywords += 1
                    if lit not in en_registered:
                        errors.append(
                            f"[FORMAT-EN-UNREGISTERED] format_units.rs:{ln} English keyword literal {lit!r} "
                            "is not registered in the gate allowlist / docs/heuristic_governance.md"
                        )
        if en_hits > 12:
            errors.append(f"[FORMAT-EN-SCOPE-CAP] format_units.rs English scope literals={en_hits} > 12")
        if en_keywords > 32:
            errors.append(f"[FORMAT-EN-CAP] format_units.rs English keyword literals={en_keywords} > 32")
        governance_doc = REPO / "docs/heuristic_governance.md"
        if governance_doc.exists():
            doc_text = governance_doc.read_text(encoding="utf-8")
            for tok in sorted(en_registered):
                if f"`{tok.strip()}`" not in doc_text:
                    errors.append(
                        f"[FORMAT-EN-DOC] English keyword {tok!r} allowed in format_units.rs is not listed in docs/heuristic_governance.md"
                    )

    # 2b-ii. Pure-kernel modules must NEVER bypass hook registries to call `domains::` directly
    pure_kernel_no_domain_files = (
        "cad_protocol.rs",
        "titleblock_tables.rs",
        "dimensions_scale.rs",
        "render.rs",
        "batch_frames.rs",
    )
    for rel in pure_kernel_no_domain_files:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in read_prod_lines(p):
            if "domains::" in code:
                errors.append(
                    f"[KERNEL-DOMAIN] {rel}:{ln} bypasses hook registry to call domains:: directly: {code.strip()[:100]}"
                )

    # 2b-iii. Domain geometry/annotation analyzers must consume `wcs_view` instead of raw OCS entity fields
    raw_ocs_re = re.compile(
        r"(\.insertion_point\b|\.alignment_point\b|\.text_middle_point\b|\.start_angle\b|\.end_angle\b|\.first_corner\b|\bocs_to_wcs_xy\b|\bocs_arc_)"
    )
    for rel in ("mcad.rs", "aec_rooms.rs", "arrow_attr.rs"):
        p = DOMAINS_PLUGIN_ROOT / rel
        if not p.exists():
            continue
        for ln, code in read_prod_lines(p):
            if raw_ocs_re.search(code):
                errors.append(
                    f"[DOMAIN-NO-RAW-OCS] {rel}:{ln} accesses raw OCS field/helper directly instead of crate::wcs_view: {code.strip()[:100]}"
                )

    # 2c. Zero vendor prefixes (`TCH_`, `TIANZHENG`, `TARCH`, `AECC_`) in pure kernel modules
    for rel in STRICT_ZERO_VENDOR_KERNEL:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in read_prod_lines(p):
            if '"' in code and VENDOR_RE.search(code):
                errors.append(f"[KERNEL-VENDOR] {rel}:{ln} hardcodes vendor class token: {code.strip()[:100]}")

    # 3. Single ablation source check (only cad-runtime/src/runtime_config.rs may name ablation env vars)
    ablation_env_tokens = (
        "MAIYULAO_DISABLE_DOMAIN_LEXICONS",
        "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN",
        "MAIYULAO_NO_TITLEBLOCK_LEXICON",
        "MAIYULAO_DISABLE_PROJECT_CONSISTENCY",
    )
    for root_dir in (*MAIN_CRATE_SRC_ROOTS, KERNEL_CRATE_ROOT / "src", SCENE_IR_SRC_ROOT, SIDECAR_SRC_ROOT, RUNTIME_SRC_ROOT):
        for p in sorted(root_dir.rglob("*.rs")):
            rel = p.relative_to(REPO).as_posix()
            if rel in (
                "rust/crates/cad-runtime/src/runtime_config.rs",
                "rust/cadpeek_rs/src/lib_tests.rs",
            ):
                continue
            for ln, code in read_prod_lines(p):
                if any(tok in code for tok in ablation_env_tokens):
                    errors.append(
                        f"[ABLATION-SPLIT] {rel}:{ln} reads ablation env directly instead of the cad_kernel ablation helpers"
                    )
                if "lexicon_ablation_enabled" in code and rel.startswith("rust/plugins/domains/"):
                    if '"lexicon_ablation_enabled"' not in code and "lexicon_ablation_enabled:" not in code:
                        errors.append(
                            f"[ABLATION-SCATTERED] {rel}:{ln} checks ablation inside domain provider instead of hook registry boundary"
                        )

    # 4. Thin Python shim line cap
    py_init = REPO / "src/cadpeek/__init__.py"
    if py_init.exists():
        n_py = len(py_init.read_text(encoding="utf-8").splitlines())
        if n_py > MAX_PY_SHIM_LINES:
            errors.append(f"[PY-SHIM] src/cadpeek/__init__.py has {n_py} lines > {MAX_PY_SHIM_LINES}")

    # 5. Binary size cap
    if check_binary:
        if not binary_path.is_file():
            errors.append(f"[BINARY-SIZE] release binary missing at {binary_path}")
        else:
            sz = binary_path.stat().st_size
            mib = sz / (1024 * 1024)
            if sz > MAX_RELEASE_BYTES:
                max_mib = MAX_RELEASE_BYTES / (1024 * 1024)
                errors.append(
                    f"[BINARY-SIZE] {binary_path.name} is {sz:,} bytes ({mib:.2f} MiB) > {max_mib:.2f} MiB ({MAX_RELEASE_BYTES:,} bytes)"
                )

    return errors


def check_p1() -> list[str]:
    errors: list[str] = []
    enablers = 0
    analyzers = 0
    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or p.name == "lib_tests.rs":
            continue
        for _, code in read_prod_lines(p):
            if "CustomObjectEnabler" in code and re.search(r"\bimpl\b.*\bCustomObjectEnabler\b", code):
                enablers += 1
            if "DomainAnalyzer" in code and re.search(r"\bimpl\b.*\bDomainAnalyzer\b", code):
                analyzers += 1
    if enablers < 4:
        errors.append(f"[P1-TRAITS] production impl CustomObjectEnabler = {enablers} < 4")
    if analyzers < 3:
        errors.append(f"[P1-TRAITS] production impl DomainAnalyzer = {analyzers} < 3")
    for p in (
        SCENE_IR_SRC_ROOT / "scene_ir.rs",
        SRC_ROOT / "batch_frames.rs",
        SRC_ROOT / "cad_protocol.rs",
    ):
        if p.exists():
            rel = p.relative_to(REPO).as_posix()
            for ln, code in read_prod_lines(p):
                if "Instant::now" in code:
                    errors.append(f"[P1-WALLCLOCK] {rel}:{ln} uses Instant::now() in deterministic kernel")
    # 9. Heuristic rule_telemetry coverage (>= 25 distinct rule IDs)
    telemetry_ids: set[str] = set()
    telemetry_re = re.compile(r'rule_telemetry::record_hit\("([^"]+)"\)')
    for scan_root in (SRC_ROOT, DOMAINS_PLUGIN_ROOT):
      if not scan_root.is_dir():
          continue
      for p in sorted(scan_root.rglob("*.rs")):
        if p.name == "lib_tests.rs":
            continue
        for _, code in read_prod_lines(p):
            if "record_hit" in code:
                for rid in telemetry_re.findall(code):
                    telemetry_ids.add(rid)
    if len(telemetry_ids) < 25:
        errors.append(f"[P1-TELEMETRY] distinct rule_telemetry::record_hit IDs = {len(telemetry_ids)} < 25")
    return errors


def check_area_paths(source: Path, scene_source: Path = SCENE_IR_SRC_ROOT) -> list[str]:
    """Check production call sites, excluding comments, declarations and test modules."""
    def code(base: Path, name: str) -> str:
        path = base / name
        if not path.is_file():
            return ""
        return "\n".join(line for _, line in strip_tests_and_comments(path.read_text(encoding="utf-8")))

    errors = []
    scene = "\n".join(
        code(scene_source, rel)
        for rel in ("scene_ir.rs", "scene_ir/area_engine.rs", "scene_ir/paperspace_measure.rs")
    )
    stitch = code(scene_source, "scene_ir/stitch.rs")
    for name in ("compute_closed_loops_with_all_opts_budgeted", "prepare_model_region_contours"):
        body = re.search(rf"^(?:pub(?:\([^)]*\))?\s+)?fn {name}\b.*?^\}}", scene, re.M | re.S)
        for call in ("collect_scene_area_inputs", "stitch_open_segments_for_space"):
            if not body or len(re.findall(rf"\b{call}\s*\(", body[0])) != 1:
                errors.append(f"[P2-AREA-PATH] {name} must use shared {call} exactly once")
    extraction = r"\bextract_cycles_from_open_segments_local(?:_with_limits)?\s*\("
    if len(re.findall(extraction, stitch)) != 1:
        errors.append("[P2-AREA-STITCH] expected one cycle extraction site in scene_ir/stitch.rs")
    if re.search(r"\bextract_cycles_from_open_segments_local\s*\(",
                 re.sub(r"\bfn\s+extract_cycles_from_open_segments_local", "", scene)):
        errors.append("[P2-AREA-STITCH] direct cycle extraction bypasses the stitch scheduler")
    for name in ("measure_search.rs", "topology.rs"):
        if re.search(r"\b(?:i_overlay|FloatOverlay|FillRule|stitch_open_segments_for_space|"
                     r"extract_cycles_from_open_segments_local(?:_with_limits)?)\b", code(source, name)):
            errors.append(f"[P2-AREA-ADAPTER] {name} must consume the scene area API")
    return errors


# Direct CAD/PDF parser crates that must stay behind the shared entry points (#1370).
SHADOW_PARSER_CRATES = frozenset({"acadrust", "hayro", "lopdf"})
SHADOW_PARSER_CRATE_PREFIXES = ("hayro-",)
# Directories that never hold a first-party crate manifest: build output, VCS, envs, caches.
_MANIFEST_SKIP_DIRS = frozenset({".git", "target", "node_modules", ".venv", "venv", "__pycache__"})
_MAIN_MANIFEST = "rust/cadpeek_rs/Cargo.toml"

# Keep exceptions bound to the existing consumers and to the exact parser crates they already
# declare, not to a package name a new crate can reuse or a whole manifest (#1370).
_ACADRUST_ONLY = frozenset({"acadrust"})
_PARSER_CONSUMERS: dict[str, frozenset[str]] = {
    # The main crate owns PDF import and the native CAD entry points.
    _MAIN_MANIFEST: frozenset({"acadrust", "hayro-interpret", "lopdf"}),
    **{
        f"rust/crates/{name}/Cargo.toml": _ACADRUST_ONLY
        for name in (
            "cad-enablers", "cad-kernel", "cad-render-assets", "cad-runtime", "cad-scene-ir",
            "cad-shx", "cad-sidecar", "cad-standards", "cad-vm",
        )
    },
    # Offline 3D evaluation harness: its own workspace, never linked into a shipped crate.
    "scripts/eval/cad3d/Cargo.toml": _ACADRUST_ONLY,
}


def _crate_key(package: str) -> str:
    # Cargo treats `-`/`_` as equivalent and registry names are case-insensitive.
    return package.replace("_", "-").lower()


def _is_shadow_parser(package: str) -> bool:
    name = _crate_key(package)
    return name in SHADOW_PARSER_CRATES or name.startswith(SHADOW_PARSER_CRATE_PREFIXES)


_INVALID_TABLE = "is not a valid dependency table"
_UNRESOLVED_INHERITED = (
    "sets `workspace = true` but the owning workspace's `[workspace.dependencies]` does not define it"
)
# `C:`, `c:foo`: drive-qualified on Windows. A leading `/` also covers `\\server\share`, `\\?\`
# and drive-root `\dir` once separators are normalized.
_WINDOWS_DRIVE = re.compile(r"^[A-Za-z]:")


def _direct_dependencies(
    manifest: dict, workspace_deps: dict
) -> Iterator[tuple[str, str | None, str]]:
    """Yield `(location, package, problem)`; `package` is None for a declaration Cargo would reject."""
    scopes: list[tuple[str, object]] = [("", manifest)]
    targets = manifest.get("target", {})
    if isinstance(targets, dict):
        scopes.extend((f"target.{cfg}.", table) for cfg, table in targets.items())
    else:
        yield "target", None, _INVALID_TABLE
    for prefix, scope in scopes:
        if not isinstance(scope, dict):
            yield prefix.rstrip("."), None, _INVALID_TABLE
            continue
        for section, deps in scope.items():
            if section.replace("_", "-") not in {"dependencies", "build-dependencies", "dev-dependencies"}:
                continue
            if not isinstance(deps, dict):
                yield f"{prefix}{section}", None, _INVALID_TABLE
                continue
            for alias, spec in deps.items():
                location = f"{prefix}{section}.{alias}"
                if isinstance(spec, dict) and spec.get("workspace") is True:
                    spec = workspace_deps.get(alias)
                    # Cargo rejects an inherited dependency the workspace does not define; reading
                    # the alias as the crate name would let a renamed parser through (#1370).
                    if not isinstance(spec, (dict, str)):
                        yield location, None, _UNRESOLVED_INHERITED
                        continue
                package = spec.get("package", alias) if isinstance(spec, dict) else alias
                yield location, package if isinstance(package, str) else None, _INVALID_TABLE


def _on_disk_workspace_root(repo_root: Path, candidate: str, roots: list[str]) -> str | None:
    """Return the scanned `[workspace]` root the file system opens for `candidate`.

    Symlinks and junctions are not walked when manifests are scanned, so a path through one is
    only accepted when it is the very file of a scanned root. Returns None when nothing exists
    at `candidate` (a case-folded spelling on a case-sensitive runner).
    """
    path = repo_root / candidate
    if not path.exists():
        parts = candidate.split("/")
        for depth in range(1, len(parts) + 1):
            prefix = repo_root.joinpath(*parts[:depth])
            if os.path.lexists(prefix) and not prefix.exists():
                raise ValueError("goes through a dangling symlink or junction")
        return None

    def same(key: str) -> bool:
        try:
            return os.path.samefile(path, repo_root / key)
        except OSError:
            return False

    matches = [key for key in roots if same(key)]
    if len(matches) != 1:
        raise ValueError(
            "opens a manifest that is not a scanned `[workspace]` root "
            "(not a workspace, or reached through a symlink, junction or skipped directory)"
        )
    return matches[0]


def _explicit_workspace_root(
    rel: str, explicit: str, manifests: dict[str, dict], repo_root: Path | None
) -> str:
    def unresolved(why: str) -> ValueError:
        return ValueError(
            f"`package.workspace = {explicit!r}` {why}; "
            "point it at the in-repo workspace root with a relative path"
        )

    posix = explicit.replace("\\", "/")
    # Reject absolute targets before normalizing: Cargo on Windows reads `C:\..\..\ws` as
    # `C:\ws`, but joined under the member `C:/../..` would fold back into the repository.
    if posix.startswith("/") or _WINDOWS_DRIVE.match(posix):
        raise unresolved("is an absolute path")
    directory = posixpath.dirname(rel)
    candidate = posixpath.normpath(posixpath.join(directory, explicit, "Cargo.toml"))
    # Manifest keys use "/" even on Windows. Prefer an existing literal POSIX
    # path, then resolve Windows separators independently of the CI runner.
    if candidate not in manifests and "\\" in explicit:
        candidate = posixpath.normpath(posixpath.join(directory, posix, "Cargo.toml"))
    # Lexical normalization keeps a leading `..` once any step leaves the repository.
    if candidate == ".." or candidate.startswith("../"):
        raise unresolved("leaves the repository")
    roots = [key for key, value in manifests.items() if isinstance(value.get("workspace"), dict)]
    if repo_root is not None:
        try:
            resolved = _on_disk_workspace_root(repo_root, candidate, roots)
        except ValueError as exc:
            raise unresolved(str(exc)) from None
        if resolved is not None:
            return resolved
    elif candidate in manifests:
        if candidate in roots:
            return candidate
        raise unresolved("is not a `[workspace]` manifest")
    # Windows and macOS file systems are case-insensitive, so Cargo accepts
    # `..\..\CadPeek_rs` there. Fall back to a case-folded match, but only to a single
    # scanned workspace root; an ambiguous fold fails closed.
    folded = [key for key in roots if key.casefold() == candidate.casefold()]
    if len(folded) == 1:
        return folded[0]
    raise unresolved("does not resolve to a `[workspace]` manifest in this repository")


def _workspace_root(rel: str, manifests: dict[str, dict], repo_root: Path | None = None) -> str:
    """Resolve the manifest `workspace = true` inherits from, the way Cargo does.

    Raises ValueError when an explicit `package.workspace` does not name a workspace root
    scanned in this repository (absolute, escaping, missing, not a `[workspace]`, or reached
    through a link that is not a scanned root), so the caller fails closed instead of reading
    inherited aliases as literal crate names. With `repo_root`, the file system decides which
    manifest the path opens (symlinks, junctions, case-insensitive volumes).
    """
    package = manifests[rel].get("package")
    explicit = package.get("workspace") if isinstance(package, dict) else None
    if explicit is not None and not isinstance(explicit, str):
        raise ValueError("`package.workspace` must be a path string")
    if isinstance(explicit, str):
        return _explicit_workspace_root(rel, explicit, manifests, repo_root)
    directory = posixpath.dirname(rel)
    while True:
        candidate = posixpath.join(directory, "Cargo.toml") if directory else "Cargo.toml"
        if isinstance(manifests.get(candidate, {}).get("workspace"), dict):
            return candidate
        if not directory:
            # Cargo would reject the inheritance; still check it against the main workspace.
            return _MAIN_MANIFEST
        directory = posixpath.dirname(directory)


def check_shadow_parser_dependencies(repo_root: Path = REPO) -> list[str]:
    """Check direct Cargo declarations without resolving the graph or running build scripts."""
    tag = "[P2-SHADOW-PARSER-FULL]"
    if sys.version_info >= (3, 11):
        import tomllib
    else:
        try:
            import tomli as tomllib
        except ModuleNotFoundError:
            return [f"{tag} run P2 with Python 3.11+ or install tomli on Python 3.10"]

    errors = []
    manifests: dict[str, dict] = {}
    # Scan the whole repository: a crate under scripts/ or tools/ links the same parsers.
    for directory, dirs, files in os.walk(repo_root):
        dirs[:] = sorted(d for d in dirs if d not in _MANIFEST_SKIP_DIRS and not d.startswith(".cache"))
        if "Cargo.toml" not in files:
            continue
        path = Path(directory) / "Cargo.toml"
        rel = path.relative_to(repo_root).as_posix()
        try:
            manifests[rel] = tomllib.loads(path.read_text(encoding="utf-8-sig"))
        except (OSError, UnicodeError, tomllib.TOMLDecodeError) as exc:
            errors.append(f"{tag} {rel}: {exc}")

    for rel, manifest in manifests.items():
        allowed = _PARSER_CONSUMERS.get(rel, frozenset())
        # A workspace entry is a shared definition, not a dependency until a member opts in.
        try:
            root = _workspace_root(rel, manifests, repo_root)
        except ValueError as exc:
            # Fail closed: an unresolvable workspace would let a renamed parser through under
            # its alias. Still scan the manifest's own (non-inherited) declarations below.
            errors.append(f"{tag} {rel}: {exc}")
            root = None
        workspace = manifests.get(root, {}).get("workspace", {}) if root is not None else {}
        workspace_deps = workspace.get("dependencies", {}) if isinstance(workspace, dict) else {}
        if not isinstance(workspace_deps, dict):
            workspace_deps = {}
        for location, package, problem in _direct_dependencies(manifest, workspace_deps):
            if package is None:
                errors.append(f"{tag} {rel} [{location}] {problem}")
                continue
            if _crate_key(package) in allowed:
                continue
            if _is_shadow_parser(package):
                errors.append(
                    f"{tag} {rel} [{location}] must not depend directly on `{package}`; "
                    "use the shared CAD/PDF entry points"
                )
    return errors


def check_p2(notices: list[str] | None = None) -> list[str]:
    errors = check_area_paths(SRC_ROOT, SCENE_IR_SRC_ROOT)
    errors.extend(check_shadow_parser_dependencies())
    kernel_toml = KERNEL_CRATE_ROOT / "Cargo.toml"
    if not kernel_toml.is_file():
        errors.append("[P2-KERNEL] rust/crates/cad-kernel/Cargo.toml does not exist")
    else:
        toml_text = kernel_toml.read_text(encoding="utf-8")
        # `regex` is forbidden too (#279): kernel unit/area parsing uses deterministic lexers.
        for forbidden in ("cad-plugin-api", "cad-enablers", "cad-standards", "cad-sidecar", "maiyulao-cad", "regex"):
            if re.search(rf"(?m)^\s*{re.escape(forbidden)}\s*=", toml_text):
                errors.append(f"[P2-KERNEL-DEP] rust/crates/cad-kernel/Cargo.toml must not depend on `{forbidden}`")
    scene_toml = SCENE_IR_CRATE_ROOT / "Cargo.toml"
    if not scene_toml.is_file():
        errors.append("[P2-SCENE-IR-CRATE] rust/crates/cad-scene-ir/Cargo.toml does not exist")
    else:
        scene_toml_text = scene_toml.read_text(encoding="utf-8")
        for forbidden in ("cad-enablers", "tiny-skia", "image", "krilla", "lopdf", "cad-render-assets", "cad-standards", "cad-sidecar", "maiyulao-cad"):
            if re.search(rf"(?m)^\s*{re.escape(forbidden)}\s*=", scene_toml_text):
                errors.append(f"[P2-SCENE-IR-DEP] rust/crates/cad-scene-ir/Cargo.toml must not depend on `{forbidden}`")
        if re.search(r'(?m)^\s*acadrust\s*=.*\b(?:render|export)\b', scene_toml_text):
            errors.append("[P2-SCENE-IR-DEP] rust/crates/cad-scene-ir/Cargo.toml must not enable acadrust render/export features")
    if re.search(r"\bpath\s*=", (JSON_PROJECTION_CRATE_ROOT / "Cargo.toml").read_text(encoding="utf-8")):
        errors.append("[P2-JSON-PROJECTION-DEP] rust/crates/cad-json-projection/Cargo.toml must not depend on any workspace crate")
    lib_lines = len((SRC_ROOT / "lib.rs").read_text(encoding="utf-8").splitlines())
    if lib_lines > 6000:
        errors.append(f"[P2-MONOLITH] rust/cadpeek_rs/src/lib.rs has {lib_lines} lines > 6000")
    scene_ir_lines = len((SCENE_IR_SRC_ROOT / "scene_ir.rs").read_text(encoding="utf-8").splitlines())
    if scene_ir_lines > 2000:
        errors.append(f"[P2-SCENE-IR-RATCHET] rust/crates/cad-scene-ir/src/scene_ir.rs has {scene_ir_lines} lines > 2000 (monotonic split ratchet)")
    insert_files = []
    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or sp.endswith("dws_importer.rs") or sp.endswith("lib_tests.rs") or p.name == "tests.rs":
            continue
        if any("EntityType::Insert(" in code for _, code in read_prod_lines(p)):
            insert_files.append(p.relative_to(REPO).as_posix())
    if len(insert_files) > 1:
        errors.append(f"[P2-INSERT] EntityType::Insert( found in {len(insert_files)} prod files (>1): {insert_files}")

    # Anti-bypass P2 parity guards: forbid hand-rolled MINSERT expansion loops, direct
    # `block_records.get(&ins.block_name)`, and hand-rolled 2D INSERT affine matrices outside cad-kernel.
    minsert_loop_re = re.compile(r"\b(?:ins|sub|sub_ins)\.(?:row_count|column_count)\b.*\.min\(")
    raw_blk_lookup_re = re.compile(r"block_records\.get\(&?(?:ins|sub|insert)\.block_name\)")
    handrolled_mat_re = re.compile(r"let\s+eff_rot\s*=\s*mir\s*\*\s*(?:ins|sub)\.rotation\s*;")
    handrolled_depth_re = re.compile(r"\bdepth\s*[><=]+\s*(?:crate::)?MAX_BLOCK_DEPTH\b")
    canonical_callers: set[str] = set()

    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or sp.endswith("lib_tests.rs") or p.name == "tests.rs":
            continue
        rel = p.relative_to(REPO).as_posix()
        prod_lines = read_prod_lines(p)
        is_expander = rel == "rust/crates/cad-kernel/src/expander.rs"
        is_block_create_validator = rel == "rust/cadpeek_rs/src/drawing/document.rs"
        for ln, code in prod_lines:
            if not is_expander:
                if "_count" in code and minsert_loop_re.search(code):
                    errors.append(f"[P2-MINSERT-LOOP] {rel}:{ln} hand-rolls clamped MINSERT loop outside expander.rs")
                if "block_records.get(" in code and raw_blk_lookup_re.search(code):
                    errors.append(f"[P2-INSERT-BLOCK-LOOKUP] {rel}:{ln} bypasses cad_kernel::resolve_insert_block")
                if "eff_rot" in code and handrolled_mat_re.search(code):
                    errors.append(f"[P2-HANDROLLED-INSERT-MAT] {rel}:{ln} hand-rolls 2D INSERT affine matrix outside cad-kernel")
                if not is_block_create_validator and "MAX_BLOCK_DEPTH" in code and handrolled_depth_re.search(code):
                    errors.append(f"[P2-BLOCK-DEPTH-GUARD] {rel}:{ln} hand-rolls block depth guard instead of cad_kernel::check_block_expand (#76)")
            if not rel.startswith("rust/crates/cad-kernel/") and "CanonicalScene" in code:
                canonical_callers.add(rel)

    if len(canonical_callers) < 2:
        errors.append(
            f"[P2-CANONICAL-LIVE] CanonicalScene must be wired in >= 2 prod modules (scene_ir + rich_ir), found {sorted(canonical_callers)}"
        )

    # Verify rich_ir and inspect_engine consume shared polygonal XClipIndex & annotative evaluator
    for rel in ("rich_ir/normalize.rs", "inspect_engine.rs"):
        p = SRC_ROOT / rel
        if p.exists():
            prod_text = "\n".join(code for _, code in read_prod_lines(p))
            if "evaluate_entity_annotative_mat2d" not in prod_text and "evaluate_entity_annotative_shift" not in prod_text:
                errors.append(f"[P2-PARITY-ANNO] {rel} must consume scene_ir::evaluate_entity_annotative_mat2d")
            if ".world_polygon_for_insert(" in prod_text:
                errors.append(f"[P2-PARITY-XCLIP] {rel} must not reuse cell (0, 0) for an array")

    # Both inspect roots enter the same hook. Verify its wiring and the per-cell transform.
    bridge = SRC_ROOT / "inspect_engine/walk_bridge.rs"
    code = "".join(line for _, line in strip_tests_and_comments(bridge.read_text(encoding="utf-8")))
    compact = "".join(code.split())
    for kind in ("ActiveLayout", "PaperSummary"):
        if f"InspectWalkHooks::new(ctx,InspectWalkRootKind::{kind}," not in compact:
            errors.append(f"[P2-PARITY-XCLIP] {kind} must use the shared inspect hooks")
    hook = compact.partition("fnresolve_xclip(")[2].partition("fnresolve_viewport(")[0]
    if "ifis_root_identity{Some(super::place_root_xclip(clip,query.cell))}" not in hook:
        errors.append("[P2-PARITY-XCLIP] both inspect roots must place the current cell")
    if "super::place_nested_xclip(clip,next_mat)" not in hook:
        errors.append("[P2-PARITY-XCLIP] nested inspect clips require the composed transform")

    for path, transforms in {
        SCENE_IR_SRC_ROOT / "scene_ir.rs": ("child_world.apply_xy",),
        SRC_ROOT / "rich_ir/normalize.rs": ("sub_mat.apply",),
        SRC_ROOT / "inspect_engine.rs": ("affine_apply(next_mat", "cell.mat4.apply_xy"),
    }.items():
        source = path.read_text(encoding="utf-8")
        rel = path.relative_to(REPO).as_posix()
        code = "".join(line for _, line in strip_tests_and_comments(source))
        compact = "".join(code.split())
        for transform in sorted(set(transforms)):
            if compact.count("clip.placed(|x,y|" + transform) < transforms.count(transform):
                errors.append(f"[P2-PARITY-XCLIP] {rel} missing per-cell XClipPoly::placed via {transform}")

    # Anti-bypass Cut 1 guards: forbid resurrection of XClipMap or duplicate PaperSpace viewport math
    xclipmap_re = re.compile(r"\bstruct\s+XClipMap\b")
    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or sp.endswith("lib_tests.rs") or p.name == "tests.rs":
            continue
        rel = p.relative_to(REPO).as_posix()
        for ln, code in read_prod_lines(p):
            if "XClipMap" in code and xclipmap_re.search(code):
                errors.append(f"[P2-NO-XCLIPMAP] {rel}:{ln} resurrects legacy XClipMap (must use scene_ir::XClipIndex)")
            if rel != "rust/crates/cad-scene-ir/src/scene_ir/viewport_anno.rs" and "vp.view_target.x + vp.view_center.x" in code:
                errors.append(f"[P2-SINGLE-VIEWPORT] {rel}:{ln} duplicates PaperSpace viewport matrix math outside scene_ir/viewport_anno.rs")

    # Anti-bypass plugin-wiring guard: all 6 core plugin capabilities must be invoked in production workspace
    prod_cadpeek_blob = "\n".join(
        "\n".join(code for _, code in read_prod_lines(p))
        for scan_root in (SRC_ROOT, DOMAINS_PLUGIN_ROOT, SCENE_IR_SRC_ROOT)
        if scan_root.is_dir()
        for p in sorted(scan_root.rglob("*.rs"))
        if p.name not in ("lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs", "cross_layer_tests.rs")
    )
    for sym in (
        "default_enabler_registry",
        "extract_underlays_and_gis",
        "merge_legacy_multiline_attribs",
        "run_smart_block_count_in_area",
        "extract_document_layer_states",
        "build_accore_invocation",
    ):
        if sym not in prod_cadpeek_blob:
            errors.append(f"[P2-PLUGINS-WIRED] production rust/cadpeek_rs/src/ does not call `{sym}`")

    # Single-source MultiLeader geometry parity guard (Phase 2.1):
    # all 4 core consumers must route through entity_geom::leader::extract_multileader.
    for p in (
        SCENE_IR_SRC_ROOT / "scene_ir.rs",
        SCENE_IR_SRC_ROOT / "geometry_core.rs",
        SRC_ROOT / "rich_ir/normalize.rs",
        DOMAINS_PLUGIN_ROOT / "arrow_attr.rs",
    ):
        if p.exists():
            prod_text = "\n".join(code for _, code in read_prod_lines(p))
            if "entity_geom::leader::extract_multileader" not in prod_text:
                errors.append(
                    f"[P2-SINGLE-MULTILEADER] {p.relative_to(REPO).as_posix()} must consume crate::entity_geom::leader::extract_multileader"
                )

    # Single-source Dimension geometry parity guard (Phase 2.2):
    # both inspect (dimensions_scale) and query (scene_ir) must share entity_geom::dimension.
    for p in (SRC_ROOT / "dimensions_scale.rs", SCENE_IR_SRC_ROOT / "scene_ir.rs"):
        if p.exists():
            prod_text = "\n".join(code for _, code in read_prod_lines(p))
            if "entity_geom::dimension::extract_dimension_geometry" not in prod_text:
                errors.append(
                    f"[P2-SINGLE-DIMENSION-GEOM] {p.relative_to(REPO).as_posix()} must consume crate::entity_geom::dimension::extract_dimension_geometry"
                )

    # Single-source Hatch structured metadata guard (Phase 2.3):
    hatch_prod = "\n".join(
        code
        for p in (SCENE_IR_SRC_ROOT / "scene_ir.rs", SCENE_IR_SRC_ROOT / "scene_ir/types.rs")
        if p.exists()
        for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
    )
    if "entity_geom::hatch::extract_hatch_geometry" not in hatch_prod:
        errors.append(
            "[P2-SINGLE-HATCH-GEOM] scene_ir must consume crate::entity_geom::hatch::extract_hatch_geometry"
        )

    # Single-source solid_mask / conic / polyline parity guards (Direction 3):
    for mod_name in ("solid_mask", "conic", "polyline"):
        needle = f"entity_geom::{mod_name}::"
        for p in (SCENE_IR_SRC_ROOT / "scene_ir.rs", SRC_ROOT / "rich_ir/normalize.rs"):
            if p.exists():
                prod_text = "\n".join(code for _, code in read_prod_lines(p))
                if needle not in prod_text:
                    errors.append(
                        f"[P2-SINGLE-ENTITY-GEOM] {p.relative_to(REPO).as_posix()} must consume crate::{needle}*"
                    )

    # Monotonic too_many_arguments ratchet (Directions 1 & 2):
    for rel in ("bin/cadpeek_rs.rs", "mcp_stdio.rs", "inspect_engine.rs"):
        p = SRC_ROOT / rel
        if p.exists():
            c = p.read_text(encoding="utf-8").count("clippy::too_many_arguments")
            if c > 0:
                errors.append(
                    f"[P2-DISPATCH-NO-TMA] {rel} has {c} #[allow(clippy::too_many_arguments)] (ratchet == 0)"
                )
    total_tma = sum(
        p.read_text(encoding="utf-8").count("clippy::too_many_arguments")
        for scan_root in (SRC_ROOT, DOMAINS_PLUGIN_ROOT)
        if scan_root.is_dir()
        for p in sorted(scan_root.rglob("*.rs"))
    )
    if total_tma > 146:
        errors.append(
            f"[P2-TMA-RATCHET] rust/cadpeek_rs/src has {total_tma} clippy::too_many_arguments > 146 (monotonic ratchet)"
        )

    # Monotonic god-function decomposition ratchets (Directions 2 & 3 + Nail 2):
    for p, fn_name, max_lines in (
        (SRC_ROOT / "inspect_engine.rs", "inspect_with_rows", 260),
        (SRC_ROOT / "rich_ir/normalize.rs", "emit_entity", 220),
        (SCENE_IR_SRC_ROOT / "scene_ir.rs", "visit_leaf_entity", 80),
    ):
        if p.exists():
            rel = p.relative_to(REPO).as_posix()
            src_lines = p.read_text(encoding="utf-8").splitlines()
            fn_re = re.compile(rf"^\s*(?:pub(?:\([^)]*\))?\s+)?fn\s+{re.escape(fn_name)}\b")
            for idx, line in enumerate(src_lines):
                if fn_re.match(line):
                    depth = 0
                    seen = False
                    end_idx = idx
                    while end_idx < len(src_lines):
                        for ch in src_lines[end_idx]:
                            if ch == "{":
                                depth += 1
                                seen = True
                            elif ch == "}":
                                depth -= 1
                        if seen and depth == 0:
                            span = end_idx - idx + 1
                            if span > max_lines:
                                errors.append(
                                    f"[P2-GOD-FN-RATCHET] {rel}::{fn_name} grew to {span} lines > {max_lines}"
                                )
                            break
                        end_idx += 1
                    break

    # Single 2D affine matrix struct across the entire workspace (Wave 4 Track 4):
    # `cad-kernel/src/mat2d.rs::KernelMat2D` is the sole struct; `scene_ir/mat2d.rs` only re-exports it.
    mat_struct_re = re.compile(r"\bstruct\s+(?:Scene|Kernel)?Mat2D\b")
    mat_defs = []
    for scan_root in (*MAIN_CRATE_SRC_ROOTS, SCENE_IR_SRC_ROOT):
        if not scan_root.is_dir():
            continue
        for p in sorted(scan_root.rglob("*.rs")):
            if p.name in ("lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs", "cross_layer_tests.rs"):
                continue
            for ln, code in read_prod_lines(p):
                if "Mat2D" in code and mat_struct_re.search(code):
                    mat_defs.append(f"{p.relative_to(REPO).as_posix()}:{ln}")
    if mat_defs:
        errors.append(
            f"[P2-SINGLE-MAT2D] workspace must not define struct SceneMat2D/Mat2D (must re-export cad_kernel::KernelMat2D), found {mat_defs}"
        )
    kernel_mat2d_path = KERNEL_CRATE_ROOT / "src/mat2d.rs"
    if not kernel_mat2d_path.exists() or not any(
        re.search(r"\bpub\s+struct\s+KernelMat2D\b", code)
        for _, code in strip_tests_and_comments(kernel_mat2d_path.read_text(encoding="utf-8"))
    ):
        errors.append("[P2-SINGLE-MAT2D] rust/crates/cad-kernel/src/mat2d.rs must define `pub struct KernelMat2D`")

    # Wave 3 + Wave 4 Track 4 permanent ratchets:
    # 1) All 3 scene/inspect/render pipelines must consume `cad_kernel::expander::SceneWalker`.
    for pipe_name, paths in (
        ("scene_ir", (SCENE_IR_SRC_ROOT / "scene_ir.rs", SCENE_IR_SRC_ROOT / "scene_ir/model_vp_cache.rs")),
        ("rich_ir", (SRC_ROOT / "rich_ir/normalize.rs",)),
        ("inspect_engine", (SRC_ROOT / "inspect_engine.rs", SRC_ROOT / "inspect_engine/walk_bridge.rs")),
    ):
        prod_blob = "\n".join(
            code
            for p in paths
            if p.exists()
            for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
        )
        if "cad_kernel::expander" not in prod_blob or "SceneWalker::new(" not in prod_blob:
            rels = ", ".join(p.relative_to(REPO).as_posix() for p in paths)
            errors.append(
                f"[P2-SCENE-WALKER-UNIFIED] {pipe_name} ({rels}) must consume cad_kernel::expander::SceneWalker"
            )

    # 2) `topology.rs` must consume normalized scene data rather than `walk_entity_dag_with_ctx`.
    topo_dag_path = SRC_ROOT / "topology.rs"
    if topo_dag_path.exists():
        topo_dag_hits = [
            ln
            for ln, code in strip_tests_and_comments(topo_dag_path.read_text(encoding="utf-8"))
            if "walk_entity_dag_with_ctx" in code
        ]
        if topo_dag_hits:
            errors.append(
                f"[P2-TOPOLOGY-NO-WALK-DAG] topology.rs must not call walk_entity_dag_with_ctx at lines {topo_dag_hits[:5]}"
            )

    # 3) `geometry_core.rs` production `EntityType::` dispatch cap (single leaf_entity_bbox_mat4):
    gc_path = SCENE_IR_SRC_ROOT / "geometry_core.rs"
    if gc_path.exists():
        gc_entity_count = sum(
            code.count("EntityType::")
            for _, code in strip_tests_and_comments(gc_path.read_text(encoding="utf-8"))
        )
        if gc_entity_count > 78:
            errors.append(
                f"[P2-GEOMETRY-CORE-ENTITY-CAP] geometry_core.rs has {gc_entity_count} production EntityType:: matches > 78"
            )

    # Typed CadError enforcement in command_dispatch (Nail 1):
    cd_path = SRC_ROOT / "command_dispatch.rs"
    if cd_path.exists():
        cd_str_res = [
            ln
            for ln, code in strip_tests_and_comments(cd_path.read_text(encoding="utf-8"))
            if re.search(r"->\s*Result<[^,]+,\s*String>", code)
        ]
        if cd_str_res:
            errors.append(
                f"[P2-TYPED-DISPATCH-ERROR] command_dispatch.rs must return Result<_, CadError>, not String at lines {cd_str_res[:5]}"
            )

    # Forbid reintroducing 7/8-element raw tuples for EntityRow / TitleBlockGridCell (Nail 1):
    raw_tuple_re = re.compile(
        r"\(String,\s*String,\s*String,\s*u16|\(usize,\s*usize,\s*usize,\s*usize,\s*f64,\s*f64,\s*String\)"
    )
    for p in main_crate_sources():
        if p.name in ("lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs", "cross_layer_tests.rs"):
            continue
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if ("(String," in code or "(usize," in code) and raw_tuple_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-NO-RAW-78-TUPLES] {p.relative_to(REPO).as_posix()} reintroduced raw 7/8-element tuple at lines {hits[:5]}"
            )

    # Global zero production .unwrap() gate across rust/cadpeek_rs/src (Nails 1-3):
    unwrap_test_only = {"lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs", "cross_layer_tests.rs"}
    for scan_root in (SRC_ROOT, DOMAINS_PLUGIN_ROOT):
      if not scan_root.is_dir():
          continue
      for p in sorted(scan_root.rglob("*.rs")):
        if p.name in unwrap_test_only:
            continue
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if ".unwrap()" in code
        ]
        if hits:
            errors.append(
                f"[P2-ZERO-PROD-UNWRAP] {p.relative_to(REPO).as_posix()} contains production .unwrap() at lines {hits[:5]}"
            )

    # Wave 1 permanent architecture ratchets (#189, #190, #192):
    # 1) Zero RulePack thread_local! implicit global state:
    tls_ban_re = re.compile(r"\b(?:ACTIVE_RULE_PACK|enter_active_rule_pack|ActiveRulePackGuard)\b")
    for p in main_crate_sources():
        if p.name in unwrap_test_only:
            continue
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if ("RULE_PACK" in code or "rule_pack" in code or "RulePackGuard" in code) and tls_ban_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-ZERO-RULEPACK-TLS] {p.relative_to(REPO).as_posix()} resurrects RulePack TLS at lines {hits[:5]}"
            )

    # 2) Single production writeback gate (only writeback/ may invoke DwgWriter/DxfWriter write_to*):
    writer_re = re.compile(r"DwgWriter::write_to|DxfWriter::new\([^)]*\)\.write_to")
    for p in main_crate_sources():
        rel = p.relative_to(REPO).as_posix()
        if p.name in unwrap_test_only or p.is_relative_to(SRC_ROOT / "writeback"):
            continue
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if "write_to" in code and writer_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-SINGLE-WRITEBACK-GATE] {rel} bypasses writeback/ transaction gate at lines {hits[:5]}"
            )

    # 3) Single-source curve/bulge/conic kernel guards:
    shallow_src = (SCENE_IR_SRC_ROOT / "scene_ir/shallow.rs").read_text(encoding="utf-8")
    if "cad_kernel::curves::shallow" not in shallow_src:
        errors.append("[P2-SINGLE-CURVE-KERNEL] scene_ir/shallow.rs must delegate to cad_kernel::curves::shallow")
    tarch_bin_prod = "\n".join(
        code for _, code in strip_tests_and_comments((DOMAINS_PLUGIN_ROOT / "tarch_binary.rs").read_text(encoding="utf-8"))
    )
    if "cad_kernel::curves::" not in tarch_bin_prod:
        errors.append("[P2-SINGLE-CURVE-KERNEL] domains/tarch_binary.rs must consume cad_kernel::curves")
    wcs_view_prod = "\n".join(
        code for _, code in strip_tests_and_comments((SCENE_IR_SRC_ROOT / "wcs_view.rs").read_text(encoding="utf-8"))
    )
    if "project_circle" not in wcs_view_prod or "0.25).tan()" in wcs_view_prod:
        errors.append("[P2-SINGLE-CURVE-KERNEL] wcs_view.rs must use project_circle without tan(sweep/4) singularity")

    # 4) Wave 2 permanent ratchets (#195, #196, #198):
    # 4a) v7_bridge.rs is physically deleted and forbidden from returning:
    v7_path = SRC_ROOT / "v7_bridge.rs"
    if v7_path.exists():
        errors.append("[P2-NO-V7-BRIDGE] rust/cadpeek_rs/src/v7_bridge.rs must not exist")
    for p in main_crate_sources():
        if p.name in unwrap_test_only:
            continue
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if "v7_bridge" in code
        ]
        if hits:
            errors.append(
                f"[P2-NO-V7-BRIDGE] {p.relative_to(REPO).as_posix()} references deleted v7_bridge at lines {hits[:5]}"
            )

    # 4b) Domains must not import i_overlay directly (must route through scene_ir::overlay_ops):
    ioverlay_re = re.compile(r"\buse\s+i_overlay\b|\bi_overlay::")
    for p in sorted(DOMAINS_PLUGIN_ROOT.rglob("*.rs")):
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if ioverlay_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-NO-DOMAIN-IOVERLAY] {p.relative_to(SRC_ROOT).as_posix()} accesses i_overlay directly at lines {hits[:5]}"
            )

    # 4c) Core topology.rs must remain 0 CJK literals in production code:
    topo_path = SRC_ROOT / "topology.rs"
    if topo_path.exists():
        cjk_re = re.compile(r"[\u4e00-\u9fff]")
        topo_cjk = [
            ln
            for ln, code in strip_tests_and_comments(topo_path.read_text(encoding="utf-8"))
            if cjk_re.search(code)
        ]
        if topo_cjk:
            errors.append(
                f"[P2-ZERO-TOPOLOGY-CJK] topology.rs reintroduced CJK literals at lines {topo_cjk[:5]}"
            )

    # 4d) elicitation_eval & native_enablers_bridge must stay strongly typed (no &Value / &mut Map scraping):
    scrape_re = re.compile(r"&\s*(?:mut\s+)?(?:serde_json::)?(?:Value|Map<)")
    for rel in ("elicitation_eval.rs", "native_enablers_bridge.rs"):
        p = SRC_ROOT / rel
        if p.exists():
            hits = [
                ln
                for ln, code in read_prod_lines(p)
                if re.search(r"\bfn\s+", code) and scrape_re.search(code)
            ]
            if hits:
                errors.append(
                    f"[P2-NO-JSON-SCRAPING-IN-EVAL] {rel} accepts raw JSON Value/Map in fn signature at lines {hits[:5]}"
                )

    # 4e) cad-kernel extracted core modules must remain live:
    kernel_src = REPO / "rust/crates/cad-kernel/src"
    for rel in (
        "geom2d.rs",
        "mat2d.rs",
        "sort_order.rs",
        "layer_table.rs",
        "entity_geom/conic.rs",
        "entity_geom/solid_mask.rs",
        "entity_geom/polyline.rs",
        "entity_geom/hatch.rs",
    ):
        if not (kernel_src / rel).exists():
            errors.append(f"[P2-KERNEL-CORE-EXTRACTED] missing extracted cad-kernel module {rel}")

    # 5) Wave 4 Track 2B permanent ratchets:
    # 5a) Built-in DomainAnalyzer implementations must return typed DomainAnalysisReport (never raw Value):
    analyze_fn_re = re.compile(r"\bfn\s+analyze\s*\([^)]*\)\s*->\s*([^\{]+)\{", re.S)
    for rel in ("titleblock.rs", "mcad.rs", "aec.rs"):
        p = DOMAINS_PLUGIN_ROOT / rel
        if not p.exists():
            continue
        prod = "\n".join(code for _, code in read_prod_lines(p))
        m = analyze_fn_re.search(prod)
        if not m:
            errors.append(f"[P2-TYPED-DOMAIN-ANALYZERS] {rel} missing DomainAnalyzer::analyze implementation")
        else:
            ret_ty = m.group(1).strip()
            if "Value" in ret_ty or "DomainAnalysisReport" not in ret_ty:
                errors.append(
                    f"[P2-TYPED-DOMAIN-ANALYZERS] {rel} fn analyze must return DomainAnalysisReport (found -> {ret_ty})"
                )

    # 5b) Production `clippy::too_many_arguments` ratchet across rust/cadpeek_rs/src/**/*.rs
    # (Wave 4 T2B baseline: 120 -> 87; target <= 12 PyO3 FFI-only across follow-up T1B/T2C).
    max_tma_budget = 87
    tma_count = 0
    for scan_root in (SRC_ROOT, DOMAINS_PLUGIN_ROOT):
      if not scan_root.is_dir():
          continue
      for p in sorted(scan_root.rglob("*.rs")):
        if p.name in unwrap_test_only:
            continue
        for _, code in read_prod_lines(p):
            if "clippy::too_many_arguments" in code:
                tma_count += 1
    if tma_count > max_tma_budget:
        errors.append(
            f"[P2-TMA-BUDGET-RATCHET] production clippy::too_many_arguments={tma_count} > {max_tma_budget}"
        )

    # 5c) Wave 4 T1A/T1B permanent ratchet: zero post-hoc `.as_object_mut(` JSON patching
    # across the 5 primary response-assembly modules (only `cad-json-projection` handles --fields/--budget-tokens).
    for rel in (
        "inspect_engine.rs",
        "command_dispatch.rs",
        "bin/cadpeek_rs.rs",
        "mcp_stdio.rs",
        "tiles.rs",
    ):
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if ".as_object_mut(" in code
        ]
        if hits:
            errors.append(
                f"[P2-ZERO-JSON-PATCHING] {rel} reintroduced post-hoc .as_object_mut( at lines {hits[:5]}"
            )

    domains_mod = DOMAINS_PLUGIN_ROOT / "mod.rs"
    if domains_mod.exists():
        dom_hits = [
            ln
            for ln, code in strip_tests_and_comments(domains_mod.read_text(encoding="utf-8"))
            if ".as_object_mut(" in code
        ]
        if dom_hits:
            errors.append(
                f"[P2-ZERO-JSON-PATCHING] domains/mod.rs reintroduced post-hoc .as_object_mut( at lines {dom_hits[:5]}"
            )

    # 5d) Wave 4 T4/T2B permanent ratchet: zero raw `[f64; 6]` affine arrays in production code
    # (only `cad-kernel/{mat2d,transform}.rs` array bridges and non-matrix `const ...: [f64; 6]` tables are allowed).
    raw_mat6_re = re.compile(r"\[f64;\s*6\]")
    const_mat6_re = re.compile(r"\bconst\s+[A-Z0-9_]+\s*:\s*\[f64;\s*6\]")
    for scan_root in (*MAIN_CRATE_SRC_ROOTS, kernel_src, SCENE_IR_SRC_ROOT):
        if not scan_root.exists():
            continue
        for p in sorted(scan_root.rglob("*.rs")):
            if p.name in unwrap_test_only or p.name in {"mat2d.rs", "transform.rs"}:
                continue
            rel_str = p.relative_to(REPO).as_posix()
            # `inspect_engine/context.rs::mat2d_to_array` is a #[cfg(test)]-gated helper
            if rel_str == "rust/cadpeek_rs/src/inspect_engine/context.rs":
                continue
            hits = [
                ln
                for ln, code in read_prod_lines(p)
                if "[f64;" in code and raw_mat6_re.search(code) and not const_mat6_re.search(code)
            ]
            if hits:
                errors.append(
                    f"[P2-NO-RAW-MAT6] {rel_str} uses raw [f64; 6] instead of KernelMat2D at lines {hits[:5]}"
                )

    # 6) Wave 5C2 permanent ratchets:
    # 6a) All 3 legacy DAG walkers and `DagWalkOpts` are physically deleted across the entire Rust workspace.
    legacy_dag_re = re.compile(
        r"\b(?:walk_entity_dag_with_ctx|walk_entity_dag_with_mat4|walk_insert_entities_rec|DagWalkOpts)\b"
    )
    rust_root = REPO / "rust"
    for dirpath, dirnames, filenames in os.walk(rust_root):
        dirnames[:] = sorted(d for d in dirnames if d != "target")
        for fname in sorted(filenames):
            if not fname.endswith(".rs"):
                continue
            p = Path(dirpath) / fname
            rel_str = p.relative_to(REPO).as_posix()
            # Strip comments only (scan both production and test code so deleted walkers never return).
            src_txt = p.read_text(encoding="utf-8")
            if (
                "walk_entity_dag" not in src_txt
                and "walk_insert_entities_rec" not in src_txt
                and "DagWalkOpts" not in src_txt
            ):
                continue
            raw_text = re.sub(
                r"/\*.*?\*/",
                lambda m: "\n" * m.group(0).count("\n"),
                src_txt,
                flags=re.S,
            )
            hits = []
            for ln, raw_line in enumerate(raw_text.splitlines(), 1):
                code_part = raw_line.split("//", 1)[0]
                if legacy_dag_re.search(code_part):
                    hits.append(ln)
            if hits:
                errors.append(
                    f"[P2-ZERO-LEGACY-DAG-WALKER] {rel_str} references deleted legacy DAG walker/DagWalkOpts at lines {hits[:5]}"
                )

    # 6b) Domain analyzers must consume `NormalizedScene` instead of raw `CadDocument` entity/block traversal
    # (allowlist: binary TianZheng custom-object decoders that inspect raw entity streams directly).
    domain_raw_doc_allowlist = {"tarch.rs", "tarch_binary.rs", "tarch_enabler.rs"}
    domain_raw_doc_re = re.compile(
        r"(?:\.entities\s*\(|\.model_space\s*\(|\.block_records\b|\.get_entity\s*\(|\bwalk_entity_dag\w*|\bSceneWalker::new\s*\()"
    )
    domains_dir = DOMAINS_PLUGIN_ROOT
    if domains_dir.is_dir():
        for p in sorted(domains_dir.rglob("*.rs")):
            if p.name in domain_raw_doc_allowlist:
                continue
            rel_str = p.relative_to(REPO).as_posix()
            hits = [
                ln
                for ln, code in read_prod_lines(p)
                if domain_raw_doc_re.search(code)
            ]
            if hits:
                errors.append(
                    f"[P2-DOMAINS-NO-RAW-CADDOC] {rel_str} bypasses NormalizedScene via raw CadDocument traversal at lines {hits[:5]}"
                )

    # 7) Workspace split Step 2 permanent ratchet (#260):
    # Lower layers (L0..L4) must NEVER reference L5 `mcp_stdio` (request cancellation & context
    # live in `cad_kernel::request_ctx`). Only L5 surface modules may reference `mcp_stdio`.
    mcp_allowed_l5 = {
        "rust/cadpeek_rs/src/lib.rs",
        "rust/cadpeek_rs/src/mcp_stdio.rs",
        "rust/cadpeek_rs/src/runtime_report.rs",
        "rust/cadpeek_rs/src/command_dispatch.rs",
        "rust/cadpeek_rs/src/pyo3_bindings.rs",
        "rust/cadpeek_rs/src/lib_tests.rs",
    }
    mcp_tok_re = re.compile(r"\bmcp_stdio\b")
    for scan_root in (SRC_ROOT, DOMAINS_PLUGIN_ROOT, REPO / "rust/crates"):
        if not scan_root.is_dir():
            continue
        for p in sorted(scan_root.rglob("*.rs")):
            rel_str = p.relative_to(REPO).as_posix()
            if (
                rel_str in mcp_allowed_l5
                or rel_str.startswith("rust/cadpeek_rs/src/mcp_stdio/")
                or rel_str.startswith("rust/cadpeek_rs/src/bin/")
                or "/tests/" in rel_str
                or "/target/" in rel_str
            ):
                continue
            hits = [
                ln
                for ln, code in read_prod_lines(p)
                if "mcp_stdio" in code and mcp_tok_re.search(code)
            ]
            if hits:
                errors.append(
                    f"[P2-ZERO-MCP-BACKEDGE] {rel_str} references L5 `mcp_stdio` from lower layer at lines {hits[:5]} (use cad_kernel::request_ctx)"
                )

    # 8) Workspace split Step 3 permanent ratchet (#260):
    # `cad-scene-ir` must stay free of upward `tiny_skia`, `crate::render`, `elicitation_eval`,
    # `rich_ir`, and `cad_protocol::` edges; `doc_loader` must stay free of `InspectOutput`.
    scene_upward_re = re.compile(r"\b(?:tiny_skia|elicitation_eval)\b|crate::render\b|crate::rich_ir\b|cad_protocol::")
    scene_files = [SCENE_IR_SRC_ROOT / "scene_ir.rs"] + sorted((SCENE_IR_SRC_ROOT / "scene_ir").rglob("*.rs"))
    for p in scene_files:
        if not p.is_file() or p.name in unwrap_test_only:
            continue
        rel_str = p.relative_to(REPO).as_posix()
        hits = [
            ln
            for ln, code in read_prod_lines(p)
            if scene_upward_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-SCENE-IR-NO-UPWARD-BACKEDGE] {rel_str} references upward tiny_skia/render/rich_ir/elicitation_eval/cad_protocol at lines {hits[:5]}"
            )
    doc_loader_path = SCENE_IR_SRC_ROOT / "doc_loader.rs"
    if doc_loader_path.exists():
        dl_hits = [
            ln
            for ln, code in read_prod_lines(doc_loader_path)
            if "InspectOutput" in code
        ]
        if dl_hits:
            errors.append(
                f"[P2-SCENE-IR-NO-UPWARD-BACKEDGE] rust/crates/cad-scene-ir/src/doc_loader.rs references InspectOutput at lines {dl_hits[:5]}"
            )

    errors.extend(check_p2_standards_ratchets(REPO, notices=notices))
    return errors


# ---------------------------------------------------------------------------
# Industrial Rust Engineering Standards Mechanical Ratchet Gates (#286)
# ---------------------------------------------------------------------------
# Every legacy allowlist below is frozen monotonically downward on `main`:
#   - New files MUST start at 0 violations.
#   - Listed legacy files may NEVER exceed their frozen ceiling.
#   - Once a tracking issue burns a file down to 0, remove it from the dict.

STANDARDS_TEST_ONLY_FILES = {"lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs", "cross_layer_tests.rs"}

BROAD_ALLOW_RE = re.compile(
    r"#!\[\s*allow\s*\([^)]*\b(?:clippy::all|warnings|unused_imports|dead_code)\b[^)]*\)\s*\]"
    r"|#\[\s*allow\s*\([^)]*\b(?:clippy::all|warnings)\b[^)]*\)\s*\]"
)
WORKSPACE_PANIC_RE = re.compile(
    r"\.unwrap\s*\(\s*\)|\.expect\s*\(|\bpanic!\s*\(|\btodo!\s*\(|\bunimplemented!\s*\("
)
ENV_VAR_RE = re.compile(r"\b(?:std::)?env::(?:var|var_os)\s*\(")
ENV_CONFIG_BOUNDARY_FILES = {
    "rust/crates/cad-runtime/src/runtime_config.rs",
}
# Platform path discovery, not configuration: only these exact variables may be read in these files.
PLATFORM_PATH_ENV_READS: dict[str, re.Pattern[str]] = {
    "rust/crates/cad-shx/src/lib.rs": re.compile(r'\b(?:std::)?env::var_os\(\s*"ProgramFiles"\s*\)'),
}
ENV_PASSTHROUGH_RE = re.compile(r"\bpub\s+fn\s+(?:var|var_os|var_result|parse_usize|parse_u64)\s*\(")
CAD_REVIEW_ENV_RE = re.compile(r"\bCAD_REVIEW_[A-Z0-9_]+\b")
SCORE_MAGIC_RE = re.compile(r"\bscore\s*\+=")
UNLAYERED_BBOX_CALL_RE = re.compile(r"\bentity_bbox_rotated_indexed\s*\(")
GLOBAL_XREF_CALL_RE = re.compile(r"\bset_allow_external_xrefs\s*\(")
SCALE_HEURISTIC_RE = re.compile(
    r"\bfn\s+infer_[a-z0-9_]*scale\s*\(|\b(?:let|const|static)\s+(?:mut\s+)?std_scales\b"
)
_FN_DEF_PREFIX_RE = re.compile(r"\bfn\s+$")
RESULT_TYPE_RE = re.compile(r"\bResult\s*(?:::\s*)?<")
# The error argument of a result type, also as a default: `type Result<T, E = String>`.
STRING_ERROR_RE = re.compile(r"(?:\w+\s*=\s*)?(?:(?:::)?(?:std|alloc)::string::)?String")
# A numeric range check such as `(0.0..=1.0).contains(&x)` matches no text.
TEXT_MATCH_RE = re.compile(
    r"(\([^()]*\.\.[^()]*\)\s*\.contains\s*\()"
    r"|\.(?:starts_with|ends_with|contains|strip_prefix|strip_suffix|split_once|rsplit_once"
    r"|find|matches|eq_ignore_ascii_case)\s*\("
)
SILENT_IO_SWALLOW_RE = re.compile(
    r"\blet\s+_\s*=\s*[^;]{0,160}(?:"
    r"\bfs::(?:write|create_dir|create_dir_all|rename|copy|set_permissions)\s*\("
    r"|\b(?:DwgWriter|DxfWriter)::"
    r"|\.(?:write_to_file|save_to_file|sync_all|sync_data|read_exact|add_entity|add_entity_to_layout|add_layout)\s*\("
    r")",
    re.S,
)

# Tracking issue #281 (closed: 0 files / 0 hits across the entire Rust workspace)
LEGACY_BROAD_ALLOW_FILES: dict[str, int] = {}

# Tracking issue #284 (closed: 0 files / 0 hits across all rust/crates/*/src/)
LEGACY_WORKSPACE_UNWRAP_FILES: dict[str, int] = {}

# Tracking issue #261 (closed: 0 production `thread_local!` blocks across the entire Rust workspace)
LEGACY_THREAD_LOCAL_FILES: dict[str, int] = {}

# Tracking issues #283 / #282 (closed: 0 files / 0 hits; crates below cad-runtime get RuntimeConfig
# values injected by the host, platform path discovery is listed in PLATFORM_PATH_ENV_READS)
LEGACY_ENV_VAR_FILES: dict[str, int] = {}

# Tracking issue #276 (closed: 0 files / 0 hits across the entire Rust workspace)
LEGACY_NAN_SORT_FILES: dict[str, int] = {}

# Tracking issue #285 (enforced: 0 files / 0 hits for silent filesystem/writeback `let _ =` swallows)
LEGACY_SILENT_IO_SWALLOW_FILES: dict[str, int] = {}

# Tracking issue #266 (32 files / 92 hits; exact count preserved across Step 3A split)
LEGACY_TMA_FILES: dict[str, int] = {
    "rust/cadpeek_rs/src/batch_frames.rs": 5,
    "rust/cadpeek_rs/src/cad_protocol.rs": 1,
    "rust/cadpeek_rs/src/dimensions_scale.rs": 1,
    "rust/plugins/domains/aec_rooms_bridges.rs": 1,
    "rust/cadpeek_rs/src/health_annotate.rs": 1,
    "rust/cadpeek_rs/src/measure_search.rs": 3,
    "rust/cadpeek_rs/src/pdf_export.rs": 3,
    "rust/cadpeek_rs/src/pyo3_bindings.rs": 7,
    "rust/cadpeek_rs/src/render.rs": 4,
    "rust/cadpeek_rs/src/rich_ir/normalize.rs": 2,
    "rust/cadpeek_rs/src/symbol_match.rs": 2,
    "rust/cadpeek_rs/src/tiles.rs": 4,
    "rust/cadpeek_rs/src/titleblock_tables.rs": 3,
    "rust/cadpeek_rs/src/topology.rs": 6,
    "rust/crates/cad-enablers/src/dynamic_blocks.rs": 1,
    "rust/crates/cad-kernel/src/canonical_scene.rs": 1,
    "rust/crates/cad-kernel/src/expander.rs": 4,
    "rust/crates/cad-scene-ir/src/fidelity_ext.rs": 1,
    "rust/crates/cad-scene-ir/src/geometry_core.rs": 5,
    "rust/crates/cad-scene-ir/src/scale_consensus.rs": 1,
    "rust/crates/cad-scene-ir/src/scale_metrics.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs": 4,
    "rust/crates/cad-scene-ir/src/scene_ir/array_page.rs": 2,
    "rust/crates/cad-scene-ir/src/scene_ir/paperspace_measure.rs": 2,
    "rust/crates/cad-scene-ir/src/scene_ir/planar_cycles.rs": 5,
    "rust/crates/cad-scene-ir/src/scene_ir/polygonize.rs": 2,
    "rust/crates/cad-scene-ir/src/scene_ir/query_engine.rs": 2,
    "rust/crates/cad-scene-ir/src/scene_ir/stitch.rs": 3,
}

# Tracking issue #263 (125 files / 790 hits; every migrated function lowers its file, never raise a number)
LEGACY_STRING_ERROR_FILES: dict[str, int] = {
    "rust/cadpeek_rs/src/batch_frames.rs": 32,
    "rust/cadpeek_rs/src/batch_frames/csv_export.rs": 4,
    "rust/cadpeek_rs/src/bin/cadpeek_rs.rs": 13,
    "rust/cadpeek_rs/src/bin/cadpeek_rs/measure_cache.rs": 1,
    "rust/cadpeek_rs/src/compiler_host/construction_ir.rs": 58,
    "rust/cadpeek_rs/src/compiler_host/doc_handle.rs": 16,
    "rust/cadpeek_rs/src/compiler_host/drawing_session.rs": 3,
    "rust/cadpeek_rs/src/compiler_host/geometry_audit.rs": 1,
    "rust/cadpeek_rs/src/compiler_host/mod.rs": 24,
    "rust/cadpeek_rs/src/compiler_host/pdf_import.rs": 6,
    "rust/cadpeek_rs/src/compiler_host/render_call.rs": 2,
    "rust/cadpeek_rs/src/compiler_host/sketch_solver.rs": 31,
    "rust/plugins/domains/aec.rs": 9,
    "rust/plugins/domains/aec_rooms.rs": 7,
    "rust/plugins/domains/arrow_attr.rs": 2,
    "rust/plugins/domains/mcad.rs": 5,
    "rust/plugins/domains/mod.rs": 1,
    "rust/cadpeek_rs/src/drawing/associative.rs": 5,
    "rust/cadpeek_rs/src/drawing/attributes.rs": 5,
    "rust/cadpeek_rs/src/drawing/batch.rs": 16,
    "rust/cadpeek_rs/src/drawing/curves.rs": 8,
    "rust/cadpeek_rs/src/drawing/dependencies.rs": 2,
    "rust/cadpeek_rs/src/drawing/derive.rs": 10,
    "rust/cadpeek_rs/src/drawing/derive/construction.rs": 5,
    "rust/cadpeek_rs/src/drawing/derive/cut.rs": 7,
    "rust/cadpeek_rs/src/drawing/derive/endpoint.rs": 3,
    "rust/cadpeek_rs/src/drawing/dim_links.rs": 5,
    "rust/cadpeek_rs/src/drawing/dim_links/chain.rs": 5,
    "rust/cadpeek_rs/src/drawing/dim_links/display.rs": 7,
    "rust/cadpeek_rs/src/drawing/dim_links/display/solid.rs": 3,
    "rust/cadpeek_rs/src/drawing/dimensions.rs": 11,
    "rust/cadpeek_rs/src/drawing/document.rs": 2,
    "rust/cadpeek_rs/src/drawing/draw_order.rs": 8,
    "rust/cadpeek_rs/src/drawing/entities.rs": 8,
    "rust/cadpeek_rs/src/drawing/erase.rs": 1,
    "rust/cadpeek_rs/src/drawing/evidence.rs": 3,
    "rust/cadpeek_rs/src/drawing/expected.rs": 2,
    "rust/cadpeek_rs/src/drawing/geometry.rs": 6,
    "rust/cadpeek_rs/src/drawing/geometry/offset.rs": 1,
    "rust/cadpeek_rs/src/drawing/geometry/spline.rs": 3,
    "rust/cadpeek_rs/src/drawing/layout_space.rs": 4,
    "rust/cadpeek_rs/src/drawing/layouts.rs": 1,
    "rust/cadpeek_rs/src/drawing/mod.rs": 5,
    "rust/cadpeek_rs/src/drawing/parameters.rs": 7,
    "rust/cadpeek_rs/src/drawing/path.rs": 5,
    "rust/cadpeek_rs/src/drawing/properties.rs": 7,
    "rust/cadpeek_rs/src/drawing/relink.rs": 8,
    "rust/cadpeek_rs/src/drawing/relink/adjust.rs": 7,
    "rust/cadpeek_rs/src/drawing/relink/curves.rs": 3,
    "rust/cadpeek_rs/src/drawing/relink/endpoints.rs": 5,
    "rust/cadpeek_rs/src/drawing/relink/frozen.rs": 1,
    "rust/cadpeek_rs/src/drawing/relink/merge.rs": 4,
    "rust/cadpeek_rs/src/drawing/relink/plane.rs": 3,
    "rust/cadpeek_rs/src/drawing/relink/rebind.rs": 3,
    "rust/cadpeek_rs/src/drawing/relink/repair.rs": 3,
    "rust/cadpeek_rs/src/drawing/session.rs": 18,
    "rust/cadpeek_rs/src/drawing/snap.rs": 6,
    "rust/cadpeek_rs/src/drawing/suggestions.rs": 2,
    "rust/cadpeek_rs/src/drawing/transaction.rs": 1,
    "rust/cadpeek_rs/src/drawing/transforms.rs": 15,
    "rust/cadpeek_rs/src/drawing/validation.rs": 1,
    "rust/cadpeek_rs/src/drawing/xref_overlay.rs": 2,
    "rust/cadpeek_rs/src/elicitation_eval.rs": 3,
    "rust/cadpeek_rs/src/inspect_engine.rs": 13,
    "rust/cadpeek_rs/src/inspect_engine/layout_analysis.rs": 1,
    "rust/cadpeek_rs/src/inspect_engine/walk_bridge.rs": 2,
    "rust/cadpeek_rs/src/lib.rs": 13,
    "rust/cadpeek_rs/src/measure_search.rs": 13,
    "rust/cadpeek_rs/src/native_enablers_bridge.rs": 1,
    "rust/cadpeek_rs/src/pdf_export.rs": 7,
    "rust/cadpeek_rs/src/pdf_export/plot.rs": 3,
    "rust/cadpeek_rs/src/pdf_export/publication.rs": 3,
    "rust/cadpeek_rs/src/project_audit.rs": 4,
    "rust/cadpeek_rs/src/pyo3_bindings.rs": 4,
    "rust/cadpeek_rs/src/render.rs": 15,
    "rust/cadpeek_rs/src/render_3d_zbuf.rs": 2,
    "rust/cadpeek_rs/src/rich_ir/explode_bridge.rs": 1,
    "rust/cadpeek_rs/src/rich_ir/mod.rs": 1,
    "rust/cadpeek_rs/src/rich_ir/normalize.rs": 3,
    "rust/cadpeek_rs/src/rich_ir/raster_vpclip.rs": 2,
    "rust/cadpeek_rs/src/sidecar_accore.rs": 1,
    "rust/cadpeek_rs/src/svg_labels.rs": 5,
    "rust/cadpeek_rs/src/tiles.rs": 11,
    "rust/cadpeek_rs/src/topology.rs": 15,
    "rust/cadpeek_rs/src/writeback/mod.rs": 2,
    "rust/crates/cad-kernel/src/format_units.rs": 1,
    "rust/crates/cad-plugin-api/src/elicitation.rs": 1,
    "rust/crates/cad-plugin-api/src/rule_pack.rs": 10,
    "rust/crates/cad-render-assets/src/ctb.rs": 3,
    "rust/crates/cad-runtime/src/cache_version.rs": 1,
    "rust/crates/cad-runtime/src/error_classify.rs": 10,
    "rust/crates/cad-runtime/src/memory_budget.rs": 1,
    "rust/crates/cad-scene-ir/src/cache_version.rs": 2,
    "rust/crates/cad-scene-ir/src/doc_loader.rs": 10,
    "rust/crates/cad-scene-ir/src/geometry_core.rs": 4,
    "rust/crates/cad-scene-ir/src/scene_ir.rs": 5,
    "rust/crates/cad-scene-ir/src/scene_ir/arc_overlap.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/cache.rs": 7,
    "rust/crates/cad-scene-ir/src/scene_ir/line_faces.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/mixed_faces.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/mixed_faces_report.rs": 2,
    "rust/crates/cad-scene-ir/src/scene_ir/paperspace_measure.rs": 5,
    "rust/crates/cad-scene-ir/src/scene_ir/planar_cycles.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/query_engine.rs": 11,
    "rust/crates/cad-scene-ir/src/scene_ir/source.rs": 18,
    "rust/crates/cad-scene-ir/src/scene_ir/spline_nodes.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/types.rs": 4,
    "rust/crates/cad-shx/src/lib.rs": 5,
    "rust/crates/cad-standards/src/dws_importer.rs": 2,
    "rust/crates/cad-vm/src/lib.rs": 3,
    "rust/crates/cad-vm/src/preflight.rs": 1,
    "rust/crates/cad-vm/src/prelude.rs": 1,
}

# Tracking issue #263 (text matches left in the classifier; the goal is <= 10 for third-party text)
ERROR_CLASSIFY_FILE = "rust/crates/cad-runtime/src/error_classify.rs"
LEGACY_ERROR_CLASSIFY_GUESSES: dict[str, int] = {ERROR_CLASSIFY_FILE: 85}

# Tracking issue #263 (36 files / 96 hits; bare `.map_err(|e| e.to_string())` erases typed error codes)
MAP_ERR_TO_STRING_RE = re.compile(
    r"\.map_err\s*\(\s*\|\s*([A-Za-z_][A-Za-z0-9_]*)\s*\|\s*\1\.to_string\(\s*\)\s*\)"
)
LEGACY_MAP_ERR_TO_STRING_FILES: dict[str, int] = {
    "rust/cadpeek_rs/src/batch_frames.rs": 2,
    "rust/cadpeek_rs/src/compiler_host/doc_handle.rs": 4,
    "rust/cadpeek_rs/src/compiler_host/drawing_session.rs": 1,
    "rust/cadpeek_rs/src/compiler_host/mod.rs": 17,
    "rust/cadpeek_rs/src/compiler_host/pdf_import.rs": 3,
    "rust/cadpeek_rs/src/compiler_host/render_call.rs": 1,
    "rust/cadpeek_rs/src/drawing/associative.rs": 2,
    "rust/cadpeek_rs/src/drawing/batch.rs": 1,
    "rust/cadpeek_rs/src/drawing/batch/dispatch.rs": 1,
    "rust/cadpeek_rs/src/drawing/derive.rs": 2,
    "rust/cadpeek_rs/src/drawing/dim_links/display/solid.rs": 2,
    "rust/cadpeek_rs/src/drawing/dimensions.rs": 1,
    "rust/cadpeek_rs/src/drawing/draw_order.rs": 1,
    "rust/cadpeek_rs/src/drawing/entities.rs": 2,
    "rust/cadpeek_rs/src/drawing/layouts.rs": 3,
    "rust/cadpeek_rs/src/drawing/mod.rs": 1,
    "rust/cadpeek_rs/src/drawing/parameters.rs": 4,
    "rust/cadpeek_rs/src/drawing/properties.rs": 1,
    "rust/cadpeek_rs/src/drawing/relink.rs": 3,
    "rust/cadpeek_rs/src/drawing/relink/adjust.rs": 5,
    "rust/cadpeek_rs/src/drawing/relink/merge.rs": 1,
    "rust/cadpeek_rs/src/drawing/relink/rebind.rs": 4,
    "rust/cadpeek_rs/src/drawing/relink/repair.rs": 5,
    "rust/cadpeek_rs/src/drawing/session.rs": 2,
    "rust/cadpeek_rs/src/drawing/snap.rs": 3,
    "rust/cadpeek_rs/src/drawing/transforms.rs": 1,
    "rust/cadpeek_rs/src/inspect_engine/walk_bridge.rs": 2,
    "rust/cadpeek_rs/src/measure_search.rs": 1,
    "rust/cadpeek_rs/src/pdf_export/publication.rs": 3,
    "rust/cadpeek_rs/src/pyo3_bindings.rs": 7,
    "rust/cadpeek_rs/src/render.rs": 1,
    "rust/crates/cad-render-assets/src/ctb.rs": 3,
    "rust/crates/cad-scene-ir/src/scene_ir.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/paperspace_measure.rs": 1,
    "rust/crates/cad-scene-ir/src/scene_ir/query_engine.rs": 1,
    "rust/crates/cad-standards/src/dws_importer.rs": 1,
}

# Tracking issue #278 (closed: 0 files / 0 hits across the entire Rust workspace)
LEGACY_SCORE_MAGIC_FILES: dict[str, int] = {}

LEGACY_UNLAYERED_BBOX_FILES: dict[str, int] = {
    "rust/cadpeek_rs/src/inspect_engine/entity_extract.rs": 1,
    "rust/cadpeek_rs/src/inspect_engine/table_extract.rs": 1,
    "rust/cadpeek_rs/src/rich_ir/normalize.rs": 1,
    "rust/crates/cad-scene-ir/src/geometry_core.rs": 1,
}

LEGACY_GLOBAL_XREF_FILES: dict[str, int] = {}

LEGACY_SCALE_HEURISTIC_FILES: dict[str, int] = {
    "rust/cadpeek_rs/src/batch_frames.rs": 1,
}

# Tracking issue #266 (166 legacy production functions > 150 lines; new fns <= 150, legacy growth <= +10)
LEGACY_LONG_FN_LINES: dict[tuple[str, str], int] = {
    ("rust/cadpeek_rs/src/advanced_tables.rs", "detect_diagonal_header_from_segments"): 160,
    ("rust/cadpeek_rs/src/advanced_tables.rs", "parse_emf_bytes"): 274,
    ("rust/cadpeek_rs/src/advanced_tables.rs", "parse_wmf_bytes"): 281,
    ("rust/cadpeek_rs/src/batch_frames.rs", "backfill_corner_drawing_nos_from_tables"): 203,
    ("rust/cadpeek_rs/src/batch_frames.rs", "block_looks_like_border"): 154,
    ("rust/cadpeek_rs/src/batch_frames.rs", "catalog_impl"): 211,
    ("rust/cadpeek_rs/src/batch_frames.rs", "collect_raw_frame_candidates"): 343,
    ("rust/cadpeek_rs/src/batch_frames.rs", "detect_frames_from_loaded"): 600,
    ("rust/cadpeek_rs/src/batch_frames.rs", "process_single_catalog_file"): 188,
    ("rust/cadpeek_rs/src/batch_frames.rs", "search_catalog_paged_rs"): 246,
    ("rust/cadpeek_rs/src/batch_frames.rs", "search_dir_or_catalog_paged_rs"): 285,
    ("rust/cadpeek_rs/src/batch_frames.rs", "tiled_multi_sheet_container_members"): 244,
    ("rust/cadpeek_rs/src/bin/cadpeek_rs.rs", "run"): 3074,
    ("rust/cadpeek_rs/src/cad_protocol.rs", "extract_native_table_title_block_with_aliases"): 180,
    ("rust/cadpeek_rs/src/cad_protocol.rs", "extract_protocol_title_block"): 541,
    ("rust/cadpeek_rs/src/cad_protocol.rs", "extract_pslg_title_block_with_aliases"): 1427,
    ("rust/cadpeek_rs/src/cad_protocol.rs", "parse_scale_bnf"): 155,
    ("rust/cadpeek_rs/src/dim_audit.rs", "audit_dim_chains"): 300,
    ("rust/cadpeek_rs/src/dimensions_scale.rs", "detect_dominant_text_angle_with_samples"): 243,
    ("rust/plugins/domains/aec.rs", "cross_check_schedule_with_context"): 222,
    ("rust/plugins/domains/aec.rs", "overlay_check_rs_with_pack"): 165,
    ("rust/plugins/domains/aec_rooms.rs", "extract_rooms_on_layers_with_budget"): 2701,
    ("rust/plugins/domains/arrow_attr.rs", "extract_arrow_attributions_from_scene"): 847,
    ("rust/plugins/domains/mcad.rs", "collect_mcad_space_from_scene"): 447,
    ("rust/plugins/domains/mcad.rs", "extract_pmi_from_scene_with_harvester"): 710,
    ("rust/plugins/domains/mod.rs", "compute_audit_domain_payload"): 445,
    ("rust/plugins/domains/project_consistency.rs", "check_with_coverage"): 232,
    ("rust/plugins/domains/room_reconcile.rs", "reconcile_rooms_with_pack"): 476,
    ("rust/plugins/domains/titleblock.rs", "classify_attrib_slot_lexicon"): 238,
    ("rust/cadpeek_rs/src/drawing/derive.rs", "apply"): 382,
    ("rust/cadpeek_rs/src/drawing/dimensions.rs", "dimension"): 182,
    ("rust/cadpeek_rs/src/drawing/entities.rs", "add_item"): 373,
    ("rust/cadpeek_rs/src/drawing/suggestions.rs", "match_geometry"): 173,
    ("rust/cadpeek_rs/src/elicitation_eval.rs", "build_scene_summary_from_scene"): 212,
    ("rust/cadpeek_rs/src/elicitation_eval.rs", "collect_scene_summary_state"): 158,
    ("rust/cadpeek_rs/src/health_annotate.rs", "annotate_review_dxf_typed"): 295,
    ("rust/cadpeek_rs/src/health_annotate.rs", "evaluate_health_inputs"): 228,
    ("rust/cadpeek_rs/src/health_annotate.rs", "health_for_scope_with_precomputed"): 226,
    ("rust/cadpeek_rs/src/inspect_engine.rs", "extract_callout_clusters_from_parts"): 260,
    ("rust/cadpeek_rs/src/inspect_engine.rs", "inspect_with_rows_inner"): 227,
    ("rust/cadpeek_rs/src/inspect_engine/diagnostics.rs", "collect_inspect_diagnostics"): 296,
    ("rust/cadpeek_rs/src/inspect_engine/layout_analysis.rs", "analyze_layout_semantics"): 267,
    ("rust/cadpeek_rs/src/inspect_engine/table_extract.rs", "extract_table_entity"): 310,
    ("rust/cadpeek_rs/src/inspect_engine/walk_bridge.rs", "on_entity"): 176,
    ("rust/cadpeek_rs/src/mcp_stdio.rs", "read_next_mcp_message_ex"): 221,
    ("rust/cadpeek_rs/src/measure_search.rs", "search_inspect_output_with_opts"): 341,
    ("rust/cadpeek_rs/src/measure_search.rs", "stats_impl_with_opts"): 429,
    ("rust/cadpeek_rs/src/pdf_export.rs", "emit_all"): 412,
    ("rust/cadpeek_rs/src/pdf_export.rs", "render_prepared_into_pdf_doc"): 175,
    ("rust/cadpeek_rs/src/render.rs", "draw_text_styled_u"): 303,
    ("rust/cadpeek_rs/src/render.rs", "emit_primitive"): 217,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "collect_prepared_xref_insert_boxes"): 203,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "emit_dimension_or_table"): 226,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "emit_hatch_entity"): 246,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "emit_linear_or_polyline"): 192,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "emit_misc_or_proxy"): 287,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "emit_ole2frame_fallback"): 309,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "emit_tolerance_entity"): 332,
    ("rust/cadpeek_rs/src/rich_ir/normalize.rs", "normalize_layout"): 465,
    ("rust/cadpeek_rs/src/svg_labels.rs", "emit_all"): 237,
    ("rust/cadpeek_rs/src/svg_labels.rs", "export_labels_from_scene_opts"): 249,
    ("rust/cadpeek_rs/src/symbol_takeoff.rs", "extract_exploded_symbols_from_scene"): 298,
    ("rust/cadpeek_rs/src/tiles.rs", "build_leaflet_html"): 218,
    ("rust/cadpeek_rs/src/tiles.rs", "export_ir_to_geojson"): 337,
    ("rust/cadpeek_rs/src/tiles.rs", "generate_tiles_with_opts_and_layers_rs"): 687,
    ("rust/cadpeek_rs/src/tiles.rs", "parse_crs_from_definition"): 224,
    ("rust/cadpeek_rs/src/tiles.rs", "scan_dxf_geodata_reader"): 182,
    ("rust/cadpeek_rs/src/titleblock_tables.rs", "build_from_ortho"): 689,
    ("rust/cadpeek_rs/src/titleblock_tables.rs", "extract_design_notes_rs"): 343,
    ("rust/cadpeek_rs/src/titleblock_tables.rs", "extract_grid_tables_rs"): 1274,
    ("rust/cadpeek_rs/src/titleblock_tables.rs", "extract_title_block_rs_with_aliases"): 491,
    ("rust/cadpeek_rs/src/topology.rs", "diff_geom_within_tol"): 220,
    ("rust/cadpeek_rs/src/topology.rs", "diff_impl_opts_with_theme"): 571,
    ("rust/cadpeek_rs/src/topology.rs", "estimate_diff_alignment_ransac"): 186,
    ("rust/cadpeek_rs/src/topology.rs", "extract_diff_entities_aligned"): 372,
    ("rust/cadpeek_rs/src/topology.rs", "hash_entity_local_content"): 232,
    ("rust/cadpeek_rs/src/writeback/conservation.rs", "same_payload"): 264,
    ("rust/cadpeek_rs/src/writeback/fidelity.rs", "writeback_fidelity_report"): 307,
    ("rust/crates/cad-enablers/src/enablers_impl.rs", "decode_document_custom_entities_with_registry"): 405,
    ("rust/crates/cad-enablers/src/enablers_impl.rs", "extract_proxy_primitives_from_acgi"): 186,
    ("rust/crates/cad-enablers/src/native_engines.rs", "extract_underlays_and_gis"): 180,
    ("rust/crates/cad-enablers/src/vertical_classes.rs", "inspect_vertical_classes"): 421,
    ("rust/crates/cad-kernel/src/entity_geom/leader.rs", "extract_multileader_with_decoder"): 223,
    ("rust/crates/cad-kernel/src/expander.rs", "visit_entity_rec"): 158,
    ("rust/crates/cad-kernel/src/expander.rs", "visit_insert_rec"): 320,
    ("rust/crates/cad-kernel/src/format_units.rs", "detect_declared_unit_vote_from_texts"): 232,
    ("rust/crates/cad-plugin-api/src/elicitation.rs", "collect_scene_ambiguities_into"): 985,
    ("rust/crates/cad-runtime/src/block_defs.rs", "collect_block_def_postorder"): 234,
    ("rust/crates/cad-scene-ir/src/doc_loader.rs", "load_cad_doc_typed"): 258,
    ("rust/crates/cad-scene-ir/src/doc_loader.rs", "reconcile_block_record_owners"): 215,
    ("rust/crates/cad-scene-ir/src/doc_loader.rs", "scan_dxf_preflight"): 291,
    ("rust/crates/cad-scene-ir/src/fidelity_ext.rs", "extract_proxy_fallback_with_ctx"): 192,
    ("rust/crates/cad-scene-ir/src/fidelity_ext.rs", "parse_acgi_proxy_stream_with_ctx"): 240,
    ("rust/crates/cad-scene-ir/src/geometry_core.rs", "compute_smart_bbox_with_stats_and_kinds"): 328,
    ("rust/crates/cad-scene-ir/src/geometry_core.rs", "exact_insert_bbox_mat4_with_clips"): 216,
    ("rust/crates/cad-scene-ir/src/scale_consensus.rs", "detect_graphic_scale_bar"): 159,
    ("rust/crates/cad-scene-ir/src/scale_consensus.rs", "resolve_m_per_cad_with_scene_evidence"): 224,
    ("rust/crates/cad-scene-ir/src/scale_metrics.rs", "resolve_m_per_cad_with_vote"): 474,
    ("rust/crates/cad-scene-ir/src/scene_ir.rs", "build_scene_with_diagnostics"): 622,
    ("rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs", "collect_scene_area_inputs"): 236,
    ("rust/crates/cad-scene-ir/src/scene_ir/curve_nodes.rs", "recover_lenses"): 238,
    ("rust/crates/cad-scene-ir/src/scene_ir/mixed_faces.rs", "partition_in"): 217,
    ("rust/crates/cad-scene-ir/src/scene_ir/mixed_faces.rs", "solve_intersections"): 215,
    ("rust/crates/cad-scene-ir/src/scene_ir/model_vp_cache.rs", "conservative_leaf_bounds"): 255,
    ("rust/crates/cad-scene-ir/src/scene_ir/model_vp_cache.rs", "transform_scene_entity_similarity"): 196,
    ("rust/crates/cad-scene-ir/src/scene_ir/paperspace_measure.rs", "paperspace_measure_with_opts"): 510,
    ("rust/crates/cad-scene-ir/src/scene_ir/paperspace_measure.rs", "prepare_model_region_contours"): 186,
    ("rust/crates/cad-scene-ir/src/scene_ir/planar_cycles.rs", "extract_cycles_from_open_segments_local_with_limits"): 743,
    ("rust/crates/cad-scene-ir/src/scene_ir/planar_cycles.rs", "node_open_segments_local_with_limits"): 355,
    ("rust/crates/cad-scene-ir/src/scene_ir/planar_cycles.rs", "snap_open_segments_with_tol_local"): 256,
    ("rust/crates/cad-scene-ir/src/scene_ir/query_engine.rs", "entity_page"): 183,
    ("rust/crates/cad-scene-ir/src/scene_ir/spline_nodes/lenses.rs", "partition"): 227,
    ("rust/crates/cad-scene-ir/src/scene_ir/spline_nodes/line_contacts.rs", "line_contacts"): 528,
    ("rust/crates/cad-scene-ir/src/scene_ir/spline_nodes/line_contacts.rs", "prepare"): 177,
    ("rust/crates/cad-scene-ir/src/scene_ir/stitch.rs", "stitch_with_budget"): 453,
    ("rust/crates/cad-scene-ir/src/text_stitch.rs", "collect_stitched_with"): 224,
    ("rust/crates/cad-sidecar/src/accore_bridge.rs", "build_accore_invocation"): 185,
    ("rust/crates/cad-sidecar/src/stroke_ocr.rs", "detect_exploded_stroke_text"): 292,
    ("rust/crates/cad-standards/src/dws_importer.rs", "check_document_against_standards_with_metrics"): 342,
    ("rust/crates/cad-standards/src/dws_importer.rs", "evaluate_single_compliance_rule"): 183,
    ("rust/crates/cad-standards/src/las_layer_state.rs", "parse_las_str"): 158,
    # Frozen baseline for vendored pure-Rust JS/TS bytecode VM dispatchers (`cad-vm`, #244):
    ("rust/crates/cad-vm/src/compiler.rs", "compile_inner"): 965,
    ("rust/crates/cad-vm/src/compiler_classes.rs", "lower_class_named"): 369,
    ("rust/crates/cad-vm/src/js_classes.rs", "class_builtin"): 188,
    ("rust/crates/cad-vm/src/js_descriptors.rs", "define_own"): 174,
    ("rust/crates/cad-vm/src/js_descriptors.rs", "descriptor_builtin"): 350,
    ("rust/crates/cad-vm/src/js_methods.rs", "builtin"): 331,
    ("rust/crates/cad-vm/src/js_prototypes.rs", "initialize_intrinsics"): 272,
    ("rust/crates/cad-vm/src/parts/compiler_impl_1.inc.rs", "compile_function"): 174,
    ("rust/crates/cad-vm/src/parts/compiler_impl_1.inc.rs", "expr"): 157,
    ("rust/crates/cad-vm/src/parts/compiler_impl_2.inc.rs", "lower_inner"): 683,
    ("rust/crates/cad-vm/src/parts/compiler_impl_2.inc.rs", "stmt"): 336,
    ("rust/crates/cad-vm/src/parts/js_methods_string_array.inc.rs", "array_method"): 254,
    ("rust/crates/cad-vm/src/parts/js_methods_string_array.inc.rs", "string_method"): 200,
    ("rust/crates/cad-vm/src/parts/runtime_impl_2.inc.rs", "invoke_receiver_mode"): 337,
    ("rust/crates/cad-vm/src/parts/runtime_impl_5.inc.rs", "run_until_suspended"): 1066,
    ("rust/crates/cad-vm/src/vm_eval.rs", "eval"): 168,
}


def _iter_prod_rust_files(
    repo_root: Path,
    *,
    include_main: bool = True,
    include_crates: bool = True,
    include_layer_probe: bool = False,
) -> list[tuple[Path, str]]:
    roots: list[Path] = []
    main_src = repo_root / "rust/cadpeek_rs/src"
    if include_main and main_src.is_dir():
        roots.append(main_src)
    plugins_domains = repo_root / "rust/plugins/domains"
    if include_main and plugins_domains.is_dir():
        roots.append(plugins_domains)
    crates_dir = repo_root / "rust/crates"
    if include_crates and crates_dir.is_dir():
        for d in sorted(crates_dir.iterdir()):
            if d.is_dir() and not d.name.startswith("geo-compat") and (d / "src").is_dir():
                roots.append(d / "src")
    files: list[tuple[Path, str]] = []
    for root in roots:
        for p in sorted(root.rglob("*.rs")):
            rel = p.relative_to(repo_root).as_posix()
            if "/tests/" in rel or "/target/" in rel:
                continue
            if p.name in STANDARDS_TEST_ONLY_FILES and not (include_layer_probe and p.name == "layer_probe.rs"):
                continue
            files.append((p, rel))
    return files


def _check_per_file_ratchet(
    gate_id: str,
    issue_ref: str,
    description: str,
    counts: dict[str, int],
    legacy_allowlist: dict[str, int],
    notices: list[str] | None = None,
) -> list[str]:
    errors: list[str] = []
    for rel, count in sorted(counts.items()):
        limit = legacy_allowlist.get(rel, 0)
        if count > limit:
            errors.append(
                f"[{gate_id}] {rel} has {count} > {limit} {description} (ratchet locked; see {issue_ref})"
            )
    if notices is not None:
        for rel, limit in sorted(legacy_allowlist.items()):
            cur = counts.get(rel, 0)
            if cur == 0 and limit > 0:
                notices.append(
                    f"[RATCHET-CLEANUP] [{gate_id}] {rel} is now 0 (was {limit}); remove from allowlist ({issue_ref})"
                )
            elif cur < limit:
                notices.append(
                    f"[RATCHET-CLEANUP] [{gate_id}] {rel} is now {cur} (was {limit}); lower the allowlist ({issue_ref})"
                )
    return errors


def check_no_broad_allow(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_BROAD_ALLOW_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root, include_layer_probe=True):
        blob = read_prod_blob(p)
        if "allow" not in blob:
            continue
        c = len(BROAD_ALLOW_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-BROAD-ALLOW",
        "#281",
        "broad allow attributes (#![allow(clippy::all|warnings|unused_imports|dead_code)] / #[allow(clippy::all|warnings)])",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_workspace_zero_unwrap(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_WORKSPACE_UNWRAP_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root, include_main=False, include_crates=True):
        blob = read_prod_blob(p)
        if (
            "unwrap" not in blob
            and "expect" not in blob
            and "panic!" not in blob
            and "todo!" not in blob
            and "unimplemented!" not in blob
        ):
            continue
        c = len(WORKSPACE_PANIC_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-WORKSPACE-ZERO-UNWRAP",
        "#284",
        "production unwrap/expect/panic!/todo!/unimplemented! calls in rust/crates/",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_no_new_thread_local(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_THREAD_LOCAL_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if "thread_local!" not in blob:
            continue
        c = blob.count("thread_local!")
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NEW-THREAD-LOCAL",
        "#261",
        "production thread_local! declarations",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_centralized_env_config(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_ENV_VAR_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    errors: list[str] = []
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if rel in ENV_CONFIG_BOUNDARY_FILES:
            if ENV_PASSTHROUGH_RE.search(blob):
                errors.append(
                    f"[P2-CENTRALIZED-ENV-CONFIG] {rel} exposes an arbitrary string-key env pass-through fn (must use strongly-typed RuntimeConfig fields; #283)"
                )
            continue
        if "env::var" not in blob:
            continue
        platform_read = PLATFORM_PATH_ENV_READS.get(rel)
        if platform_read:
            blob = platform_read.sub("", blob)
        c = len(ENV_VAR_RE.findall(blob))
        if c:
            counts[rel] = c
    errors.extend(
        _check_per_file_ratchet(
            "P2-CENTRALIZED-ENV-CONFIG",
            "#283",
            "scattered env::var/var_os reads",
            counts,
            legacy_allowlist,
            notices=notices,
        )
    )
    return errors


def check_no_prod_cad_review_env(repo_root: Path = REPO) -> list[str]:
    """Forbid `CAD_REVIEW_*` offline probe env vars in non-test production Rust code (#282)."""
    errors: list[str] = []
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if "CAD_REVIEW_" not in blob:
            continue
        hits = sorted(set(CAD_REVIEW_ENV_RE.findall(blob)))
        if hits:
            errors.append(
                f"[P2-NO-PROD-CAD-REVIEW-ENV] {rel} references offline review env vars {hits} in production code (#282)"
            )
    return errors


def check_no_silent_io_swallow(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_SILENT_IO_SWALLOW_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if "let _" not in blob:
            continue
        c = len(SILENT_IO_SWALLOW_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-SILENT-IO-SWALLOW",
        "#285",
        "silent `let _ =` filesystem/writeback Result swallows (propagate via `?` or handle explicitly)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_no_nan_unsafe_sort(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_NAN_SORT_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        lines, blob = _read_prod_entry(p)
        if "partial_cmp(" not in blob:
            continue
        c = 0
        for i, (_, code) in enumerate(lines):
            if "partial_cmp(" in code:
                window = " ".join(x[1] for x in lines[i : i + 3])
                if "unwrap_or" in window:
                    c += 1
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NAN-UNSAFE-SORT",
        "#276",
        "NaN-unsafe partial_cmp().unwrap_or(...) calls (use f64::total_cmp)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_no_new_too_many_args(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_TMA_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if "clippy::too_many_arguments" not in blob:
            continue
        c = blob.count("clippy::too_many_arguments")
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NEW-TOO-MANY-ARGS",
        "#266",
        "#[allow(clippy::too_many_arguments)] attributes (use typed *Opts/*Request structs)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def scan_long_prod_fns(
    prod_lines: list[tuple[int, str]],
    threshold: int = 150,
    *,
    joined: str | None = None,
) -> list[tuple[str, int, int]]:
    """Brace-balanced scanner returning `(fn_name, start_lineno, line_span)` for prod fns > threshold."""
    if not prod_lines:
        return []
    if joined is None:
        joined = "\n".join(code for _, code in prod_lines)
    stripped = (
        _RUST_LIT_RE.sub(lambda m: "\n" * m.group(0).count("\n"), joined)
        if ('"' in joined or "'" in joined)
        else joined
    )
    clean_lines = stripped.split("\n")
    results: list[tuple[str, int, int]] = []
    depth = 0
    pending: tuple[str, int, int] | None = None
    active: list[tuple[str, int, int]] = []
    for (ln, _), clean in zip(prod_lines, clean_lines):
        if pending is None and "fn " in clean:
            m = _FN_DECL_RE.match(clean)
            if m:
                pending = (m.group(1), ln, depth)
        has_open = "{" in clean
        has_close = "}" in clean
        if not has_open and not has_close and (pending is None or ";" not in clean):
            continue
        if pending is None:
            o = clean.count("{") if has_open else 0
            c = clean.count("}") if has_close else 0
            if not active or (depth - c > active[-1][2]):
                depth = max(0, depth + o - c)
                continue
        for ch in clean:
            if ch == "{":
                if pending is not None and depth == pending[2]:
                    active.append((pending[0], pending[1], depth))
                    pending = None
                depth += 1
            elif ch == "}":
                depth = max(0, depth - 1)
                while active and depth == active[-1][2]:
                    fn_name, start_ln, _ = active.pop()
                    span = ln - start_ln + 1
                    if span > threshold:
                        results.append((fn_name, start_ln, span))
            elif ch == ";" and pending is not None and depth == pending[2]:
                pending = None
    return results


def check_max_new_fn_lines(
    repo_root: Path = REPO,
    legacy_allowlist: dict[tuple[str, str], int] = LEGACY_LONG_FN_LINES,
    *,
    max_lines: int = 150,
    growth_slack: int = 10,
    notices: list[str] | None = None,
) -> list[str]:
    errors: list[str] = []
    seen_keys: set[tuple[str, str]] = set()
    for p, rel in _iter_prod_rust_files(repo_root):
        prod, blob = _read_prod_entry(p)
        if len(prod) <= max_lines:
            continue
        for fn_name, start_ln, span in scan_long_prod_fns(prod, threshold=max_lines, joined=blob):
            key = (rel, fn_name)
            seen_keys.add(key)
            baseline = legacy_allowlist.get(key)
            if baseline is None:
                errors.append(
                    f"[P2-MAX-NEW-FN-LINES] {rel}:{start_ln} fn `{fn_name}` is {span} lines > {max_lines} (new prod fn cap; #266)"
                )
            elif span > baseline + growth_slack:
                errors.append(
                    f"[P2-MAX-NEW-FN-LINES] {rel}:{start_ln} legacy fn `{fn_name}` grew to {span} lines > {baseline + growth_slack} (frozen baseline {baseline} + {growth_slack}; #266)"
                )
    if notices is not None:
        for key in sorted(legacy_allowlist):
            if key not in seen_keys:
                notices.append(
                    f"[RATCHET-CLEANUP] [P2-MAX-NEW-FN-LINES] {key[0]}::{key[1]} is now <= {max_lines} lines; remove from allowlist (#266)"
                )
    return errors


def count_string_errors(blob: str) -> int:
    """Count the `Result<_, String>` types in production code, whatever the success type nests.

    An alias `type R<T> = Result<T, String>` counts once, at its definition.
    """
    blob = _RUST_LIT_RE.sub('""', blob)
    count = 0
    for m in RESULT_TYPE_RE.finditer(blob):
        depth, last_arg = 0, m.end()
        for i in range(m.end(), len(blob)):
            c = blob[i]
            if c in "<([":
                depth += 1
            elif c == "," and depth == 0:
                if blob[i + 1 :].lstrip()[:1] == ">":
                    continue
                last_arg = i + 1
            elif c in ">)]" and blob[i - 1 : i + 1] != "->":
                if depth == 0:
                    error = blob[last_arg:i].strip(" \t\r\n,")
                    count += last_arg > m.end() and STRING_ERROR_RE.fullmatch(error) is not None
                    break
                depth -= 1
    return count


def check_string_error_budget(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_STRING_ERROR_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        c = count_string_errors(blob) if "Result" in blob else 0
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-STRING-ERROR-BUDGET-RATCHET",
        "#263",
        "`Result<_, String>` types (return a typed error such as `CadError`)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def _map_err_module_root(rel: str, allowlist_roots: set[str]) -> str:
    """Group Rust submodule splits (`foo.rs` -> `foo/sub.rs`) under the same ratchet key."""
    if not rel.endswith(".rs"):
        return rel
    stem = rel[:-3].removesuffix("/mod")
    if stem in allowlist_roots:
        return stem
    parent = rel.rsplit("/", 1)[0] if "/" in rel else ""
    while parent:
        if parent in allowlist_roots:
            return parent
        parent = parent.rsplit("/", 1)[0] if "/" in parent else ""
    return rel


def check_no_new_map_err_to_string(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_MAP_ERR_TO_STRING_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if ".map_err" not in blob or ".to_string(" not in blob:
            continue
        c = len(MAP_ERR_TO_STRING_RE.findall(blob))
        if c:
            counts[rel] = c
    allowlist_roots: set[str] = set()
    for rel in legacy_allowlist:
        if rel.endswith(".rs"):
            stem = rel[:-3].removesuffix("/mod")
            allowlist_roots.add(stem)
    module_counts: dict[str, int] = {}
    for rel, c in counts.items():
        key = _map_err_module_root(rel, allowlist_roots)
        module_counts[key] = module_counts.get(key, 0) + c
    module_limits: dict[str, int] = {}
    for rel, limit in legacy_allowlist.items():
        key = _map_err_module_root(rel, allowlist_roots)
        module_limits[key] = module_limits.get(key, 0) + limit
    errors = _check_per_file_ratchet(
        "P2-MAP-ERR-STRING-ERASURE-RATCHET",
        "#263",
        "bare `.map_err(|e| e.to_string())` error-code erasures (preserve typed `CadError`)",
        module_counts,
        module_limits,
        notices=notices,
    )
    total_cur = sum(counts.values())
    total_cap = sum(legacy_allowlist.values())
    if total_cur > total_cap:
        errors.append(
            f"[P2-MAP-ERR-STRING-ERASURE-RATCHET] total {total_cur} > {total_cap} across repo (#263)"
        )
    return errors


# Lock overlay builders to OGC hole extraction (#1230/#1235); overlay_ops.rs is frozen at 0.
OVERLAY_DEFAULT_RE = re.compile(
    r"FloatOverlay(?:::<[^>]*>)?::new_empty\s*\(\s*(?:i_overlay::float::overlay::)?"
    r"(?:OverlayOptions::default\(\)|Default::default\(\))"
)
LEGACY_OVERLAY_DEFAULT_FILES: dict[str, int] = {
    "rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs": 3,
    "rust/crates/cad-scene-ir/src/scene_ir/paperspace_measure.rs": 2,
    "rust/crates/cad-scene-ir/src/scene_ir/region_area.rs": 3,
}


def check_overlay_ogc_only(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_OVERLAY_DEFAULT_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if "FloatOverlay" not in blob:
            continue
        c = len(OVERLAY_DEFAULT_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-OVERLAY-OGC-ONLY",
        "#1235",
        "`FloatOverlay::new_empty(Default::default(), ...)` (use `OverlayOptions::ogc()` / `polygon_output_options()`)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


# Reject hand-rolled polygon boolean / slab / scanline area solvers in cad-kernel (#1238).
KERNEL_SHADOW_SOLVER_FN_RE = re.compile(
    r"\bfn\s+(even_odd_area|winding_area|slab_bounds|scanline_area|polygon_boolean)\b"
)


def check_kernel_no_shadow_solver(repo_root: Path = REPO) -> list[str]:
    errors: list[str] = []
    kernel_src = repo_root / "rust/crates/cad-kernel/src"
    if not kernel_src.is_dir():
        return errors
    for p in sorted(kernel_src.rglob("*.rs")):
        rel = p.relative_to(repo_root).as_posix()
        blob = read_prod_blob(p)
        for m in KERNEL_SHADOW_SOLVER_FN_RE.finditer(blob):
            errors.append(
                f"[P2-KERNEL-NO-SHADOW-SOLVER] {rel} defines `{m.group(1)}` — reuse `i_overlay` (`FillRule::EvenOdd` / `NonZero`) in `cad-scene-ir` instead of hand-rolling a shadow solver in `cad-kernel` (#1238)"
            )
    return errors


def check_error_classify_guesses(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_ERROR_CLASSIFY_GUESSES,
    notices: list[str] | None = None,
) -> list[str]:
    path = repo_root / ERROR_CLASSIFY_FILE
    blob = read_prod_blob(path) if path.is_file() else ""
    count = sum(m.group(1) is None for m in TEXT_MATCH_RE.finditer(blob))
    return _check_per_file_ratchet(
        "P2-ERROR-CLASSIFY-GUESS-RATCHET",
        "#263",
        "error text matches (build the typed `CadError` at the source instead)",
        {ERROR_CLASSIFY_FILE: count},
        legacy_allowlist,
        notices=notices,
    )


def check_no_new_score_magic(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_SCORE_MAGIC_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = read_prod_blob(p)
        if "score" not in blob:
            continue
        c = len(SCORE_MAGIC_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NEW-SCORE-MAGIC",
        "#278",
        "heuristic `score +=` float accumulators (use deterministic evidence tiers)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def _count_non_def_matches(blob: str, pattern: re.Pattern[str]) -> int:
    return sum(
        1
        for m in pattern.finditer(blob)
        if not _FN_DEF_PREFIX_RE.search(blob[max(0, m.start() - 32) : m.start()])
    )


def _prod_code_no_lits(path: Path) -> str:
    return _RUST_LIT_RE.sub('""', read_prod_blob(path))


def check_no_new_unlayered_bbox(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_UNLAYERED_BBOX_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = _prod_code_no_lits(p)
        if "entity_bbox_rotated_indexed" not in blob:
            continue
        c = _count_non_def_matches(blob, UNLAYERED_BBOX_CALL_RE)
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NEW-UNLAYERED-BBOX",
        "#1522",
        "unlayered `entity_bbox_rotated_indexed(` call(s) (pass `layer_states` via `entity_bbox_rotated_indexed_with_layers`)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_no_new_global_xref(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_GLOBAL_XREF_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        blob = _prod_code_no_lits(p)
        if "set_allow_external_xrefs" not in blob:
            continue
        c = _count_non_def_matches(blob, GLOBAL_XREF_CALL_RE)
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NEW-GLOBAL-XREF",
        "#1440",
        "process-global `set_allow_external_xrefs(` call(s) (use scoped `enter_allow_external_xrefs` RAII guard)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_no_new_scale_heuristic(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_SCALE_HEURISTIC_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        if rel == "rust/crates/cad-scene-ir/src/scale_consensus.rs":
            continue
        blob = _prod_code_no_lits(p)
        if "scale" not in blob:
            continue
        c = len(SCALE_HEURISTIC_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-NO-NEW-SCALE-HEURISTIC",
        "#1626",
        "standalone `infer_*scale` / `std_scales` definition(s) (route through `cad_scene_ir::scale_consensus`)",
        counts,
        legacy_allowlist,
        notices=notices,
    )


_HYGIENE_HOME_RE = re.compile(
    r"(?:/home/([A-Za-z0-9._-]+)/|/Users/([A-Za-z0-9._-]+)/|[A-Za-z]:\\\\Users\\\\([A-Za-z0-9._-]+)\\\\|[A-Za-z]:\\Users\\([A-Za-z0-9._-]+)\\)"
)
_HYGIENE_GPL_RE = re.compile(r"GNU General Public License", re.I)
# A tool-output spill marker pasted back into a tracked file means the file was
# rewritten from a truncated read: everything between the kept head and tail is
# silently gone (PR #1263 lost ~4.8k lines of aec_rooms.rs this way).
_HYGIENE_TRUNCATION_RE = re.compile(r"\[truncated; full output saved as output_id=")
_HYGIENE_PLACEHOLDER_USERS = {"u", "user", "runner", "yourname", "username", "example"}
_HYGIENE_TEXT_EXTS = {
    ".rs", ".py", ".toml", ".md", ".yml", ".yaml", ".json",
    ".js", ".ts", ".sh", ".ps1", ".txt", ".cfg", ".ini",
}
_HYGIENE_SKIP_DIRS = {
    "target", ".venv", "__pycache__", ".git", "node_modules",
    ".pytest_cache", "dist", "build", "fixtures",
}
_HYGIENE_SKIP_FILES = {
    "scripts/ci/verify_architecture_gates.py",
    "tests/test_architecture_gates_standards.py",
}


def check_public_repo_hygiene(repo_root: Path = REPO) -> list[str]:
    errors: list[str] = []
    for top in ("rust", "src", "tests", "scripts", "docs", ".github"):
        base = repo_root / top
        if not base.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(base):
            dirnames[:] = sorted(d for d in dirnames if d not in _HYGIENE_SKIP_DIRS)
            for fname in sorted(filenames):
                p = Path(dirpath) / fname
                if p.suffix.lower() not in _HYGIENE_TEXT_EXTS:
                    continue
                rel = p.relative_to(repo_root).as_posix()
                if rel in _HYGIENE_SKIP_FILES:
                    continue
                try:
                    txt = p.read_text(encoding="utf-8")
                except (OSError, UnicodeDecodeError):
                    continue
                if (
                    "/home/" not in txt
                    and "/Users/" not in txt
                    and "Users\\" not in txt
                    and "general public license" not in txt.lower()
                    and "full output saved as output_id=" not in txt
                ):
                    continue
                for ln, line in enumerate(txt.splitlines(), 1):
                    for m in _HYGIENE_HOME_RE.finditer(line):
                        uname = next(g for g in m.groups() if g is not None)
                        if uname.lower() in _HYGIENE_PLACEHOLDER_USERS:
                            continue
                        errors.append(
                            f"[P2-PUBLIC-REPO-HYGIENE] {rel}:{ln} contains personal home path `{m.group(0)}`"
                        )
                    if _HYGIENE_GPL_RE.search(line):
                        errors.append(
                            f"[P2-PUBLIC-REPO-HYGIENE] {rel}:{ln} contains GPL license header reference"
                        )
                    if _HYGIENE_TRUNCATION_RE.search(line):
                        errors.append(
                            f"[P2-PUBLIC-REPO-HYGIENE] {rel}:{ln} contains a truncated tool-output marker; "
                            "the file was rewritten from a partial read, restore it from git"
                        )
    return errors


# ---------------------------------------------------------------------------
# Governance roster <-> CODEOWNERS consistency & bus factor (#1215)
# ---------------------------------------------------------------------------
# `GOVERNANCE.md` is the single source of truth for who may review and who may
# release. GitHub silently ignores a CODEOWNERS owner without access and a
# pattern that matches nothing, so drift between the two files would quietly
# put review back on one person. This gate keeps them in lockstep and reports
# (as a notice, never a failure) when the bus-factor target is not yet met:
# staffing is an owner decision, not something CI can fix.
GOVERNANCE_FILE = "GOVERNANCE.md"
CODEOWNERS_FILE = ".github/CODEOWNERS"
GOVERNANCE_ROLES = ("contributor", "reviewer", "maintainer", "releaser", "owner")
_GOVERNANCE_REVIEW_ROLES = frozenset({"reviewer", "maintainer", "releaser", "owner"})
_GOVERNANCE_RELEASE_ROLES = frozenset({"releaser", "owner"})
_GOVERNANCE_ROSTER_BEGIN = "<!-- governance-roster:begin -->"
_GOVERNANCE_ROSTER_END = "<!-- governance-roster:end -->"
_GH_HANDLE_RE = re.compile(r"^@[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?(?:/[A-Za-z0-9._-]+)?$")
# Paths whose owners can ship a release: only `releaser`/`owner` may own them.
_GOVERNANCE_RELEASE_PATHS = (
    "/.github/", "/scripts/", "/packaging/", "/npm/", "/Formula/",
    "/install.sh", "/install.ps1", "/server.json",
)
MIN_NON_OWNER_REVIEWERS = 2
MIN_NON_OWNER_RELEASERS = 1


def parse_governance_roster(text: str) -> tuple[dict[str, str], list[str]]:
    """Return ({lowercased @handle: role}, errors) from the marked roster table."""
    if _GOVERNANCE_ROSTER_BEGIN not in text or _GOVERNANCE_ROSTER_END not in text:
        return {}, [f"[P2-GOVERNANCE] {GOVERNANCE_FILE} is missing the governance-roster begin/end markers"]
    block = text.split(_GOVERNANCE_ROSTER_BEGIN, 1)[1].split(_GOVERNANCE_ROSTER_END, 1)[0]
    roster: dict[str, str] = {}
    errors: list[str] = []
    for line in block.splitlines():
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) < 2 or not cells[0].startswith("@"):
            continue  # header / separator / prose
        handle, role = cells[0], cells[1].strip("`").strip()
        if not _GH_HANDLE_RE.match(handle):
            errors.append(f"[P2-GOVERNANCE] {GOVERNANCE_FILE} roster has malformed GitHub handle `{handle}`")
        elif role not in GOVERNANCE_ROLES:
            errors.append(
                f"[P2-GOVERNANCE] {GOVERNANCE_FILE} roster role `{role}` for {handle} "
                f"is not one of {', '.join(GOVERNANCE_ROLES)}"
            )
        elif handle.lower() in roster:
            errors.append(f"[P2-GOVERNANCE] {GOVERNANCE_FILE} roster lists {handle} more than once")
        else:
            roster[handle.lower()] = role
    if not roster and not errors:
        errors.append(f"[P2-GOVERNANCE] {GOVERNANCE_FILE} roster is empty")
    if roster and "owner" not in roster.values():
        errors.append(f"[P2-GOVERNANCE] {GOVERNANCE_FILE} roster must name at least one `owner`")
    return roster, errors


def parse_codeowners(text: str) -> list[tuple[int, str, list[str]]]:
    """Return (line_no, pattern, owners) for every rule line of a CODEOWNERS file."""
    rules: list[tuple[int, str, list[str]]] = []
    for ln, raw in enumerate(text.splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        rules.append((ln, parts[0], parts[1:]))
    return rules


def _codeowners_pattern_missing(repo_root: Path, pattern: str) -> bool:
    # Only anchored, glob-free patterns name one concrete path we can verify.
    if not pattern.startswith("/") or any(ch in pattern for ch in "*?["):
        return False
    rel = pattern.strip("/")
    return bool(rel) and not (repo_root / rel).exists()


def check_governance(repo_root: Path = REPO, notices: list[str] | None = None) -> list[str]:
    gov_path = repo_root / GOVERNANCE_FILE
    owners_path = repo_root / CODEOWNERS_FILE
    if not gov_path.is_file():
        return [f"[P2-GOVERNANCE] {GOVERNANCE_FILE} does not exist (roles, roster and release backup must be public)"]
    if not owners_path.is_file():
        return [f"[P2-GOVERNANCE] {CODEOWNERS_FILE} does not exist"]
    roster, errors = parse_governance_roster(gov_path.read_text(encoding="utf-8"))
    for ln, pattern, owners in parse_codeowners(owners_path.read_text(encoding="utf-8")):
        where = f"{CODEOWNERS_FILE}:{ln}"
        if _codeowners_pattern_missing(repo_root, pattern):
            errors.append(f"[P2-GOVERNANCE] {where} pattern `{pattern}` matches no path (GitHub ignores it silently)")
        release_path = pattern.startswith(_GOVERNANCE_RELEASE_PATHS)
        for owner in owners:
            role = roster.get(owner.lower())
            if role is None:
                errors.append(f"[P2-GOVERNANCE] {where} owner `{owner}` is not registered in the {GOVERNANCE_FILE} roster")
            elif role not in _GOVERNANCE_REVIEW_ROLES:
                errors.append(f"[P2-GOVERNANCE] {where} owner `{owner}` has role `{role}` and cannot be a required reviewer")
            elif release_path and role not in _GOVERNANCE_RELEASE_ROLES:
                errors.append(
                    f"[P2-GOVERNANCE] {where} release path `{pattern}` may only be owned by `releaser`/`owner`, "
                    f"not `{owner}` (`{role}`)"
                )
    if notices is not None and roster:
        reviewers = sum(1 for r in roster.values() if r in _GOVERNANCE_REVIEW_ROLES and r != "owner")
        releasers = sum(1 for r in roster.values() if r == "releaser")
        if reviewers < MIN_NON_OWNER_REVIEWERS or releasers < MIN_NON_OWNER_RELEASERS:
            notices.append(
                f"[P2-GOVERNANCE] bus factor below target (#1215): {reviewers} non-owner reviewer(s) "
                f"(target >= {MIN_NON_OWNER_REVIEWERS}), {releasers} non-owner releaser(s) "
                f"(target >= {MIN_NON_OWNER_RELEASERS}); see {GOVERNANCE_FILE}"
            )
    return errors


# ---------------------------------------------------------------------------
# Browser portability of the embedded JS/TS VM (#783)
# ---------------------------------------------------------------------------
# `wasm32-unknown-unknown` has no operating system. Rather than removing the
# APIs, `std` ships stubs that *compile* and then fail at run time: the clock
# (`Instant::now` / `SystemTime::now`) and `thread::spawn` panic, which a browser
# reports as `RuntimeError: unreachable`; `std::fs` / `std::process` /
# `std::net` return `Unsupported`, which degrades silently where the user never
# sees a log. `cargo check --target wasm32-unknown-unknown` therefore cannot
# catch these regressions. #823 found exactly this trap in `preflight_source`
# and moved the VM to `web_time`; this gate keeps that phase-0 conclusion from
# rotting. The browser host passes bytes in and out, so the VM itself must never
# reach for the OS.
WASM_PORTABLE_SOURCE_ROOTS = (
    "rust/crates/cad-vm/src",
    "rust/crates/cad-vm/examples/wasm_probe",
)
# Path prefix -> what happens on wasm32-unknown-unknown and what to use instead.
WASM_UNSUPPORTED_PATHS: dict[str, str] = {
    "std::time::Instant": "panics (time not implemented); use `web_time::Instant`",
    "std::time::SystemTime": "panics (time not implemented); use `web_time::SystemTime`",
    "std::time::UNIX_EPOCH": "only meaningful with the panicking clock; use `web_time::UNIX_EPOCH`",
    "std::thread": "threads are unavailable (spawn panics, sleep traps); keep the VM single-threaded",
    "std::fs": "returns Unsupported in the browser; take bytes from the host instead",
    "std::process": "returns Unsupported in the browser",
    "std::net": "returns Unsupported in the browser",
    "rayon": "needs threads, unavailable on wasm32-unknown-unknown",
}


def _split_top_level(tree: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    cur: list[str] = []
    for ch in tree:
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    parts.append("".join(cur))
    return [p.strip() for p in parts if p.strip()]


def expand_use_tree(tree: str, prefix: str = "") -> list[tuple[str, str]]:
    """Expand a Rust `use` tree into `(full_path, bound_name)` pairs.

    `std::{time::{self as t, Instant}, fs}` yields
    `[("std::time", "t"), ("std::time::Instant", "Instant"), ("std::fs", "fs")]`.
    A glob binds `*`.
    """
    tree = re.sub(r"\s+", " ", tree).strip()
    if tree.startswith("::"):
        tree = tree[2:].strip()
    brace = tree.find("{")
    if brace != -1 and tree.endswith("}"):
        head = tree[:brace].strip().rstrip(":").strip()
        base = "::".join(p for p in (prefix, head) if p)
        out: list[tuple[str, str]] = []
        for part in _split_top_level(tree[brace + 1 : -1]):
            out.extend(expand_use_tree(part, base))
        return out
    alias = None
    m = re.match(r"^(.*?)\s+as\s+(\w+)$", tree)
    if m:
        tree, alias = m.group(1).strip(), m.group(2)
    segs = [s.strip() for s in tree.split("::") if s.strip()]
    if segs and segs[-1] == "self":
        segs = segs[:-1]
    full = "::".join(p for p in (prefix, "::".join(segs)) if p)
    name = alias or (full.rsplit("::", 1)[-1] if full else "")
    if segs and segs[-1] == "*":
        full, name = full[: -len("::*")], "*"
    return [(full, name)]


_WASM_USE_RE = re.compile(r"\buse\s+([^;]+);")
_WASM_QUALIFIED_RE = re.compile(r"(?<![\w:])(?:::)?((?:std|rayon)(?:\s*::\s*[A-Za-z_]\w*)+)")
_WASM_ROOT_CRATES = ("std", "rayon")
# Item kinds whose definition in the scanned file shadows a glob-imported name.
_WASM_LOCAL_ITEM_RE = re.compile(
    r"\b(?:struct|enum|union|type|trait|mod|fn|const|static)\s+([A-Za-z_]\w*)\b|\bmacro_rules!\s*([A-Za-z_]\w*)"
)
# One token of Rust source the masker must not look inside: a literal or a line comment.
# A block comment is opened here and closed by hand, because Rust block comments nest.
_RUST_MASK_TOKEN_RE = re.compile(rf"(?P<lit>{_RUST_LIT_RE.pattern})|(?P<line>//[^\n]*)|(?P<block>/\*)")
_RUST_BLOCK_EDGE_RE = re.compile(r"/\*|\*/")


def _blank(span: str) -> str:
    return "".join("\n" if ch == "\n" else " " for ch in span)


def mask_rust_source(text: str) -> str:
    """Blank comments and literals in Rust `text`, keeping every offset and line break.

    One left-to-right scan decides what is code, so `"//"` stays a string, a
    `"` inside a comment or a char literal (`'"'`) never opens a string, raw and
    byte strings (`r#"…"#`, `b"…"`) are understood, and nested block comments
    (`/* /* */ */`) are closed at the right `*/`. Lifetimes (`'a`) stay code.
    """
    out: list[str] = []
    pos = 0
    n = len(text)
    while pos < n:
        m = _RUST_MASK_TOKEN_RE.search(text, pos)
        if m is None:
            out.append(text[pos:])
            break
        out.append(text[pos : m.start()])
        end = m.end()
        if m.group("block") is not None:
            depth = 1
            while depth and end < n:
                edge = _RUST_BLOCK_EDGE_RE.search(text, end)
                if edge is None:
                    end = n
                    break
                depth += 1 if edge.group(0) == "/*" else -1
                end = edge.end()
        out.append(_blank(text[m.start() : end]))
        pos = end
    return "".join(out)


# --- `#[cfg(...)]` evaluation for wasm32-unknown-unknown ---------------------
# Three-valued: True / False on this target, None when it depends on something
# the gate cannot know (features, debug_assertions, ...). Only an item whose
# predicate is definitely False is dropped, so anything uncertain stays scanned.
_WASM_CFG_KEY_VALUES: dict[str, str] = {
    "target_arch": "wasm32",
    "target_family": "wasm",
    "target_os": "unknown",
    "target_vendor": "unknown",
    "target_pointer_width": "32",
}
_WASM_CFG_FLAGS: dict[str, bool] = {"test": False, "unix": False, "windows": False, "wasm": True}
_CFG_TOKEN_RE = re.compile(r'\s*(?:([A-Za-z_]\w*)|("(?:\\.|[^"\\])*")|([=(),]))')


def _tokenize_cfg(expr: str) -> list[str] | None:
    toks: list[str] = []
    pos = 0
    expr = expr.rstrip()
    while pos < len(expr):
        m = _CFG_TOKEN_RE.match(expr, pos)
        if m is None:
            return None
        toks.append(m.group(m.lastindex or 0))
        pos = m.end()
    return toks


def eval_cfg_on_wasm(expr: str) -> bool | None:
    """Evaluate a `cfg(...)` predicate body for a non-test wasm32-unknown-unknown build."""
    toks = _tokenize_cfg(expr)
    if not toks:
        return None
    i = 0

    def parse() -> bool | None:
        nonlocal i
        if i >= len(toks) or not re.fullmatch(r"[A-Za-z_]\w*", toks[i]):
            raise ValueError("expected a cfg predicate")
        name = toks[i]
        i += 1
        if i < len(toks) and toks[i] == "(":
            i += 1
            args: list[bool | None] = []
            while i < len(toks) and toks[i] != ")":
                args.append(parse())
                if i < len(toks) and toks[i] == ",":
                    i += 1
            if i >= len(toks):
                raise ValueError("unclosed cfg group")
            i += 1
            if name == "not":
                if len(args) != 1:
                    raise ValueError("not() takes one predicate")
                return None if args[0] is None else not args[0]
            if name == "all":
                return False if False in args else (True if all(a is True for a in args) else None)
            if name == "any":
                return True if True in args else (False if all(a is False for a in args) else None)
            raise ValueError(f"unknown cfg combinator {name}")
        if i < len(toks) and toks[i] == "=":
            if i + 1 >= len(toks) or not toks[i + 1].startswith('"'):
                raise ValueError("cfg key without a string value")
            value = toks[i + 1][1:-1]
            i += 2
            expected = _WASM_CFG_KEY_VALUES.get(name)
            return None if expected is None else value == expected
        return _WASM_CFG_FLAGS.get(name)

    try:
        result = parse()
    except ValueError:
        return None
    return result if i == len(toks) else None


_ATTR_START_RE = re.compile(r"#\s*(!?)\s*\[")
_ATTR_BODY_RE = re.compile(r"^\s*([A-Za-z_][\w:]*)\s*(?:\((.*)\))?\s*$", re.S)
_CLOSERS = {")": "(", "]": "[", "}": "{"}


def _match_bracket(code: str, open_at: int) -> int:
    """Index just past the bracket matching `code[open_at]`, or `len(code)` when unbalanced."""
    depth = 0
    for j in range(open_at, len(code)):
        ch = code[j]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
            if depth == 0:
                return j + 1
    return len(code)


def _attr_is_off_on_wasm(body: str) -> bool:
    m = _ATTR_BODY_RE.match(body)
    if m is None:
        return False
    path, args = m.group(1), m.group(2)
    if args is None:
        # `#[test]`, `#[tokio::test]`, `#[bench]` only exist in test/bench builds.
        return path.rsplit("::", 1)[-1] in ("test", "bench")
    return path == "cfg" and eval_cfg_on_wasm(args) is False


def _item_end(code: str, start: int) -> int:
    """End of the item, statement, field or arm that begins at `start` (attributes already skipped).

    It ends at `;` or `,` outside any bracket, right after its first top-level
    `{…}` body, or before a closer that belongs to the enclosing scope. Angle
    brackets of generics are tracked only so `fn f<A, B>` is not cut at its comma;
    a stop that comes early leaves code scanned, never hides it.
    """
    depth = 0
    angle = 0
    j = start
    n = len(code)
    while j < n:
        ch = code[j]
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            if depth == 0:
                return j
            depth -= 1
            if depth == 0:
                angle = 0
                if ch == "}":
                    return j + 1
        elif depth == 0:
            if ch == ";":
                return j + 1
            if ch == "," and angle <= 0:
                return j + 1
            if ch == "<" and code[j + 1 : j + 2] not in ("=", "<"):
                angle += 1
            elif ch == ">" and code[j - 1 : j] not in ("-", "=") and code[j + 1 : j + 2] != "=":
                angle -= 1
        j += 1
    return n


def drop_items_off_on_wasm(text: str, masked: str) -> str:
    """Blank, in `masked`, every item a non-test wasm32-unknown-unknown build never compiles.

    That is anything under `#[cfg(test)]`, `#[test]`, or a `#[cfg(...)]` that is
    definitely false on the target (`not(target_arch = "wasm32")`, `windows`,
    `all(unix, ...)`), whether the attribute sits on its own line or on the same
    line as the item, and nested at any depth. A false inner `#![cfg(...)]` at
    file level drops the whole file. Attribute arguments are read from `text`,
    because `masked` has its string literals blanked.
    """
    chars = list(masked)
    pos = 0
    while True:
        m = _ATTR_START_RE.search(masked, pos)
        if m is None:
            break
        close = _match_bracket(masked, m.end() - 1)
        inner, body = m.group(1) == "!", text[m.end() : close - 1]
        if not _attr_is_off_on_wasm(body):
            pos = close
            continue
        if inner:
            # An inner attribute switches off its enclosing scope; at file level that is everything.
            if masked.count("{", 0, m.start()) == masked.count("}", 0, m.start()):
                return _blank(masked)
            pos = close
            continue
        start = close
        while True:
            ws = len(masked[start:]) - len(masked[start:].lstrip())
            nxt = _ATTR_START_RE.match(masked, start + ws)
            if nxt is None or nxt.group(1):
                start += ws
                break
            start = _match_bracket(masked, nxt.end() - 1)
        end = _item_end(masked, start)
        for k in range(m.start(), end):
            if chars[k] != "\n":
                chars[k] = " "
        pos = end
    return "".join(chars)


def _wasm_unsupported_reason(path: str) -> tuple[str, str] | None:
    for key, reason in WASM_UNSUPPORTED_PATHS.items():
        if path == key or path.startswith(key + "::"):
            return key, reason
    return None


def _is_wasm_root(path: str) -> bool:
    return path.split("::", 1)[0] in _WASM_ROOT_CRATES


def _resolve_use_root(path: str, bindings: dict[str, set[str]]) -> list[str]:
    """Rewrite a `use` path whose first segment is a name already bound to a std/rayon path."""
    head, _, rest = path.partition("::")
    if head in _WASM_ROOT_CRATES or head not in bindings:
        return [path]
    return [f"{target}::{rest}" if rest else target for target in sorted(bindings[head])]


def _glob_bindings(glob: str) -> dict[str, str]:
    """Names a glob `use <glob>::*;` brings in that lead to an OS-only path.

    `std::time::*` binds `Instant`, `SystemTime`, `UNIX_EPOCH`; `std::*` binds
    the modules `time`, `thread`, `fs`, `process`, `net`. A glob of a path that
    is itself OS-only (`std::thread::*`) is reported at the import.
    """
    out: dict[str, str] = {}
    for key in WASM_UNSUPPORTED_PATHS:
        if key.startswith(glob + "::"):
            name = key[len(glob) + 2 :].split("::", 1)[0]
            out[name] = f"{glob}::{name}"
    return out


def find_wasm_unsupported_uses(text: str) -> list[tuple[int, str, str]]:
    """Return `(line, path, reason)` for every OS-only std path in production Rust `text`.

    Comments, all literal kinds and code a non-test wasm32 build never compiles
    (`#[cfg(test)]`, `#[test]`, `#[cfg(not(target_arch = "wasm32"))]`, ...) are
    ignored. Imports are expanded (nested groups, aliases, `self`, globs), a
    `use` rooted at an earlier binding (`use t::Instant;` after `use std::time
    as t;`) is resolved, and every name an import binds is followed to its uses:
    a module by its qualified paths (`time::Instant::now()`), an OS-only item
    also bare (`Instant::now()` after `use std::time::*;`). Explicit imports and
    local items shadow glob imports, as in rustc's name resolution.
    """
    masked = mask_rust_source(text)
    code = drop_items_off_on_wasm(text, masked)

    def line_of(offset: int) -> int:
        return code.count("\n", 0, offset) + 1

    hits: dict[tuple[int, str], str] = {}

    def record(offset: int, path: str) -> None:
        found = _wasm_unsupported_reason(path)
        if found:
            hits.setdefault((line_of(offset), found[0]), found[1])

    uses = [(m.start(), expand_use_tree(m.group(1))) for m in _WASM_USE_RE.finditer(code)]
    local_items = {a or b for a, b in _WASM_LOCAL_ITEM_RE.findall(code)}
    explicit_names = {name for _, pairs in uses for _, name in pairs if name and name != "*"}
    # name -> every std/rayon path it is bound to, by an explicit import or by a glob
    # that neither an explicit import nor a local item shadows.
    bindings: dict[str, set[str]] = {}
    resolved: list[tuple[int, str, str]] = []
    # Resolve to a fixpoint: a `use` may be rooted at an alias or a glob-bound module
    # declared after it (`use t::*;` before `use std::time as t;`, `use std::*; use time::*;`).
    for _ in range(len(uses) + 2):
        size = sum(len(v) for v in bindings.values())
        resolved = [
            (offset, path, name)
            for offset, pairs in uses
            for full, name in pairs
            for path in _resolve_use_root(full, bindings)
        ]
        for _offset, path, name in resolved:
            if not _is_wasm_root(path):
                continue
            if name == "*":
                for bound, full in _glob_bindings(path).items():
                    if bound not in explicit_names and bound not in local_items:
                        bindings.setdefault(bound, set()).add(full)
            elif name and name not in _WASM_ROOT_CRATES:
                bindings.setdefault(name, set()).add(path)
        if sum(len(v) for v in bindings.values()) == size:
            break
    for offset, path, _name in resolved:
        record(offset, path)
    for m in _WASM_QUALIFIED_RE.finditer(code):
        record(m.start(), re.sub(r"\s+", "", m.group(1)))
    for name, paths in bindings.items():
        pattern = re.compile(rf"(?<![\w:.$]){re.escape(name)}\b((?:\s*::\s*[A-Za-z_]\w*)*)")
        for m in pattern.finditer(code):
            rest = re.sub(r"\s+", "", m.group(1))
            for full in paths:
                # A module (snake_case by Rust convention) is only reached through a path
                # below it, so a same-named local such as `thread: u8` is not a use; an
                # OS-only type or constant (`Instant`, `UNIX_EPOCH`) is a use even bare.
                if rest or (full.rsplit("::", 1)[-1][:1].isupper() and _wasm_unsupported_reason(full)):
                    record(m.start(), full + rest)
    return sorted((ln, path, reason) for (ln, path), reason in hits.items())


def check_wasm_portable_vm(repo_root: Path = REPO) -> list[str]:
    errors: list[str] = []
    for root_rel in WASM_PORTABLE_SOURCE_ROOTS:
        root = repo_root / root_rel
        if not root.is_dir():
            continue
        for p in sorted(root.rglob("*.rs")):
            rel = p.relative_to(repo_root).as_posix()
            for ln, path, reason in find_wasm_unsupported_uses(p.read_text(encoding="utf-8")):
                errors.append(
                    f"[P2-WASM-PORTABLE-VM] {rel}:{ln} uses `{path}`, which on wasm32-unknown-unknown {reason} (#783)"
                )
    return errors


# Lock direct `.layer == "0"` checks outside `cad-kernel/src/expander.rs` (use `effective_child_layer`).
LAYER_ZERO_BYPASS_RE = re.compile(r'\.layer(?:\.as_str\(\))?\s*==\s*"0"')
LEGACY_LAYER_ZERO_BYPASS_FILES: dict[str, int] = {
    "rust/cadpeek_rs/src/rich_ir/normalize.rs": 3,
    "rust/crates/cad-scene-ir/src/scene_ir/model_vp_cache.rs": 1,
}


def check_no_new_layer_zero_bypass(
    repo_root: Path = REPO,
    legacy_allowlist: dict[str, int] = LEGACY_LAYER_ZERO_BYPASS_FILES,
    notices: list[str] | None = None,
) -> list[str]:
    counts: dict[str, int] = {}
    for p, rel in _iter_prod_rust_files(repo_root):
        if rel == "rust/crates/cad-kernel/src/expander.rs":
            continue
        blob = read_prod_blob(p)
        if '"0"' not in blob or ".layer" not in blob:
            continue
        c = len(LAYER_ZERO_BYPASS_RE.findall(blob))
        if c:
            counts[rel] = c
    return _check_per_file_ratchet(
        "P2-LAYER-ZERO-BYPASS-RATCHET",
        "single-source-layer0",
        'direct `.layer == "0"` checks (reuse `cad_kernel::expander::effective_child_layer`)',
        counts,
        legacy_allowlist,
        notices=notices,
    )


def check_p2_standards_ratchets(
    repo_root: Path = REPO,
    notices: list[str] | None = None,
) -> list[str]:
    errors: list[str] = []
    errors.extend(check_no_broad_allow(repo_root, notices=notices))
    errors.extend(check_workspace_zero_unwrap(repo_root, notices=notices))
    errors.extend(check_no_new_thread_local(repo_root, notices=notices))
    errors.extend(check_centralized_env_config(repo_root, notices=notices))
    errors.extend(check_no_prod_cad_review_env(repo_root))
    errors.extend(check_no_silent_io_swallow(repo_root, notices=notices))
    errors.extend(check_no_nan_unsafe_sort(repo_root, notices=notices))
    errors.extend(check_no_new_too_many_args(repo_root, notices=notices))
    errors.extend(check_max_new_fn_lines(repo_root, notices=notices))
    errors.extend(check_string_error_budget(repo_root, notices=notices))
    errors.extend(check_no_new_map_err_to_string(repo_root, notices=notices))
    errors.extend(check_no_new_layer_zero_bypass(repo_root, notices=notices))
    errors.extend(check_overlay_ogc_only(repo_root, notices=notices))
    errors.extend(check_kernel_no_shadow_solver(repo_root))
    errors.extend(check_error_classify_guesses(repo_root, notices=notices))
    errors.extend(check_no_new_score_magic(repo_root, notices=notices))
    errors.extend(check_no_new_unlayered_bbox(repo_root, notices=notices))
    errors.extend(check_no_new_global_xref(repo_root, notices=notices))
    errors.extend(check_no_new_scale_heuristic(repo_root, notices=notices))
    errors.extend(check_public_repo_hygiene(repo_root))
    errors.extend(check_governance(repo_root, notices=notices))
    errors.extend(check_wasm_portable_vm(repo_root))
    return errors


def main() -> int:
    ap = argparse.ArgumentParser(description="R1 automated architecture & hygiene CI gate")
    ap.add_argument("--phase", choices=("p0", "p1", "p2"), default="p0")
    ap.add_argument("--check-binary", action="store_true", help=f"Also enforce <= {MAX_RELEASE_BYTES / (1024 * 1024):.1f} MiB release binary size")
    ap.add_argument("--binary", type=Path, default=DEFAULT_BIN)
    args = ap.parse_args()

    notices: list[str] = []
    errors = check_p0(args.check_binary, args.binary)
    if args.phase in ("p1", "p2"):
        errors.extend(check_p1())
    if args.phase == "p2":
        errors.extend(check_p2(notices=notices))

    for n in notices:
        print(n)

    if errors:
        print(f"ARCHITECTURE GATE ({args.phase.upper()}) FAILED ({len(errors)} violations):", file=sys.stderr)
        for e in errors[:60]:
            print(f"  - {e}", file=sys.stderr)
        if len(errors) > 60:
            print(f"  ... and {len(errors) - 60} more violations", file=sys.stderr)
        return 1

    size_msg = ""
    if args.check_binary and args.binary.is_file():
        sz = args.binary.stat().st_size
        max_mib = MAX_RELEASE_BYTES / (1024 * 1024)
        size_msg = f"; release binary={sz:,} bytes ({sz / (1024 * 1024):.2f} MiB <= {max_mib:.2f} MiB)"
    print(f"ARCHITECTURE GATE ({args.phase.upper()}) PASSED (0 violations{size_msg})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
