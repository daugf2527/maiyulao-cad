"""Positive/negative tests for the embedded Web UI pack gate (`scripts/ci/pack_web_ui.py`).

The CI `web` job runs `pack_web_ui.py --check` after `npm run build`; a PR that
changes `web/` sources without re-running `--write` must fail that gate, and a
freshly written pack must pass it. Pure stdlib, runs with
`python3 -m unittest tests/test_pack_web_ui.py` and is collected by pytest.
"""
from __future__ import annotations

import contextlib
import gzip
import importlib.util
import io
import json
import struct
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
PACK_SCRIPT = REPO_ROOT / "scripts/ci/pack_web_ui.py"
REPO_PACK = REPO_ROOT / "rust/crates/cad-web/assets/web-ui.pack"
REPO_LOCK = REPO_ROOT / "web/package-lock.json"

_spec = importlib.util.spec_from_file_location("pack_web_ui", PACK_SCRIPT)
assert _spec is not None and _spec.loader is not None
pwu = importlib.util.module_from_spec(_spec)
sys.modules["pack_web_ui"] = pwu
_spec.loader.exec_module(pwu)


def _write(root: Path, rel: str, data: bytes | str) -> Path:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(data, str):
        data = data.encode("utf-8")
    path.write_bytes(data)
    return path


def _make_dist(root: Path) -> Path:
    dist = root / "dist"
    _write(dist, "index.html", '<!doctype html><script src="/assets/index-AAAA.js"></script>')
    _write(dist, "assets/index-AAAA.js", "console.log('清单条目');\n" * 50)
    _write(dist, "assets/index-BBBB.css", "body{margin:0}\n")
    _write(dist, "assets/font.woff2", bytes(range(256)) * 4)
    return dist


