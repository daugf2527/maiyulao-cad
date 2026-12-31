#!/usr/bin/env python3
"""maiyulao-cad channel version watchdog.

Probes public, unauthenticated endpoints for each distribution channel and
compares the listed version against the latest GitHub release (or `--tag`).
Versions are compared with SemVer 2.0.0 precedence from scripts/ci/sync_versions.py,
so a prerelease such as 13.6.0-rc.1 is stale against 13.6.0.
Exit code 0 = all aligned, 1 = stale/missing found, 2 = probe errors only
(including an unreachable GitHub release when no `--tag` is given).

Usage: python3 channel_version_watch.py [--json] [--tag vX.Y.Z]
No third-party dependencies.
"""
import argparse
import functools
import json
import os
import re
import sys
import urllib.error
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "ci"))
import sync_versions  # single source of truth for SemVer parsing/precedence

REPO = "daugf2527/maiyulao-cad"
REPO_ROOT = Path(__file__).resolve().parents[1]
# The owner manifest `lhm plugin claim/update` publishes is the single source of
# the LobeHub listing identifier; the probe below reads the same listing back.
LHM_MANIFEST = REPO_ROOT / "lhm.plugin.json"
LOBEHUB_PLUGIN_API = "https://market.lobehub.com/api/v1/plugins/{}"
UA = {"User-Agent": "maiyulao-cad-channel-watchdog/1.0"}


def fetch(url, timeout=20):
    headers = dict(UA)
    token = os.environ.get("GITHUB_TOKEN")
    if token and url.startswith("https://api.github.com/"):
        headers["Authorization"] = f"Bearer {token}"  # lifts the 60 req/h anonymous limit in CI
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.status, r.read().decode("utf-8", "replace")


def fetch_json(url):
    _, body = fetch(url)
    return json.loads(body)


def norm(v):
    return v.strip().removeprefix("v") if v else None


def is_semver(v):
    try:
        sync_versions.parse_semver(norm(v) or "")
    except ValueError:
        return False
    return True


def max_semver(versions):
    valid = [norm(v) for v in versions if is_semver(v)]
    return max(valid, key=functools.cmp_to_key(sync_versions.compare_semver)) if valid else None


def classify(version, latest):
    """ok / stale / missing / unknown for one probed channel version."""
    if version is None:
        return "missing"
    if version == "?" or not is_semver(version):
        return "unknown"
    return "ok" if sync_versions.compare_semver(norm(version), norm(latest)) >= 0 else "stale"


def latest_github():
    d = fetch_json(f"https://api.github.com/repos/{REPO}/releases/latest")
    return norm(d["tag_name"])


def probe_npm():
    try:
        d = fetch_json("https://registry.npmjs.org/maiyulao-cad/latest")
        return norm(d.get("version"))
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None  # not published yet
        raise


def probe_pypi():
    d = fetch_json("https://pypi.org/pypi/maiyulao-cad/json")
    return norm(d["info"]["version"])


def probe_crates():
    try:
        d = fetch_json("https://crates.io/api/v1/crates/maiyulao-cad")
        return norm(d["crate"]["max_stable_version"] or d["crate"]["max_version"])
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise


def probe_scoop():
    try:
        d = fetch_json(
            "https://raw.githubusercontent.com/ScoopInstaller/Extras/master/bucket/maiyulao-cad.json"
        )
        return norm(d.get("version"))
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None  # PR not merged yet
        raise


def probe_homebrew():
    _, body = fetch(
        "https://raw.githubusercontent.com/daugf2527/homebrew-tap/main/Formula/maiyulao-cad.rb"
    )
    m = re.search(r'version\s+"([^"]+)"', body) or re.search(
        r"releases/download/v([0-9][^/\"']*)", body
    )
    return norm(m.group(1)) if m else "?"


def probe_mcp_registry():
    d = fetch_json(
        "https://registry.modelcontextprotocol.io/v0/servers?search=maiyulao&limit=20"
    )
    best = None
    for item in d.get("servers", []):
        srv = item.get("server", item)
        meta = item.get("_meta", {}).get(
            "io.modelcontextprotocol.registry/official", {}
        )
        if "maiyulao" in (srv.get("name", "") + srv.get("title", "")).lower():
            if meta.get("isLatest"):
                return norm(srv.get("version"))
            best = best or norm(srv.get("version"))
    return best


def probe_winget():
    # Directory listing via GitHub contents API; 404 = not merged yet.
    try:
        d = fetch_json(
            "https://api.github.com/repos/microsoft/winget-pkgs/contents/"
            "manifests/d/daugf2527/MaiyulaoCAD"
        )
        return max_semver(x["name"] for x in d if x["type"] == "dir")
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None
        raise


