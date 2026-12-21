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
       outside `cad_kernel::domain_lexicons_disabled()` (`cad-kernel/src/ablation.rs`), also
       scanned in `rust/crates/cad-sidecar/src`; the sidecar `project_graph.rs` holds 0 CJK
       literals and 0 `Regex::new` (lexicons injected from `domains/project_lexicon.rs`).
    4. Release binary size cap: `<= 24.0 MiB` (`25_165_824` bytes) when `--check-binary` is passed.
    5. Thin Python shim: `src/cadpeek/__init__.py <= 200` lines.

  --phase p1 (adds on top of p0):
    6. `cli_schema.rs <= 80` lines & uses `cad_plugin_api::command_spec`.
    7. Production `impl CustomObjectEnabler >= 4` and `impl DomainAnalyzer >= 3`.
    8. `Instant::now()` wall-clock cutoffs == 0 in kernel geometry/layout modules.

  --phase p2 (adds on top of p1):
    9. Physical `rust/crates/cad-kernel` crate with zero domain dependencies.
   10. Production `EntityType::Insert(` expansion confined to <= 1 kernel module (`expander.rs`).
   11. `rust/cadpeek_rs/src/lib.rs <= 6000` lines.
   12. Model and viewport area paths use shared preparation and stitching.
"""
from __future__ import annotations

import argparse
import os
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SRC_ROOT = REPO / "rust/cadpeek_rs/src"
KERNEL_CRATE_ROOT = REPO / "rust/crates/cad-kernel"
SIDECAR_SRC_ROOT = REPO / "rust/crates/cad-sidecar/src"
SIDECAR_PROJECT_GRAPH = SIDECAR_SRC_ROOT / "project_graph.rs"
DEFAULT_BIN = REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"

MAX_RELEASE_BYTES = int(24.0 * 1024 * 1024)  # 25,165,824 bytes (24.0 MiB)
MAX_PY_SHIM_LINES = 200

# Pure kernel modules in `rust/cadpeek_rs/src` that MUST NEVER call `domains::`
PURE_KERNEL_NO_DOMAINS = [
    "decode_ctx.rs",
    "scene_ir.rs",
    "scene_ir/stitch.rs",
    "rich_ir/mod.rs",
    "rich_ir/normalize.rs",
    "rich_ir/style.rs",
    "rich_ir/transform.rs",
    "rich_ir/explode_bridge.rs",
    "protocol.rs",
    "cad_protocol.rs",
    "render.rs",
    "pdf_export.rs",
    "svg_labels.rs",
    "fidelity_ext.rs",
    "topology.rs",
    "batch_frames.rs",
    "text_decode.rs",
    "doc_loader.rs",
    "geometry_core.rs",
    "inspect_engine.rs",
    "measure_search.rs",
]

# Kernel modules in `rust/cadpeek_rs/src` that MUST have 0 production CJK string literals
STRICT_ZERO_CJK_KERNEL = [
    "decode_ctx.rs",
    "scene_ir.rs",
    "scene_ir/stitch.rs",
    "rich_ir/mod.rs",
    "rich_ir/normalize.rs",
    "rich_ir/style.rs",
    "rich_ir/transform.rs",
    "rich_ir/explode_bridge.rs",
    "protocol.rs",
    "cad_protocol.rs",
    "render.rs",
    "pdf_export.rs",
    "svg_labels.rs",
    "fidelity_ext.rs",
    "batch_frames.rs",
    "v7_bridge.rs",
    "lib.rs",
    "text_decode.rs",
    "doc_loader.rs",
    "geometry_core.rs",
    "dimensions_scale.rs",
    "inspect_engine.rs",
    "titleblock_tables.rs",
    "measure_search.rs",
    "pyo3_bindings.rs",
]

# Kernel modules in `rust/cadpeek_rs/src` that MUST NOT hardcode vendor class strings (`TCH_`, `TIANZHENG`, `TARCH`, `AECC_`)
STRICT_ZERO_VENDOR_KERNEL = [
    "decode_ctx.rs",
    "scene_ir.rs",
    "rich_ir/mod.rs",
    "rich_ir/normalize.rs",
    "protocol.rs",
    "cad_protocol.rs",
    "render.rs",
    "pdf_export.rs",
    "fidelity_ext.rs",
    "topology.rs",
    "batch_frames.rs",
    "v7_bridge.rs",
    "lib.rs",
    "text_decode.rs",
    "doc_loader.rs",
    "geometry_core.rs",
    "dimensions_scale.rs",
    "inspect_engine.rs",
    "titleblock_tables.rs",
    "measure_search.rs",
    "pyo3_bindings.rs",
]

VENDOR_RE = re.compile(r'"[^"]*(?<![A-Za-z0-9])(?:TCH_|TIANZHENG|TARCH|AECC_)[^"]*"')
STR_LIT_RE = re.compile(r'"([^"\\]*(?:\\.[^"\\]*)*)"')


def strip_tests_and_comments(text: str) -> list[tuple[int, str]]:
    """Return production `(lineno, code)` pairs excluding `#[cfg(test)]`/`#[test]` items and comments."""
    # Strip /* ... */ block comments while preserving newline count
    def _blank_block(match: re.Match[str]) -> str:
        return "\n" * match.group(0).count("\n")

    cleaned = re.sub(r"/\*.*?\*/", _blank_block, text, flags=re.S)
    code_lines: list[tuple[int, str]] = []
    for idx, raw in enumerate(cleaned.splitlines(), 1):
        # Strip `//` line comments outside string literals
        in_str = False
        esc = False
        cut = len(raw)
        for i, ch in enumerate(raw):
            if esc:
                esc = False
                continue
            if ch == "\\" and in_str:
                esc = True
                continue
            if ch == '"':
                in_str = not in_str
                continue
            if not in_str and ch == "/" and i + 1 < len(raw) and raw[i + 1] == "/":
                cut = i
                break
        code_lines.append((idx, raw[:cut]))

    # Skip any item annotated with `#[cfg(test)]` or `#[test]` (both `mod tests { ... }`
    # and standalone `#[cfg(test)]` / `#[test]` functions placed mid-file).
    out: list[tuple[int, str]] = []
    in_test_attr = False
    skip_brace_depth = 0
    for idx, line in code_lines:
        s = line.strip()
        if skip_brace_depth > 0:
            in_str = False
            esc = False
            for ch in line:
                if esc:
                    esc = False
                    continue
                if ch == "\\" and in_str:
                    esc = True
                    continue
                if ch == '"':
                    in_str = not in_str
                    continue
                if not in_str:
                    if ch == "{":
                        skip_brace_depth += 1
                    elif ch == "}":
                        skip_brace_depth -= 1
            continue
        if re.match(r"^#\[\s*(?:cfg\s*\(\s*test\s*\)|test)\s*\]$", s):
            in_test_attr = True
            continue
        if in_test_attr:
            if not s or s.startswith("#["):
                continue
            in_str = False
            esc = False
            opened = 0
            closed = 0
            for ch in line:
                if esc:
                    esc = False
                    continue
                if ch == "\\" and in_str:
                    esc = True
                    continue
                if ch == '"':
                    in_str = not in_str
                    continue
                if not in_str:
                    if ch == "{":
                        opened += 1
                    elif ch == "}":
                        closed += 1
            if opened > 0:
                skip_brace_depth = opened - closed
                in_test_attr = False
            elif s.endswith(";"):
                in_test_attr = False
            continue
        out.append((idx, line))
    return out


def has_cjk(s: str) -> bool:
    return any("\u4e00" <= c <= "\u9fff" for c in s)


def check_p0(check_binary: bool, binary_path: Path) -> list[str]:
    errors: list[str] = []

    # 1. Pure kernel modules MUST have 0 `domains::` references (including all `cad-kernel/src/*.rs`)
    for rel in PURE_KERNEL_NO_DOMAINS:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if "domains::" in code:
                errors.append(f"[KERNEL-DOMAIN] {rel}:{ln} references `domains::`: {code.strip()[:100]}")
    if (KERNEL_CRATE_ROOT / "src").is_dir():
        for p in sorted((KERNEL_CRATE_ROOT / "src").rglob("*.rs")):
            rel = p.relative_to(REPO).as_posix()
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
                if "domains::" in code:
                    errors.append(f"[KERNEL-DOMAIN] {rel}:{ln} references `domains::`: {code.strip()[:100]}")
                if VENDOR_RE.search(code):
                    errors.append(f"[KERNEL-VENDOR] {rel}:{ln} hardcodes vendor class token: {code.strip()[:100]}")
                if p.name != "format_units.rs":
                    for lit in STR_LIT_RE.findall(code):
                        if has_cjk(lit):
                            errors.append(f"[KERNEL-CJK] {rel}:{ln} contains CJK literal {lit!r}")

    # 2. Strict zero CJK literals in pure kernel modules
    for rel in STRICT_ZERO_CJK_KERNEL:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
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
                    f"[SIDECAR-LEXICON] {rel}:{ln} builds a regex; project lexicons belong in rust/cadpeek_rs/src/domains/project_lexicon.rs"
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
        for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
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
        "doc_loader.rs",
        "protocol.rs",
        "decode_ctx.rs",
    )
    for rel in pure_kernel_no_domain_files:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if "domains::" in code:
                errors.append(
                    f"[KERNEL-DOMAIN] {rel}:{ln} bypasses hook registry to call domains:: directly: {code.strip()[:100]}"
                )

    # 2b-iii. Domain geometry/annotation analyzers must consume `wcs_view` instead of raw OCS entity fields
    raw_ocs_re = re.compile(
        r"(\.insertion_point\b|\.alignment_point\b|\.text_middle_point\b|\.start_angle\b|\.end_angle\b|\.first_corner\b|\bocs_to_wcs_xy\b|\bocs_arc_)"
    )
    for rel in ("domains/mcad.rs", "domains/aec_rooms.rs", "domains/arrow_attr.rs"):
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if raw_ocs_re.search(code):
                errors.append(
                    f"[DOMAIN-NO-RAW-OCS] {rel}:{ln} accesses raw OCS field/helper directly instead of crate::wcs_view: {code.strip()[:100]}"
                )

    # 2c. Zero vendor prefixes (`TCH_`, `TIANZHENG`, `TARCH`, `AECC_`) in pure kernel modules
    for rel in STRICT_ZERO_VENDOR_KERNEL:
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if VENDOR_RE.search(code):
                errors.append(f"[KERNEL-VENDOR] {rel}:{ln} hardcodes vendor class token: {code.strip()[:100]}")

    # 3. Single ablation source check (only cad-kernel/src/ablation.rs may read ablation env vars)
    ablation_env_tokens = (
        "MAIYULAO_DISABLE_DOMAIN_LEXICONS",
        "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN",
        "MAIYULAO_NO_TITLEBLOCK_LEXICON",
        "MAIYULAO_DISABLE_PROJECT_CONSISTENCY",
    )
    for root_dir in (SRC_ROOT, KERNEL_CRATE_ROOT / "src", SIDECAR_SRC_ROOT):
        for p in sorted(root_dir.rglob("*.rs")):
            rel = p.relative_to(REPO).as_posix()
            if rel in (
                "rust/crates/cad-kernel/src/ablation.rs",
                "rust/cadpeek_rs/src/lib_tests.rs",
            ):
                continue
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
                if any(tok in code for tok in ablation_env_tokens):
                    errors.append(
                        f"[ABLATION-SPLIT] {rel}:{ln} reads ablation env directly instead of the cad_kernel ablation helpers"
                    )
                if "lexicon_ablation_enabled" in code and rel.startswith("rust/cadpeek_rs/src/domains/"):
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
                errors.append(
                    f"[BINARY-SIZE] {binary_path.name} is {sz:,} bytes ({mib:.2f} MiB) > 24.00 MiB ({MAX_RELEASE_BYTES:,} bytes)"
                )

    return errors


def check_p1() -> list[str]:
    errors: list[str] = []
    cs = SRC_ROOT / "cli_schema.rs"
    if cs.exists():
        n = len(cs.read_text(encoding="utf-8").splitlines())
        if n > 80:
            errors.append(f"[P1-SCHEMA] cli_schema.rs has {n} lines > 80 (must delegate to command_spec)")
    enablers = 0
    analyzers = 0
    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or p.name == "lib_tests.rs":
            continue
        for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if re.search(r"\bimpl\b.*\bCustomObjectEnabler\b", code):
                enablers += 1
            if re.search(r"\bimpl\b.*\bDomainAnalyzer\b", code):
                analyzers += 1
    if enablers < 4:
        errors.append(f"[P1-TRAITS] production impl CustomObjectEnabler = {enablers} < 4")
    if analyzers < 3:
        errors.append(f"[P1-TRAITS] production impl DomainAnalyzer = {analyzers} < 3")
    for rel in ("scene_ir.rs", "batch_frames.rs", "cad_protocol.rs"):
        p = SRC_ROOT / rel
        if p.exists():
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
                if "Instant::now" in code:
                    errors.append(f"[P1-WALLCLOCK] {rel}:{ln} uses Instant::now() in deterministic kernel")
    # 9. Heuristic rule_telemetry coverage (>= 25 distinct rule IDs)
    telemetry_ids: set[str] = set()
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name == "lib_tests.rs":
            continue
        for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            for rid in re.findall(r'rule_telemetry::record_hit\("([^"]+)"\)', code):
                telemetry_ids.add(rid)
    if len(telemetry_ids) < 25:
        errors.append(f"[P1-TELEMETRY] distinct rule_telemetry::record_hit IDs = {len(telemetry_ids)} < 25")
    return errors


def check_area_paths(source: Path) -> list[str]:
    """Check production call sites, excluding comments, declarations and test modules."""
    def code(name: str) -> str:
        path = source / name
        if not path.is_file():
            return ""
        return "\n".join(line for _, line in strip_tests_and_comments(path.read_text(encoding="utf-8")))

    errors = []
    scene = "\n".join(
        code(rel)
        for rel in ("scene_ir.rs", "scene_ir/area_engine.rs", "scene_ir/paperspace_measure.rs")
    )
    stitch = code("scene_ir/stitch.rs")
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
                     r"extract_cycles_from_open_segments_local(?:_with_limits)?)\b", code(name)):
            errors.append(f"[P2-AREA-ADAPTER] {name} must consume the scene area API")
    return errors


def check_p2() -> list[str]:
    errors = check_area_paths(SRC_ROOT)
    kernel_toml = KERNEL_CRATE_ROOT / "Cargo.toml"
    if not kernel_toml.is_file():
        errors.append("[P2-KERNEL] rust/crates/cad-kernel/Cargo.toml does not exist")
    else:
        toml_text = kernel_toml.read_text(encoding="utf-8")
        for forbidden in ("cad-plugin-api", "cad-enablers", "cad-standards", "cad-sidecar", "maiyulao-cad"):
            if re.search(rf"(?m)^\s*{re.escape(forbidden)}\s*=", toml_text):
                errors.append(f"[P2-KERNEL-DEP] rust/crates/cad-kernel/Cargo.toml must not depend on `{forbidden}`")
    lib_lines = len((SRC_ROOT / "lib.rs").read_text(encoding="utf-8").splitlines())
    if lib_lines > 6000:
        errors.append(f"[P2-MONOLITH] rust/cadpeek_rs/src/lib.rs has {lib_lines} lines > 6000")
    scene_ir_lines = len((SRC_ROOT / "scene_ir.rs").read_text(encoding="utf-8").splitlines())
    if scene_ir_lines > 2000:
        errors.append(f"[P2-SCENE-IR-RATCHET] rust/cadpeek_rs/src/scene_ir.rs has {scene_ir_lines} lines > 2000 (monotonic split ratchet)")
    insert_files = []
    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or sp.endswith("dws_importer.rs") or sp.endswith("lib_tests.rs") or p.name == "tests.rs":
            continue
        if any("EntityType::Insert(" in code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))):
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
        prod_lines = strip_tests_and_comments(p.read_text(encoding="utf-8"))
        is_expander = rel == "rust/crates/cad-kernel/src/expander.rs"
        is_block_create_validator = rel == "rust/cadpeek_rs/src/drawing/document.rs"
        for ln, code in prod_lines:
            if not is_expander:
                if minsert_loop_re.search(code):
                    errors.append(f"[P2-MINSERT-LOOP] {rel}:{ln} hand-rolls clamped MINSERT loop outside expander.rs")
                if raw_blk_lookup_re.search(code):
                    errors.append(f"[P2-INSERT-BLOCK-LOOKUP] {rel}:{ln} bypasses cad_kernel::resolve_insert_block")
                if handrolled_mat_re.search(code):
                    errors.append(f"[P2-HANDROLLED-INSERT-MAT] {rel}:{ln} hand-rolls 2D INSERT affine matrix outside cad-kernel")
                if not is_block_create_validator and handrolled_depth_re.search(code):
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
            prod_text = "\n".join(code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")))
            if "evaluate_entity_annotative_mat2d" not in prod_text and "evaluate_entity_annotative_shift" not in prod_text:
                errors.append(f"[P2-PARITY-ANNO] {rel} must consume scene_ir::evaluate_entity_annotative_mat2d")
            if ".world_polygon_for_insert(" in prod_text:
                errors.append(f"[P2-PARITY-XCLIP] {rel} must not reuse cell (0, 0) for an array")

    # XCLIP follows each cell's geometry transform. Block and paper annotations
    # have separate root traversals and a shared nested traversal.
    for rel, transforms in {
        "scene_ir.rs": ("child_world.apply_xy",),
        "rich_ir/normalize.rs": ("sub_mat.apply",),
        "inspect_engine.rs": ("affine_apply(next_mat", "cell.mat4.apply_xy", "cell.mat4.apply_xy"),
    }.items():
        source = (SRC_ROOT / rel).read_text(encoding="utf-8")
        code = "".join(line for _, line in strip_tests_and_comments(source))
        compact = "".join(code.split())
        for transform in sorted(set(transforms)):
            if compact.count("clip.placed(|x,y|" + transform) < transforms.count(transform):
                errors.append(f"[P2-PARITY-XCLIP] {rel} missing per-cell XClipPoly::placed via {transform}")

    # Anti-bypass Cut 1 guards: forbid resurrection of XClipMap or duplicate PaperSpace viewport math
    for p in sorted((REPO / "rust").rglob("*.rs")):
        sp = p.as_posix()
        if "/tests/" in sp or "/target/" in sp or sp.endswith("lib_tests.rs") or p.name == "tests.rs":
            continue
        rel = p.relative_to(REPO).as_posix()
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if re.search(r"\bstruct\s+XClipMap\b", code):
                errors.append(f"[P2-NO-XCLIPMAP] {rel}:{ln} resurrects legacy XClipMap (must use scene_ir::XClipIndex)")
            if rel != "rust/cadpeek_rs/src/scene_ir/viewport_anno.rs" and "vp.view_target.x + vp.view_center.x" in code:
                errors.append(f"[P2-SINGLE-VIEWPORT] {rel}:{ln} duplicates PaperSpace viewport matrix math outside scene_ir/viewport_anno.rs")

    # Anti-bypass plugin-wiring guard: all 6 core plugin capabilities must be invoked in production cadpeek_rs
    prod_cadpeek_blob = "\n".join(
        "\n".join(code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")))
        for p in sorted(SRC_ROOT.rglob("*.rs"))
        if p.name != "lib_tests.rs"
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
    for rel in ("scene_ir.rs", "geometry_core.rs", "rich_ir/normalize.rs", "domains/arrow_attr.rs"):
        p = SRC_ROOT / rel
        if p.exists():
            prod_text = "\n".join(code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")))
            if "entity_geom::leader::extract_multileader" not in prod_text:
                errors.append(
                    f"[P2-SINGLE-MULTILEADER] {rel} must consume crate::entity_geom::leader::extract_multileader"
                )

    # Single-source Dimension geometry parity guard (Phase 2.2):
    # both inspect (dimensions_scale) and query (scene_ir) must share entity_geom::dimension.
    for rel in ("dimensions_scale.rs", "scene_ir.rs"):
        p = SRC_ROOT / rel
        if p.exists():
            prod_text = "\n".join(code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")))
            if "entity_geom::dimension::extract_dimension_geometry" not in prod_text:
                errors.append(
                    f"[P2-SINGLE-DIMENSION-GEOM] {rel} must consume crate::entity_geom::dimension::extract_dimension_geometry"
                )

    # Single-source Hatch structured metadata guard (Phase 2.3):
    hatch_prod = "\n".join(
        code
        for rel in ("scene_ir.rs", "scene_ir/types.rs")
        if (SRC_ROOT / rel).exists()
        for _, code in strip_tests_and_comments((SRC_ROOT / rel).read_text(encoding="utf-8"))
    )
    if "entity_geom::hatch::extract_hatch_geometry" not in hatch_prod:
        errors.append(
            "[P2-SINGLE-HATCH-GEOM] scene_ir must consume crate::entity_geom::hatch::extract_hatch_geometry"
        )

    # Single-source solid_mask / conic / polyline parity guards (Direction 3):
    for mod_name in ("solid_mask", "conic", "polyline"):
        needle = f"entity_geom::{mod_name}::"
        for rel in ("scene_ir.rs", "rich_ir/normalize.rs"):
            p = SRC_ROOT / rel
            if p.exists():
                prod_text = "\n".join(code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")))
                if needle not in prod_text:
                    errors.append(
                        f"[P2-SINGLE-ENTITY-GEOM] {rel} must consume crate::{needle}*"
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
        for p in sorted(SRC_ROOT.rglob("*.rs"))
    )
    if total_tma > 146:
        errors.append(
            f"[P2-TMA-RATCHET] rust/cadpeek_rs/src has {total_tma} clippy::too_many_arguments > 146 (monotonic ratchet)"
        )

    # Monotonic god-function decomposition ratchets (Directions 2 & 3 + Nail 2):
    for rel, fn_name, max_lines in (
        ("inspect_engine.rs", "inspect_with_rows", 260),
        ("rich_ir/normalize.rs", "emit_entity", 220),
        ("scene_ir.rs", "visit_leaf_entity", 80),
    ):
        p = SRC_ROOT / rel
        if p.exists():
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
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name in ("lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs"):
            continue
        for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if mat_struct_re.search(code):
                mat_defs.append(f"{p.relative_to(SRC_ROOT).as_posix()}:{ln}")
    if mat_defs:
        errors.append(
            f"[P2-SINGLE-MAT2D] rust/cadpeek_rs/src must not define struct SceneMat2D/Mat2D (must re-export cad_kernel::KernelMat2D), found {mat_defs}"
        )
    kernel_mat2d_path = KERNEL_CRATE_ROOT / "src/mat2d.rs"
    if not kernel_mat2d_path.exists() or not any(
        re.search(r"\bpub\s+struct\s+KernelMat2D\b", code)
        for _, code in strip_tests_and_comments(kernel_mat2d_path.read_text(encoding="utf-8"))
    ):
        errors.append("[P2-SINGLE-MAT2D] rust/crates/cad-kernel/src/mat2d.rs must define `pub struct KernelMat2D`")

    # Wave 3 + Wave 4 Track 4 permanent ratchets:
    # 1) All 3 scene/inspect/render pipelines must consume `cad_kernel::expander::SceneWalker`.
    for pipe_name, rels in (
        ("scene_ir", ("scene_ir.rs", "scene_ir/model_vp_cache.rs")),
        ("rich_ir", ("rich_ir/normalize.rs",)),
        ("inspect_engine", ("inspect_engine.rs", "inspect_engine/walk_bridge.rs")),
    ):
        prod_blob = "\n".join(
            code
            for rel in rels
            if (SRC_ROOT / rel).exists()
            for _, code in strip_tests_and_comments((SRC_ROOT / rel).read_text(encoding="utf-8"))
        )
        if "cad_kernel::expander" not in prod_blob or "SceneWalker::new(" not in prod_blob:
            errors.append(
                f"[P2-SCENE-WALKER-UNIFIED] {pipe_name} ({', '.join(rels)}) must consume cad_kernel::expander::SceneWalker"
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
    gc_path = SRC_ROOT / "geometry_core.rs"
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
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name in ("lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs"):
            continue
        hits = [
            ln
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
            if raw_tuple_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-NO-RAW-78-TUPLES] {p.relative_to(SRC_ROOT).as_posix()} reintroduced raw 7/8-element tuple at lines {hits[:5]}"
            )

    # Global zero production .unwrap() gate across rust/cadpeek_rs/src (Nails 1-3):
    unwrap_test_only = {"lib_tests.rs", "tests.rs", "layer_probe.rs", "mixed_gap_tests.rs"}
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name in unwrap_test_only:
            continue
        hits = [
            ln
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
            if ".unwrap()" in code
        ]
        if hits:
            errors.append(
                f"[P2-ZERO-PROD-UNWRAP] {p.relative_to(SRC_ROOT).as_posix()} contains production .unwrap() at lines {hits[:5]}"
            )

    # Wave 1 permanent architecture ratchets (#189, #190, #192):
    # 1) Zero RulePack thread_local! implicit global state:
    tls_ban_re = re.compile(r"\b(?:ACTIVE_RULE_PACK|enter_active_rule_pack|ActiveRulePackGuard)\b")
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name in unwrap_test_only:
            continue
        hits = [
            ln
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
            if tls_ban_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-ZERO-RULEPACK-TLS] {p.relative_to(SRC_ROOT).as_posix()} resurrects RulePack TLS at lines {hits[:5]}"
            )

    # 2) Single production writeback gate (only writeback/ may invoke DwgWriter/DxfWriter write_to*):
    writer_re = re.compile(r"DwgWriter::write_to|DxfWriter::new\([^)]*\)\.write_to")
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        rel = p.relative_to(SRC_ROOT).as_posix()
        if p.name in unwrap_test_only or rel.startswith("writeback/"):
            continue
        hits = [
            ln
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
            if writer_re.search(code)
        ]
        if hits:
            errors.append(
                f"[P2-SINGLE-WRITEBACK-GATE] {rel} bypasses writeback/ transaction gate at lines {hits[:5]}"
            )

    # 3) Single-source curve/bulge/conic kernel guards:
    shallow_src = (SRC_ROOT / "scene_ir/shallow.rs").read_text(encoding="utf-8")
    if "cad_kernel::curves::shallow" not in shallow_src:
        errors.append("[P2-SINGLE-CURVE-KERNEL] scene_ir/shallow.rs must delegate to cad_kernel::curves::shallow")
    tarch_bin_prod = "\n".join(
        code for _, code in strip_tests_and_comments((SRC_ROOT / "domains/tarch_binary.rs").read_text(encoding="utf-8"))
    )
    if "cad_kernel::curves::" not in tarch_bin_prod:
        errors.append("[P2-SINGLE-CURVE-KERNEL] domains/tarch_binary.rs must consume cad_kernel::curves")
    wcs_view_prod = "\n".join(
        code for _, code in strip_tests_and_comments((SRC_ROOT / "wcs_view.rs").read_text(encoding="utf-8"))
    )
    if "project_circle" not in wcs_view_prod or "0.25).tan()" in wcs_view_prod:
        errors.append("[P2-SINGLE-CURVE-KERNEL] wcs_view.rs must use project_circle without tan(sweep/4) singularity")

    # 4) Wave 2 permanent ratchets (#195, #196, #198):
    # 4a) v7_bridge.rs is physically deleted and forbidden from returning:
    v7_path = SRC_ROOT / "v7_bridge.rs"
    if v7_path.exists():
        errors.append("[P2-NO-V7-BRIDGE] rust/cadpeek_rs/src/v7_bridge.rs must not exist")
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name in unwrap_test_only:
            continue
        hits = [
            ln
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
            if "v7_bridge" in code
        ]
        if hits:
            errors.append(
                f"[P2-NO-V7-BRIDGE] {p.relative_to(SRC_ROOT).as_posix()} references deleted v7_bridge at lines {hits[:5]}"
            )

    # 4b) Domains must not import i_overlay directly (must route through scene_ir::overlay_ops):
    ioverlay_re = re.compile(r"\buse\s+i_overlay\b|\bi_overlay::")
    for p in sorted((SRC_ROOT / "domains").rglob("*.rs")):
        hits = [
            ln
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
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
                for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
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
    for rel in ("domains/titleblock.rs", "domains/mcad.rs", "domains/aec.rs"):
        p = SRC_ROOT / rel
        if not p.exists():
            continue
        prod = "\n".join(code for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")))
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
    for p in sorted(SRC_ROOT.rglob("*.rs")):
        if p.name in unwrap_test_only:
            continue
        for _, code in strip_tests_and_comments(p.read_text(encoding="utf-8")):
            if "clippy::too_many_arguments" in code:
                tma_count += 1
    if tma_count > max_tma_budget:
        errors.append(
            f"[P2-TMA-BUDGET-RATCHET] production clippy::too_many_arguments={tma_count} > {max_tma_budget}"
        )

    # 5c) Wave 4 T1A/T1B permanent ratchet: zero post-hoc `.as_object_mut(` JSON patching
    # across the 5 primary response-assembly modules (only `json_projection.rs` handles --fields/--budget-tokens).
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
            for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
            if ".as_object_mut(" in code
        ]
        if hits:
            errors.append(
                f"[P2-ZERO-JSON-PATCHING] {rel} reintroduced post-hoc .as_object_mut( at lines {hits[:5]}"
            )

    domains_mod = SRC_ROOT / "domains/mod.rs"
    if domains_mod.exists():
        dom_hits = [
            ln
            for ln, code in strip_tests_and_comments(domains_mod.read_text(encoding="utf-8"))
            if ".as_object_mut(" in code
        ]
        if len(dom_hits) > 4:
            errors.append(
                f"[P2-ZERO-JSON-PATCHING] domains/mod.rs .as_object_mut( count={len(dom_hits)} > 4 (legacy compat cap)"
            )

    # 5d) Wave 4 T4/T2B permanent ratchet: zero raw `[f64; 6]` affine arrays in production code
    # (only `cad-kernel/{mat2d,transform}.rs` array bridges and non-matrix `const ...: [f64; 6]` tables are allowed).
    raw_mat6_re = re.compile(r"\[f64;\s*6\]")
    const_mat6_re = re.compile(r"\bconst\s+[A-Z0-9_]+\s*:\s*\[f64;\s*6\]")
    for scan_root in (SRC_ROOT, kernel_src):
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
                for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
                if raw_mat6_re.search(code) and not const_mat6_re.search(code)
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
            raw_text = re.sub(
                r"/\*.*?\*/",
                lambda m: "\n" * m.group(0).count("\n"),
                p.read_text(encoding="utf-8"),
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
    domains_dir = SRC_ROOT / "domains"
    if domains_dir.is_dir():
        for p in sorted(domains_dir.rglob("*.rs")):
            if p.name in domain_raw_doc_allowlist:
                continue
            rel_str = p.relative_to(REPO).as_posix()
            hits = [
                ln
                for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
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
        "rust/cadpeek_rs/src/cli_schema.rs",
        "rust/cadpeek_rs/src/runtime_report.rs",
        "rust/cadpeek_rs/src/command_dispatch.rs",
        "rust/cadpeek_rs/src/pyo3_bindings.rs",
        "rust/cadpeek_rs/src/lib_tests.rs",
    }
    mcp_tok_re = re.compile(r"\bmcp_stdio\b")
    for scan_root in (SRC_ROOT, REPO / "rust/crates"):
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
                for ln, code in strip_tests_and_comments(p.read_text(encoding="utf-8"))
                if mcp_tok_re.search(code)
            ]
            if hits:
                errors.append(
                    f"[P2-ZERO-MCP-BACKEDGE] {rel_str} references L5 `mcp_stdio` from lower layer at lines {hits[:5]} (use cad_kernel::request_ctx)"
                )

    return errors


def main() -> int:
    ap = argparse.ArgumentParser(description="R1 automated architecture & hygiene CI gate")
    ap.add_argument("--phase", choices=("p0", "p1", "p2"), default="p0")
    ap.add_argument("--check-binary", action="store_true", help="Also enforce <= 24.0 MiB release binary size")
    ap.add_argument("--binary", type=Path, default=DEFAULT_BIN)
    args = ap.parse_args()

    errors = check_p0(args.check_binary, args.binary)
    if args.phase in ("p1", "p2"):
        errors.extend(check_p1())
    if args.phase == "p2":
        errors.extend(check_p2())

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
        size_msg = f"; release binary={sz:,} bytes ({sz / (1024 * 1024):.2f} MiB <= 24.00 MiB)"
    print(f"ARCHITECTURE GATE ({args.phase.upper()}) PASSED (0 violations{size_msg})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
