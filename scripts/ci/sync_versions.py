#!/usr/bin/env python3
"""Single-source-of-truth version & release-checksum synchronization checker/updater.

Tier A (Source & Plugin Manifests — MUST all equal `rust/cadpeek_rs/Cargo.toml` package.version):
  1.  rust/cadpeek_rs/Cargo.toml
  2.  rust/crates/cad-kernel/Cargo.toml
  3.  rust/crates/cad-plugin-api/Cargo.toml
  4.  rust/crates/cad-shx/Cargo.toml
  5.  rust/crates/cad-render-assets/Cargo.toml
  6.  rust/crates/cad-runtime/Cargo.toml
  7.  rust/crates/cad-enablers/Cargo.toml
  8.  rust/crates/cad-standards/Cargo.toml
  9.  rust/crates/cad-sidecar/Cargo.toml
  10. rust/crates/cad-scene-ir/Cargo.toml
  11. rust/crates/cad-vm/Cargo.toml
  12. rust/crates/cad-json-projection/Cargo.toml
  13. rust/crates/cad-web/Cargo.toml
  14. pyproject.toml
  15. rust/cadpeek_rs/pyproject.toml
  16. package.json
  17. server.json (top-level `version`)
  18. gemini-extension.json
  19. .claude-plugin/plugin.json
  20. .claude-plugin/marketplace.json (`plugins[0].version`)
  21. .codex-plugin/plugin.json
  22. .cursor-plugin/plugin.json

Tier B (Published Release Binary Installers & Pinned SHA-256 Checksums):
  1. Formula/maiyulao-cad.rb
  2. install.sh (FALLBACK_VERSION + 7 builtin SHA-256 entries incl. windows-x86_64-win7)
  3. install.ps1 ($FallbackVersion + 7 builtin SHA-256 entries incl. windows-x86_64-win7)
  4. npm/scripts/postinstall.js (latest key in BUILTIN_SHA256 + 7 entries incl. windows-x86_64-win7)
  5. server.json (`packages[0].identifier` release tag)

Usage:
  python3 scripts/ci/sync_versions.py --check
  python3 scripts/ci/sync_versions.py --check --require-tag-match
  python3 scripts/ci/sync_versions.py --bump 11.2.0
  python3 scripts/ci/sync_versions.py --bump minor        # major | minor | patch
  python3 scripts/ci/sync_versions.py --sync-release-sha256 dist/SHA256SUMS.txt --version 11.1.0
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SEMVER_RE = re.compile(r"^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
# Strict SemVer 2.0.0 grammar (https://semver.org/#backusnaur-form-grammar-for-valid-semver-versions).
STRICT_SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)
BUMP_KINDS = ("major", "minor", "patch")

CARGO_MANIFESTS = [
    "rust/cadpeek_rs/Cargo.toml",
    "rust/crates/cad-kernel/Cargo.toml",
    "rust/crates/cad-plugin-api/Cargo.toml",
    "rust/crates/cad-shx/Cargo.toml",
    "rust/crates/cad-render-assets/Cargo.toml",
    "rust/crates/cad-runtime/Cargo.toml",
    "rust/crates/cad-enablers/Cargo.toml",
    "rust/crates/cad-standards/Cargo.toml",
    "rust/crates/cad-sidecar/Cargo.toml",
    "rust/crates/cad-scene-ir/Cargo.toml",
    "rust/crates/cad-vm/Cargo.toml",
    "rust/crates/cad-json-projection/Cargo.toml",
    "rust/crates/cad-web/Cargo.toml",
]

PYPROJECT_MANIFESTS = [
    "pyproject.toml",
    "rust/cadpeek_rs/pyproject.toml",
]

JSON_TOP_VERSION_MANIFESTS = [
    "package.json",
    "server.json",
    "gemini-extension.json",
    "lhm.plugin.json",
    ".claude-plugin/plugin.json",
    ".codex-plugin/plugin.json",
    ".cursor-plugin/plugin.json",
]

CLAUDE_MARKETPLACE_MANIFEST = ".claude-plugin/marketplace.json"

TIER_B_INSTALLER_FILES = [
    "Formula/maiyulao-cad.rb",
    "install.sh",
    "install.ps1",
    "npm/scripts/postinstall.js",
]

# Single source of truth for every manifest/installer file managed by this script.
ALL_MANAGED_FILES = [
    *CARGO_MANIFESTS,
    *PYPROJECT_MANIFESTS,
    *JSON_TOP_VERSION_MANIFESTS,
    CLAUDE_MARKETPLACE_MANIFEST,
    *TIER_B_INSTALLER_FILES,
]

ALL_TARGETS = [
    ("android-aarch64", "tar.gz"),
    ("darwin-arm64", "tar.gz"),
    ("darwin-x86_64", "tar.gz"),
    ("linux-aarch64", "tar.gz"),
    ("linux-x86_64", "tar.gz"),
    ("windows-x86_64", "zip"),
    ("windows-x86_64-win7", "zip"),
]

BREW_TARGETS = [
    ("darwin-arm64", "tar.gz"),
    ("darwin-x86_64", "tar.gz"),
    ("linux-aarch64", "tar.gz"),
    ("linux-x86_64", "tar.gz"),
]


def _semver_tuple(version: str) -> tuple[int, int, int]:
    core = version.lstrip("v").split("-", 1)[0].split("+", 1)[0]
    parts = [int(p) for p in core.split(".")[:3]]
    while len(parts) < 3:
        parts.append(0)
    return (parts[0], parts[1], parts[2])


def parse_semver(version: str) -> tuple[tuple[int, int, int], tuple[str, ...]]:
    """Parse a strict SemVer 2.0.0 string into (core, prerelease identifiers). Build metadata is dropped."""
    m = STRICT_SEMVER_RE.match(version)
    if not m:
        raise ValueError(f"Invalid SemVer 2.0.0 version: {version!r}")
    core = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
    pre = tuple(m.group(4).split(".")) if m.group(4) else ()
    return core, pre


def compare_semver(a: str, b: str) -> int:
    """SemVer 2.0.0 section 11 precedence: -1 if a < b, 0 if equal precedence, 1 if a > b."""
    (ca, pa), (cb, pb) = parse_semver(a), parse_semver(b)
    if ca != cb:
        return -1 if ca < cb else 1
    if pa == pb:
        return 0
    if not pa:  # a normal release has higher precedence than any prerelease of the same core
        return 1
    if not pb:
        return -1
    for ia, ib in zip(pa, pb):
        if ia == ib:
            continue
        na, nb = ia.isdigit(), ib.isdigit()
        if na and nb:
            return -1 if int(ia) < int(ib) else 1
        if na != nb:  # numeric identifiers have lower precedence than alphanumeric ones
            return -1 if na else 1
        return -1 if ia < ib else 1
    return -1 if len(pa) < len(pb) else 1


def next_semver(current: str, kind: str) -> str:
    """Next release for a bump kind; a prerelease graduates to its own core when that core already matches."""
    if kind not in BUMP_KINDS:
        raise ValueError(f"Unknown bump kind {kind!r}; expected one of {BUMP_KINDS}")
    (major, minor, patch), pre = parse_semver(current)
    if kind == "major":
        return f"{major}.0.0" if pre and minor == 0 and patch == 0 else f"{major + 1}.0.0"
    if kind == "minor":
        return f"{major}.{minor}.0" if pre and patch == 0 else f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch}" if pre else f"{major}.{minor}.{patch + 1}"


def successor_error(current: str, new: str) -> str | None:
    """Return why `new` is not a valid SemVer successor of `current`, or None when it is.

    Rules come straight from SemVer 2.0.0: the new version must have strictly higher precedence
    (section 11), and bumping major/minor must reset the lower components to 0 (sections 7 & 8).
    Skipping numbers (13.5.0 -> 13.7.0) and prereleases (14.0.0-rc.1) stay allowed.
    """
    try:
        cur_core, _ = parse_semver(current)
        new_core, _ = parse_semver(new)
    except ValueError as exc:
        return str(exc)
    if compare_semver(new, current) <= 0:
        return f"{new} does not have higher SemVer precedence than current version {current}"
    if new_core[0] > cur_core[0] and new_core[1:] != (0, 0):
        return f"major bump {current} -> {new} must reset minor and patch to 0 (expected {new_core[0]}.0.0)"
    if new_core[0] == cur_core[0] and new_core[1] > cur_core[1] and new_core[2] != 0:
        return f"minor bump {current} -> {new} must reset patch to 0 (expected {new_core[0]}.{new_core[1]}.0)"
    return None


def release_targets(version: str, targets: list[tuple[str, str]]) -> list[tuple[str, str]]:
    """Intel macOS binaries were omitted in 11.2.1; Win7 legacy zip began in 11.3.0."""
    out = list(targets)
    if version == "11.2.1":
        out = [pair for pair in out if pair[0] != "darwin-x86_64"]
    if _semver_tuple(version) < (11, 3, 0):
        out = [pair for pair in out if pair[0] != "windows-x86_64-win7"]
    return out


def _read_toml_package_version(path: Path) -> str:
    in_pkg = False
    for line in path.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if s.startswith("["):
            in_pkg = s in ("[package]", "[project]")
            continue
        if in_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', s)
            if m:
                return m.group(1)
    raise ValueError(f"Could not locate package/project version in {path}")


def _write_toml_package_version(path: Path, new_ver: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    in_pkg = False
    replaced = False
    out = []
    for line in lines:
        s = line.strip()
        if s.startswith("["):
            in_pkg = s in ("[package]", "[project]")
        elif in_pkg and not replaced and re.match(r'^version\s*=\s*"[^"]+"', s):
            line = re.sub(r'version\s*=\s*"[^"]+"', f'version = "{new_ver}"', line, count=1)
            replaced = True
        out.append(line)
    if not replaced:
        raise ValueError(f"Failed to update version in {path}")
    path.write_text("".join(out), encoding="utf-8")


def _extract_tier_b() -> tuple[dict[str, str], dict[str, dict[str, str]], list[str]]:
    errors: list[str] = []
    versions: dict[str, str] = {}
    checksums: dict[str, dict[str, str]] = {}

    # 1. Formula/maiyulao-cad.rb
    rb_text = (REPO / "Formula/maiyulao-cad.rb").read_text(encoding="utf-8")
    m = re.search(r'^\s*version\s+"([^"]+)"', rb_text, re.M)
    if not m:
        errors.append("Formula/maiyulao-cad.rb: missing `version \"...\"`")
    else:
        fv = m.group(1)
        versions["Formula/maiyulao-cad.rb"] = fv
        rb_sums: dict[str, str] = {}
        for tgt, ext in release_targets(fv, BREW_TARGETS):
            asset = f"maiyulao-cad-v{fv}-{tgt}.{ext}"
            pat = re.compile(
                rf'url\s+"https://github\.com/daugf2527/maiyulao-cad/releases/download/v{re.escape(fv)}/{re.escape(asset)}"\s*\n\s*sha256\s+"([0-9a-f]{{64}})"'
            )
            mm = pat.search(rb_text)
            if not mm:
                errors.append(f"Formula/maiyulao-cad.rb: missing URL/sha256 for {asset}")
            else:
                rb_sums[asset] = mm.group(1)
        checksums["Formula/maiyulao-cad.rb"] = rb_sums

    # 2. install.sh
    sh_text = (REPO / "install.sh").read_text(encoding="utf-8")
    m = re.search(r'^FALLBACK_VERSION="v?([^"]+)"', sh_text, re.M)
    if not m:
        errors.append("install.sh: missing FALLBACK_VERSION")
    else:
        sv = m.group(1)
        versions["install.sh"] = sv
        sh_sums: dict[str, str] = {}
        for tgt, ext in release_targets(sv, ALL_TARGETS):
            asset = f"maiyulao-cad-v{sv}-{tgt}.{ext}"
            pat = re.compile(
                rf'v{re.escape(sv)}:{re.escape(asset)}\)\s*\n\s*printf\s+\'%s\'\s+"([0-9a-f]{{64}})"'
            )
            mm = pat.search(sh_text)
            if not mm:
                errors.append(f"install.sh: missing builtin sha256 for {asset}")
            else:
                sh_sums[asset] = mm.group(1)
        checksums["install.sh"] = sh_sums

    # 3. install.ps1
    ps_text = (REPO / "install.ps1").read_text(encoding="utf-8")
    m = re.search(r'^\$FallbackVersion\s*=\s*"v?([^"]+)"', ps_text, re.M)
    if not m:
        errors.append("install.ps1: missing $FallbackVersion")
    else:
        pv = m.group(1)
        versions["install.ps1"] = pv
        ps_sums: dict[str, str] = {}
        for tgt, ext in release_targets(pv, ALL_TARGETS):
            asset = f"maiyulao-cad-v{pv}-{tgt}.{ext}"
            pat = re.compile(rf'"{re.escape(asset)}"\s*=\s*"([0-9a-f]{{64}})"')
            mm = pat.search(ps_text)
            if not mm:
                errors.append(f"install.ps1: missing builtin sha256 for {asset}")
            else:
                ps_sums[asset] = mm.group(1)
        checksums["install.ps1"] = ps_sums

    # 4. npm/scripts/postinstall.js
    js_text = (REPO / "npm/scripts/postinstall.js").read_text(encoding="utf-8")
    m_block = re.search(r'const BUILTIN_SHA256 = \{\s*\n\s*"([^"]+)":\s*\{([^}]+)\}', js_text, re.S)
    if not m_block:
        errors.append("npm/scripts/postinstall.js: missing BUILTIN_SHA256 top entry")
    else:
        jv = m_block.group(1)
        body = m_block.group(2)
        versions["npm/scripts/postinstall.js"] = jv
        js_sums: dict[str, str] = {}
        for tgt, ext in release_targets(jv, ALL_TARGETS):
            asset = f"maiyulao-cad-v{jv}-{tgt}.{ext}"
            pat = re.compile(rf'"{re.escape(asset)}":\s*\n?\s*"([0-9a-f]{{64}})"')
            mm = pat.search(body)
            if not mm:
                errors.append(f"npm/scripts/postinstall.js: missing builtin sha256 for {asset}")
            else:
                js_sums[asset] = mm.group(1)
        checksums["npm/scripts/postinstall.js"] = js_sums

    # 5. server.json mcpb release URL
    srv = json.loads((REPO / "server.json").read_text(encoding="utf-8"))
    pkgs = srv.get("packages") or []
    if pkgs and isinstance(pkgs[0].get("identifier"), str):
        m = re.search(r"/releases/download/v([^/]+)/maiyulao-cad-([^/]+)\.mcpb$", pkgs[0]["identifier"])
        if m and m.group(1) == m.group(2):
            versions["server.json[mcpb]"] = m.group(1)
        else:
            errors.append(f"server.json: unexpected mcpb identifier URL: {pkgs[0].get('identifier')}")

    return versions, checksums, errors


def check_versions(require_tag_match: bool = False) -> int:
    errors: list[str] = []
    canonical = _read_toml_package_version(REPO / "rust/cadpeek_rs/Cargo.toml")
    if not SEMVER_RE.match(canonical):
        errors.append(f"Invalid canonical semver in rust/cadpeek_rs/Cargo.toml: {canonical!r}")

    tier_a: dict[str, str] = {}
    for rel in CARGO_MANIFESTS:
        tier_a[rel] = _read_toml_package_version(REPO / rel)
    for rel in PYPROJECT_MANIFESTS:
        tier_a[rel] = _read_toml_package_version(REPO / rel)

    for rel in JSON_TOP_VERSION_MANIFESTS:
        data = json.loads((REPO / rel).read_text(encoding="utf-8"))
        tier_a[rel] = str(data.get("version", ""))

    claude_mkt = json.loads((REPO / CLAUDE_MARKETPLACE_MANIFEST).read_text(encoding="utf-8"))
    tier_a[CLAUDE_MARKETPLACE_MANIFEST] = str((claude_mkt.get("plugins") or [{}])[0].get("version", ""))

    for rel, ver in tier_a.items():
        if ver != canonical:
            errors.append(f"Tier-A mismatch: {rel} has {ver!r}, expected {canonical!r}")

    tier_b_vers, tier_b_sums, b_errs = _extract_tier_b()
    errors.extend(b_errs)

    unique_b = sorted(set(tier_b_vers.values()))
    if len(unique_b) != 1:
        errors.append(f"Tier-B installer versions disagree: {tier_b_vers}")
    else:
        b_ver = unique_b[0]
        if require_tag_match and b_ver != canonical:
            errors.append(
                f"Tag release mismatch: Tier-B installers point to v{b_ver} but Tier-A source version is {canonical}"
            )
        # Cross-verify SHA-256 identity across all Tier-B installers
        ref_sums = tier_b_sums.get("install.sh", {})
        for src_name, sums in tier_b_sums.items():
            for asset, digest in sums.items():
                if not HEX64_RE.match(digest):
                    errors.append(f"{src_name}: invalid sha256 for {asset}: {digest!r}")
                elif asset in ref_sums and ref_sums[asset] != digest:
                    errors.append(
                        f"SHA-256 mismatch for {asset}: install.sh={ref_sums[asset][:12]} vs {src_name}={digest[:12]}"
                    )

    if errors:
        print("VERSION SYNC CHECK FAILED:", file=sys.stderr)
        for e in errors:
            print(f"  - {e}", file=sys.stderr)
        return 1

    print(
        f"VERSION SYNC OK: Tier-A ({len(tier_a)} manifests) == {canonical}; "
        f"Tier-B ({len(tier_b_vers)} installers/assets) == v{unique_b[0]} (all SHA-256 verified)"
    )
    return 0


def bump_tier_a(new_ver: str, force: bool = False) -> int:
    current = _read_toml_package_version(REPO / "rust/cadpeek_rs/Cargo.toml")
    if new_ver in BUMP_KINDS:
        try:
            new_ver = next_semver(current, new_ver)
        except ValueError as exc:
            print(f"Cannot compute next version from {current!r}: {exc}", file=sys.stderr)
            return 2
    if not STRICT_SEMVER_RE.match(new_ver):
        print(f"Invalid semver: {new_ver!r}", file=sys.stderr)
        return 2
    err = None if force else successor_error(current, new_ver)
    if err:
        print(f"Refusing bump: {err}. Use --force only to repair a mistaken bump.", file=sys.stderr)
        return 2
    for rel in [*CARGO_MANIFESTS, *PYPROJECT_MANIFESTS]:
        _write_toml_package_version(REPO / rel, new_ver)
    for rel in JSON_TOP_VERSION_MANIFESTS:
        p = REPO / rel
        data = json.loads(p.read_text(encoding="utf-8"))
        data["version"] = new_ver
        p.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    cm = REPO / CLAUDE_MARKETPLACE_MANIFEST
    cm_data = json.loads(cm.read_text(encoding="utf-8"))
    cm_data["plugins"][0]["version"] = new_ver
    cm.write_text(json.dumps(cm_data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"Bumped all {len(CARGO_MANIFESTS) + len(PYPROJECT_MANIFESTS) + len(JSON_TOP_VERSION_MANIFESTS) + 1} Tier-A manifests to {new_ver}")
    return check_versions(require_tag_match=False)


def sync_release_sha256(sums_path: Path, ver: str) -> int:
    ver = ver.lstrip("v")
    if not SEMVER_RE.match(ver):
        print(f"Invalid semver: {ver!r}", file=sys.stderr)
        return 2
    sums: dict[str, str] = {}
    for line in sums_path.read_text(encoding="utf-8").splitlines():
        parts = line.strip().split()
        if len(parts) >= 2 and HEX64_RE.match(parts[0].lower()):
            sums[Path(parts[-1]).name] = parts[0].lower()

    required = [f"maiyulao-cad-v{ver}-{t}.{e}" for t, e in release_targets(ver, ALL_TARGETS)]
    missing = [a for a in required if a not in sums]
    if missing:
        print(f"Missing release assets in {sums_path}: {missing}", file=sys.stderr)
        return 1

    # 1. Update Formula/maiyulao-cad.rb
    rb_p = REPO / "Formula/maiyulao-cad.rb"
    rb_text = rb_p.read_text(encoding="utf-8")
    if ver != "11.2.1":
        rb_text = rb_text.replace('      version "11.1.0"\n', "")
    rb_text = re.sub(r'^(\s*version\s+)"[^"]+"', rf'\1"{ver}"', rb_text, count=1, flags=re.M)
    unrendered: list[str] = []
    for tgt, ext in release_targets(ver, BREW_TARGETS):
        asset = f"maiyulao-cad-v{ver}-{tgt}.{ext}"
        rb_text, n = re.subn(
            # The version segments must accept SemVer prerelease/build suffixes
            # (v14.1.0-rc.1): `[^-]+` stopped at the first `-`, so a Formula
            # that main last synced to an rc was never re-rendered for the
            # following stable tag (URLs and sha256 kept pointing at the rc).
            rf'(url\s+"https://github\.com/daugf2527/maiyulao-cad/releases/download/)v[^/"\s]+/maiyulao-cad-v[^/"\s]+-{re.escape(tgt)}\.{re.escape(ext)}("\s*\n\s*sha256\s+)"[0-9a-f]{{64}}"',
            rf'\1v{ver}/{asset}\2"{sums[asset]}"',
            rb_text,
        )
        if n != 1:
            unrendered.append(f"{tgt} ({n} url/sha256 blocks matched)")
    if unrendered:
        # Never write a Formula whose `version` moved but whose URLs did not.
        print(f"Formula/maiyulao-cad.rb: could not render {ver} for {unrendered}", file=sys.stderr)
        return 1
    rb_p.write_text(rb_text, encoding="utf-8")

    # 2. Update install.sh
    sh_p = REPO / "install.sh"
    sh_text = sh_p.read_text(encoding="utf-8")
    sh_text = re.sub(r'^FALLBACK_VERSION="[^"]+"', f'FALLBACK_VERSION="v{ver}"', sh_text, count=1, flags=re.M)
    cases = "\n".join(
        f'    v{ver}:maiyulao-cad-v{ver}-{t}.{e})\n      printf \'%s\' "{sums[f"maiyulao-cad-v{ver}-{t}.{e}"]}"\n      ;;'
        for t, e in release_targets(ver, ALL_TARGETS)
    )
    existing_sh_pat = re.compile(
        rf'(?:\n    v{re.escape(ver)}:maiyulao-cad-v{re.escape(ver)}-[^\n]+\)\n      printf \'%s\' "[0-9a-f]{{64}}"\n      ;;)+'
    )
    if existing_sh_pat.search(sh_text):
        sh_text = existing_sh_pat.sub("\n" + cases, sh_text, count=1)
    else:
        sh_text = sh_text.replace(
            '  case "${ver}:${asset_name}" in\n',
            f'  case "${{ver}}:${{asset_name}}" in\n{cases}\n',
            1,
        )
    sh_p.write_text(sh_text, encoding="utf-8")

    # 3. Update install.ps1
    ps_p = REPO / "install.ps1"
    ps_text = ps_p.read_text(encoding="utf-8")
    ps_text = re.sub(r'^\$FallbackVersion\s*=\s*"[^"]+"', f'$FallbackVersion = "v{ver}"', ps_text, count=1, flags=re.M)
    ps_entries = "\n".join(
        f'        "maiyulao-cad-v{ver}-{t}.{e}" = "{sums[f"maiyulao-cad-v{ver}-{t}.{e}"]}"'
        for t, e in release_targets(ver, ALL_TARGETS)
    )
    ps_block = f'    "v{ver}" = @{{\n{ps_entries}\n    }}'
    existing_ps_pat = re.compile(rf'    "v{re.escape(ver)}"\s*=\s*@\{{[^}}]+\}}', re.S)
    if existing_ps_pat.search(ps_text):
        ps_text = existing_ps_pat.sub(ps_block, ps_text, count=1)
    else:
        ps_text = ps_text.replace(
            "$BuiltinSha256 = @{\n",
            f"$BuiltinSha256 = @{{\n{ps_block}\n",
            1,
        )
    ps_p.write_text(ps_text, encoding="utf-8")

    # 4. Update npm/scripts/postinstall.js
    js_p = REPO / "npm/scripts/postinstall.js"
    js_text = js_p.read_text(encoding="utf-8")
    js_entries = "\n".join(
        f'    "maiyulao-cad-v{ver}-{t}.{e}":\n      "{sums[f"maiyulao-cad-v{ver}-{t}.{e}"]}",'
        for t, e in release_targets(ver, ALL_TARGETS)
    )
    js_block = f'  "{ver}": {{\n{js_entries}\n  }},'
    existing_js_pat = re.compile(rf'  "{re.escape(ver)}":\s*\{{[^}}]+\}},', re.S)
    if existing_js_pat.search(js_text):
        js_text = existing_js_pat.sub(js_block, js_text, count=1)
    else:
        js_text = js_text.replace(
            "const BUILTIN_SHA256 = {\n",
            f"const BUILTIN_SHA256 = {{\n{js_block}\n",
            1,
        )
    js_p.write_text(js_text, encoding="utf-8")

    # 5. Update server.json mcpb entry if present in SHA256SUMS
    mcpb_name = f"maiyulao-cad-{ver}.mcpb"
    if mcpb_name in sums:
        srv_p = REPO / "server.json"
        srv = json.loads(srv_p.read_text(encoding="utf-8"))
        srv["version"] = ver
        if srv.get("packages"):
            srv["packages"][0]["identifier"] = (
                f"https://github.com/daugf2527/maiyulao-cad/releases/download/v{ver}/{mcpb_name}"
            )
            srv["packages"][0]["fileSha256"] = sums[mcpb_name]
        srv_p.write_text(json.dumps(srv, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    return check_versions(require_tag_match=False)


def main() -> int:
    ap = argparse.ArgumentParser(description="Version & release checksum single-source-of-truth gate")
    ap.add_argument("--check", action="store_true", help="Verify Tier-A and Tier-B version/SHA-256 consistency")
    ap.add_argument("--require-tag-match", action="store_true", help="Also require Tier-B == Tier-A (for tag releases)")
    ap.add_argument(
        "--bump",
        metavar="X.Y.Z|major|minor|patch",
        help="Update all Tier-A manifest versions to X.Y.Z (or the next major/minor/patch); must be a SemVer successor",
    )
    ap.add_argument("--force", action="store_true", help="With --bump: skip the SemVer successor check")
    ap.add_argument("--sync-release-sha256", type=Path, metavar="SHA256SUMS.txt", help="Sync Tier-B from SHA256SUMS")
    ap.add_argument("--version", metavar="X.Y.Z", help="Version for --sync-release-sha256")
    args = ap.parse_args()

    if args.bump:
        return bump_tier_a(args.bump, force=args.force)
    if args.sync_release_sha256:
        if not args.version:
            ap.error("--sync-release-sha256 requires --version")
        return sync_release_sha256(args.sync_release_sha256, args.version)
    return check_versions(require_tag_match=args.require_tag_match)


if __name__ == "__main__":
    raise SystemExit(main())