def _run(fn, *args) -> tuple[int, str, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        rc = fn(*args)
    return rc, out.getvalue(), err.getvalue()


class TestPackWebUiPositive(unittest.TestCase):
    def test_write_then_check_passes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            pack = root / "web-ui.pack"
            self.assertEqual(_run(pwu._write_pack, dist, pack)[0], 0)
            rc, out, err = _run(pwu._check_pack, dist, pack)
            self.assertEqual(rc, 0, err)
            self.assertIn("verified (4 entries)", out)

    def test_pack_is_byte_deterministic(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            a, b = root / "a.pack", root / "b.pack"
            _run(pwu._write_pack, dist, a)
            _run(pwu._write_pack, dist, b)
            self.assertEqual(a.read_bytes(), b.read_bytes())

    def test_roundtrip_preserves_mime_gzip_and_raw_bytes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            dist = _make_dist(Path(td))
            entries = pwu._collect_dist_entries(dist)
            decoded = pwu._decode_pack(pwu._encode_pack(entries))
            self.assertEqual(
                [(p, m, e, gz, raw) for (p, m, e, gz, _pl, raw) in decoded],
                [(p, m, e, gz, raw) for (p, m, e, gz, _pl, raw) in entries],
            )
            by_path = {p: (m, gz) for (p, m, _e, gz, _pl, _raw) in decoded}
            self.assertEqual(by_path["/index.html"], ("text/html; charset=utf-8", True))
            self.assertEqual(by_path["/assets/font.woff2"], ("font/woff2", False))
            self.assertEqual([p for (p, *_rest) in decoded], sorted(by_path))

    def test_dotfiles_and_editor_backups_are_not_packed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            dist = _make_dist(Path(td))
            _write(dist, ".DS_Store", "x")
            _write(dist, "assets/index-AAAA.js~", "x")
            paths = [p for (p, *_rest) in pwu._collect_dist_entries(dist)]
            self.assertNotIn("/.DS_Store", paths)
            self.assertNotIn("/assets/index-AAAA.js~", paths)
            self.assertEqual(len(paths), 4)

    def test_check_without_dist_verifies_pack_integrity_only(self) -> None:
        # sdist / pure-Rust builds have no web/dist: integrity alone must pass.
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            pack = root / "web-ui.pack"
            _run(pwu._write_pack, _make_dist(root), pack)
            self.assertEqual(_run(pwu._check_pack, root / "no-dist", pack)[0], 0)

    def test_committed_repo_pack_is_well_formed(self) -> None:
        packed = pwu._decode_pack(REPO_PACK.read_bytes())
        paths = [p for (p, *_rest) in packed]
        self.assertIn("/index.html", paths)
        index_html = dict((p, raw) for (p, _m, _e, _gz, _pl, raw) in packed)["/index.html"]
        # Every asset index.html references must be embedded (catches half-updated packs).
        for token in index_html.decode("utf-8").split('"'):
            if token.startswith("/assets/"):
                self.assertIn(token, paths)
        # Every `/assets/..` link from HTML *and* CSS `url()` (fonts) must be embedded.
        self.assertEqual(pwu._dangling_asset_refs(packed), [])
        css_refs = [
            ref
            for (p, _m, _e, _gz, _pl, raw) in packed
            if p.endswith(".css")
            for ref in pwu._CSS_ASSET_REF_RE.findall(raw.decode("utf-8"))
        ]
        self.assertTrue(any(ref.endswith(".woff2") for ref in css_refs), css_refs)

    def test_css_font_urls_that_resolve_pass_check_without_dist(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            _write(
                dist,
                "assets/index-BBBB.css",
                "@font-face{font-family:Geist Mono Variable;src:url(/assets/font.woff2) format('woff2')}"
                "@font-face{src:url( '/assets/font.woff2?v=1#x' )}"
                ".a{background:url(data:image/png;base64,AAAA)}.b{background:url(https://x.test/a.png)}",
            )
            pack = root / "web-ui.pack"
            _run(pwu._write_pack, dist, pack)
            self.assertEqual(pwu._dangling_asset_refs(pwu._decode_pack(pack.read_bytes())), [])
            rc, out, err = _run(pwu._check_pack, root / "no-dist", pack)
            self.assertEqual(rc, 0, err)
            self.assertIn("verified (4 entries)", out)


class TestPackWebUiNegative(unittest.TestCase):
    def _stale_case(self, mutate) -> tuple[int, str]:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            pack = root / "web-ui.pack"
            _run(pwu._write_pack, dist, pack)
            mutate(dist)
            rc, _out, err = _run(pwu._check_pack, dist, pack)
            return rc, err

    def test_changed_asset_content_fails_check(self) -> None:
        rc, err = self._stale_case(lambda d: _write(d, "assets/index-AAAA.js", "console.log(2)"))
        self.assertEqual(rc, 1)
        self.assertIn("out of date", err)
        self.assertIn("--write", err)

    def test_added_asset_fails_check(self) -> None:
        rc, err = self._stale_case(lambda d: _write(d, "assets/Ask-CCCC.js", "export{}"))
        self.assertEqual(rc, 1)
        self.assertIn("out of date", err)

    def test_removed_asset_fails_check(self) -> None:
        rc, err = self._stale_case(lambda d: (d / "assets/index-BBBB.css").unlink())
        self.assertEqual(rc, 1)
        self.assertIn("out of date", err)

    def test_missing_pack_fails_check(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            rc, _out, err = _run(pwu._check_pack, _make_dist(root), root / "absent.pack")
            self.assertEqual(rc, 1)
            self.assertIn("Missing asset pack", err)

    def test_pack_without_index_html_fails_check(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            entries = [e for e in pwu._collect_dist_entries(dist) if e[0] != "/index.html"]
            pack = root / "web-ui.pack"
            pack.write_bytes(pwu._encode_pack(entries))
            rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack)
            self.assertEqual(rc, 1)
            self.assertIn("missing /index.html", err)

    def _pack_without(self, root: Path, dist: Path, drop: str) -> Path:
        entries = [e for e in pwu._collect_dist_entries(dist) if e[0] != drop]
        pack = root / "web-ui.pack"
        pack.write_bytes(pwu._encode_pack(entries))
        return pack

    def test_css_font_url_missing_from_pack_fails_check_without_dist(self) -> None:
        # A font bump that rewrote `@font-face` URLs but shipped a half-updated pack.
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            _write(dist, "assets/index-BBBB.css", "@font-face{src:url(/assets/font.woff2)}")
            pack = self._pack_without(root, dist, "/assets/font.woff2")
            rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack)
            self.assertEqual(rc, 1)
            self.assertIn("/assets/index-BBBB.css -> /assets/font.woff2", err)

    def test_html_script_missing_from_pack_fails_check_without_dist(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = _make_dist(root)
            pack = self._pack_without(root, dist, "/assets/index-AAAA.js")
            rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack)
            self.assertEqual(rc, 1)
            self.assertIn("/index.html -> /assets/index-AAAA.js", err)

    def test_write_without_built_dist_refuses(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "dist").mkdir()
            with self.assertRaises(FileNotFoundError):
                pwu._write_pack(root / "dist", root / "web-ui.pack")

    def test_decode_rejects_bad_magic_truncation_trailing_and_tamper(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            entries = pwu._collect_dist_entries(_make_dist(Path(td)))
        blob = pwu._encode_pack(entries)
        with self.assertRaisesRegex(ValueError, "magic"):
            pwu._decode_pack(b"XXXX" + blob[4:])
        with self.assertRaisesRegex(ValueError, "Truncated"):
            pwu._decode_pack(blob[:-1])
        with self.assertRaisesRegex(ValueError, "Trailing bytes"):
            pwu._decode_pack(blob + b"\x00")
        # Replace the first entry's payload with different content but keep its ETag.
        url, mime, etag, is_gzip, _payload, _raw = entries[0]
        forged = gzip.compress(b"tampered", mtime=0) if is_gzip else b"tampered"
        tampered = pwu._encode_pack([(url, mime, etag, is_gzip, forged, b"tampered")] + entries[1:])
        with self.assertRaisesRegex(ValueError, "ETag/content mismatch"):
            pwu._decode_pack(tampered)
        bad_flag = bytearray(pwu._encode_pack(entries[:1]))
        flag_pos = len(pwu.PACK_MAGIC) + 4
        for text in entries[0][:3]:
            flag_pos += 4 + len(text.encode("utf-8"))
        bad_flag[flag_pos] = 2
        with self.assertRaisesRegex(ValueError, "Invalid gzip flag"):
            pwu._decode_pack(bytes(bad_flag))
        self.assertEqual(struct.unpack_from("<I", blob, len(pwu.PACK_MAGIC))[0], len(entries))


GEIST_MONO = "node_modules/@fontsource-variable/geist-mono"


def _make_web(
    root: Path,
    prod: dict[str, str],
    *,
    dev: dict[str, str] | None = None,
    optional: dict[str, str] | None = None,
    installed: dict[str, str] | None = None,
) -> Path:
    """写一个 lockfileVersion 3 的 `web/package-lock.json`，并按 `installed` 摆好 node_modules。"""
    web = root / "web"
    packages: dict[str, dict] = {"": {"name": "web", "version": "0.0.0"}}
    for key, ver in prod.items():
        packages[key] = {"version": ver}
    for key, ver in (dev or {}).items():
        packages[key] = {"version": ver, "dev": True}
    for key, ver in (optional or {}).items():
        packages[key] = {"version": ver, "optional": True}
    lock = _write(web, "package-lock.json", json.dumps({"lockfileVersion": 3, "packages": packages}))
    for key, ver in (prod if installed is None else installed).items():
        _write(web, f"{key}/package.json", json.dumps({"version": ver}))
    return lock


def _bump(lock: Path, key: str, version: str | None) -> None:
    data = json.loads(lock.read_text(encoding="utf-8"))
    if version is None:
        del data["packages"][key]
    else:
        data["packages"].setdefault(key, {})["version"] = version
    lock.write_text(json.dumps(data), encoding="utf-8")


class TestPackInputsAttestation(unittest.TestCase):
    """pack 与其构建所用 lockfile 生产依赖树的绑定：内容自洽但过期的 pack 也必须被拦下。"""

    def _built(self, root: Path, **web) -> tuple[Path, Path, Path]:
        dist = _make_dist(root)
        lock = _make_web(root, {GEIST_MONO: "5.3.1", "node_modules/react": "19.3.1"}, **web)
        pack = root / "assets" / "web-ui.pack"
        rc, _out, err = _run(pwu._write_pack, dist, pack, lock)
        self.assertEqual(rc, 0, err)
        return dist, pack, lock

    def test_write_records_production_tree_and_check_passes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _dist, pack, lock = self._built(
                root,
                dev={"node_modules/jsdom": "31.3.0"},
                optional={"node_modules/@esbuild/linux-x64": "0.28.2"},
            )
            record = json.loads((pack.parent / "web-ui.inputs.json").read_text(encoding="utf-8"))
            self.assertEqual(record["pack_sha256"], pwu.hashlib.sha256(pack.read_bytes()).hexdigest())
            # dev / optional（平台二进制）不进生产树。
            self.assertEqual(
                record["production_dependencies"],
                {GEIST_MONO: "5.3.1", "node_modules/react": "19.3.1"},
            )
            rc, out, err = _run(pwu._check_pack, root / "no-dist", pack, lock)
            self.assertEqual(rc, 0, err)
            self.assertIn("verified (4 entries)", out)

    def test_dev_only_bump_is_not_rejected(self) -> None:
        # 例如 #1259 只升 devDependency（jsdom），产物不变，不得要求重打包。
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _dist, pack, lock = self._built(root, dev={"node_modules/jsdom": "31.2.0"})
            _bump(lock, "node_modules/jsdom", "31.3.0")
            data = json.loads(lock.read_text(encoding="utf-8"))
            self.assertTrue(data["packages"]["node_modules/jsdom"]["dev"])
            self.assertEqual(_run(pwu._check_pack, root / "no-dist", pack, lock)[0], 0)

    def test_sdist_without_lockfile_checks_pack_sha_only(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _dist, pack, _lock = self._built(root)
            self.assertEqual(_run(pwu._check_pack, root / "no-dist", pack, root / "absent.json")[0], 0)
            self.assertEqual(_run(pwu._check_pack, root / "no-dist", pack, None)[0], 0)

    def test_committed_repo_pack_attests_current_lockfile(self) -> None:
        rc, _out, err = _run(pwu._check_pack, REPO_ROOT / "no-such-dist", REPO_PACK, REPO_LOCK)
        self.assertEqual(rc, 0, err)
        record = json.loads((REPO_PACK.parent / "web-ui.inputs.json").read_text(encoding="utf-8"))
        self.assertEqual(record["production_dependencies"], pwu._production_lock_tree(REPO_LOCK))
        self.assertEqual(
            record["production_dependencies"][GEIST_MONO],
            json.loads(REPO_LOCK.read_text(encoding="utf-8"))["packages"][GEIST_MONO]["version"],
        )

    def test_lockfile_bump_without_rebuilt_pack_fails_check(self) -> None:
        # PR #1257 原始形态：dependabot 只改 lockfile，pack 仍是旧字体构建的。
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _dist, pack, lock = self._built(root)
            _bump(lock, GEIST_MONO, "6.0.1")
            # 旧 pack 内容自洽：仅凭 `_dangling_asset_refs` 分不出新旧，正是打回要点。
            self.assertEqual(pwu._dangling_asset_refs(pwu._decode_pack(pack.read_bytes())), [])
            rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack, lock)
            self.assertEqual(rc, 1)
            self.assertIn(f"{GEIST_MONO}: pack built from 5.3.1, lockfile has 6.0.1", err)

    def test_added_or_removed_production_dependency_fails_check(self) -> None:
        for key, version, expect in (
            ("node_modules/hono", "5.0.5", "node_modules/hono: pack built from absent, lockfile has 5.0.5"),
            ("node_modules/react", None, "node_modules/react: pack built from 19.3.1, lockfile has absent"),
        ):
            with self.subTest(key=key), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                _dist, pack, lock = self._built(root)
                _bump(lock, key, version)
                rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack, lock)
                self.assertEqual(rc, 1)
                self.assertIn(expect, err)

    def test_pack_replaced_without_rewriting_inputs_fails_check(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist, pack, lock = self._built(root)
            _write(dist, "assets/index-AAAA.js", "console.log(2)")
            pack.write_bytes(pwu._encode_pack(pwu._collect_dist_entries(dist)))
            for lock_arg in (lock, None):  # 有无 lockfile（sdist）都要拦
                rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack, lock_arg)
                self.assertEqual(rc, 1)
                self.assertIn("pack_sha256 does not match web-ui.pack", err)

    def test_missing_inputs_record_fails_when_lockfile_present(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _dist, pack, lock = self._built(root)
            (pack.parent / "web-ui.inputs.json").unlink()
            rc, _out, err = _run(pwu._check_pack, root / "no-dist", pack, lock)
            self.assertEqual(rc, 1)
            self.assertIn("missing web-ui.inputs.json", err)

    def test_write_refuses_stale_node_modules(self) -> None:
        # dist 若在 `npm ci` 追上 lockfile 之前构建，不得被盖上新版本的戳。
        for installed, expect in (
            ({GEIST_MONO: "5.3.1"}, f"{GEIST_MONO}: installed 5.3.1, lockfile 6.0.1"),
            ({}, f"{GEIST_MONO}: not installed (lockfile 6.0.1)"),
        ):
            with self.subTest(installed=installed), tempfile.TemporaryDirectory() as td:
                root = Path(td)
                dist = _make_dist(root)
                lock = _make_web(root, {GEIST_MONO: "6.0.1"}, installed=installed)
                pack = root / "assets" / "web-ui.pack"
                rc, _out, err = _run(pwu._write_pack, dist, pack, lock)
                self.assertEqual(rc, 1)
                self.assertIn(expect, err)
                self.assertFalse(pack.exists())
                self.assertFalse((pack.parent / "web-ui.inputs.json").exists())

    def test_lockfile_without_packages_map_is_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            lock = _write(Path(td), "package-lock.json", json.dumps({"lockfileVersion": 1, "dependencies": {}}))
            with self.assertRaisesRegex(ValueError, "lockfileVersion >= 2"):
                pwu._production_lock_tree(lock)


WORKFLOW = REPO_ROOT / ".github/workflows/ci.yml"
PACK_CHECK_CMD = "python3 scripts/ci/pack_web_ui.py --check"


def _static_gates_runs_unconditionally(text: str, cmd: str) -> bool:
    """`static-gates` 作业无 `if:` 且其脚本里有 `cmd` 这一整行。"""
    if "\n  static-gates:" not in text:
        return False
    static = text.split("\n  static-gates:", 1)[1].split("\n  changes:", 1)[0]
    return "if:" not in static and any(line.strip() == cmd for line in static.splitlines())


class TestPackWebUiCiWiring(unittest.TestCase):
    """与主干同改 `static-gates` 时的合并冲突若只保留一侧（`--theirs`）会悄悄丢掉本门禁。"""

    def test_ci_runs_pack_check_unconditionally(self) -> None:
        text = WORKFLOW.read_text(encoding="utf-8")
        self.assertTrue(_static_gates_runs_unconditionally(text, PACK_CHECK_CMD))

    def test_dropped_or_gated_pack_check_is_detected(self) -> None:
        text = WORKFLOW.read_text(encoding="utf-8")
        dropped = "\n".join(l for l in text.splitlines() if l.strip() != PACK_CHECK_CMD)
        self.assertFalse(_static_gates_runs_unconditionally(dropped, PACK_CHECK_CMD))
        gated = text.replace(
            "\n  static-gates:\n", "\n  static-gates:\n    if: github.event_name == push\n", 1
        )
        self.assertFalse(_static_gates_runs_unconditionally(gated, PACK_CHECK_CMD))
        # 被注释掉或改成只打印的同名片段不算接线。
        commented = text.replace(PACK_CHECK_CMD, "# " + PACK_CHECK_CMD, 1)
        self.assertFalse(_static_gates_runs_unconditionally(commented, PACK_CHECK_CMD))

if __name__ == "__main__":
    unittest.main()