def lobehub_identifier(manifest=LHM_MANIFEST):
    return json.loads(Path(manifest).read_text(encoding="utf-8"))["identifier"]


def probe_lobehub(identifier=None, get_json=None):
    """Latest version of the LobeHub listing bound to lhm.plugin.json.

    Reads the marketplace's structured plugin API rather than scraping the
    listing page (the page carries no structured version, so the old scrape
    always reported "?" and never flagged the 9.0.0 lag). A response for a
    different identifier is a binding error, never a version.
    """
    identifier = identifier or lobehub_identifier()
    try:
        d = (get_json or fetch_json)(LOBEHUB_PLUGIN_API.format(identifier))
    except urllib.error.HTTPError as e:
        if e.code == 404:
            return None  # identifier not listed (or delisted)
        raise
    if d.get("identifier") != identifier:
        raise ValueError(f"LobeHub returned {d.get('identifier')!r} for {identifier!r}")
    return norm(d.get("version"))


def probe_page_version(url):
    """Best-effort: first x.y.z near the product name on a directory page."""
    _, body = fetch(url)
    # Only trust structured version fields; bare x.y.z on a page is usually
    # a JS bundle version (false positive seen on LobeHub).
    m = re.search(r'"version"\s*:\s*"v?(\d+\.\d+\.\d+)"', body) or re.search(
        r"[Vv]ersion[:\s]+v?(\d+\.\d+\.\d+)", body
    )
    return norm(m.group(1)) if m else "?"


CHANNELS = [
    ("npm", probe_npm, "建账号→NPM_TOKEN→开 ENABLE_NPM_PUBLISH"),
    ("PyPI", probe_pypi, "确认 ENABLE_PYPI_PUBLISH=true"),
    ("crates.io", probe_crates, "依赖治理后开 ENABLE_CRATES_PUBLISH（大工程）"),
    ("Scoop Extras", probe_scoop, "等 PR #19838 合并，之后 Excavator 自动"),
    ("winget", probe_winget, "等 PR #508056 合并，之后 winget-releaser 自动"),
    ("Homebrew tap", probe_homebrew, "tap 定时同步 workflow（PR-B）"),
    ("MCP Registry", probe_mcp_registry, "release 后自动发布（PR-A），勿手动跑旧 server.json"),
    ("LobeHub", probe_lobehub, "owner 认领后按 lhm.plugin.json 发版：lhm plugin claim <identifier> && lhm plugin update --dir ."),
    ("mcprush", lambda: probe_page_version("https://mcprush.com/daugf2527/cad-dwg-dxf-viewer-bom-audit-maiyulao-cad-mcp"), "站内 rescan"),
]


def evaluate(latest, channels):
    rows = []
    for name, probe, fix in channels:
        try:
            v = probe()
            status = classify(v, latest)
        except Exception as e:  # probe failure != stale
            v, status = f"ERR {type(e).__name__}", "error"
        rows.append({"channel": name, "version": v, "latest": latest,
                     "status": status, "fix": fix})
    return rows


def exit_code(rows):
    if any(r["status"] in ("stale", "missing") for r in rows):
        return 1
    return 2 if any(r["status"] == "error" for r in rows) else 0


def main(argv=None, channels=None, github_latest=None):
    argv = sys.argv[1:] if argv is None else argv
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--tag")
    try:
        args = parser.parse_args(argv)
    except SystemExit as e:
        return e.code if isinstance(e.code, int) else 2
    as_json = args.json
    tag = args.tag
    if tag is not None and not is_semver(tag):
        print(f"invalid --tag {tag!r}: not SemVer 2.0.0", file=sys.stderr)
        return 2
    try:
        latest = norm(tag) if tag else (github_latest or latest_github)()
    except Exception as e:
        print(f"GitHub latest release probe failed: {type(e).__name__}: {e}", file=sys.stderr)
        return 2
    rows = evaluate(latest, CHANNELS if channels is None else channels)
    if as_json:
        print(json.dumps({"latest": latest, "channels": rows},
                         ensure_ascii=False, indent=2))
    else:
        print(f"GitHub latest: v{latest}")
        for r in rows:
            mark = {"ok": "✅", "stale": "⚠️ 过期", "missing": "❌ 未上架",
                    "unknown": "❓ 未探到", "error": "🔌 探针失败"}[r["status"]]
            print(f"{mark} {r['channel']}: {r['version']} (latest {latest})"
                  + (f" — {r['fix']}" if r["status"] in ("stale", "missing") else ""))
    return exit_code(rows)


if __name__ == "__main__":
    sys.exit(main())
