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
import re
import struct
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
PACK_SCRIPT = REPO_ROOT / "scripts/ci/pack_web_ui.py"
REPO_PACK = REPO_ROOT / "rust/crates/cad-web/assets/web-ui.pack"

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


# ---- 字体族名 / 字体文件接线（#1258：Fontsource 大版本升级不能悄悄退回系统字体）----
INDEX_CSS = REPO_ROOT / "web/src/index.css"
_FONT_TOKEN_RE = re.compile(r"^\s*--font-(sans|mono)\s*:\s*([^;]+);", re.MULTILINE)
_FONT_FACE_RE = re.compile(r"@font-face\s*\{([^}]*)\}")
_FAMILY_RE = re.compile(r"font-family\s*:\s*([^;]+)")
# 匹配 @font-face 里的任意 url()，再按是否 `/assets/` 绝对路径分流：只认 `/assets/` 会让
# Vite `base` 改动或 `assetsInlineLimit` 内联成 `data:` 时“文件未嵌入”检查静默放过。
_URL_RE = re.compile(r"url\(\s*['\"]?([^)'\"]+?)['\"]?\s*\)")
_ASSET_PREFIX = "/assets/"


def _unquote(name: str) -> str:
    return name.strip().strip("'\"").strip()


def _primary_font_family_decls(index_css: str) -> list[tuple[str, str]]:
    """`--font-sans/--font-mono` 每一处声明的 (kind, 首选族)，按出现顺序，不去重。"""
    return [(kind, _unquote(value.split(",", 1)[0])) for kind, value in _FONT_TOKEN_RE.findall(index_css)]


def _primary_font_families(index_css: str) -> dict[str, str]:
    """`@theme` 里 `--font-sans/--font-mono` 的首选字体族（逗号前第一个）。

    多处声明时取最后一处（与 CSS 层叠一致）；首选族互相矛盾由 `_font_wiring_problems` 报出。
    """
    return dict(_primary_font_family_decls(index_css))


def _font_face_srcs(css: str) -> dict[str, list[str]]:
    """每个 `@font-face` 族名 → 它所有 `src` 里的 url（原样，含非 `/assets/` 形式）。"""
    srcs: dict[str, list[str]] = {}
    for body in _FONT_FACE_RE.findall(css):
        match = _FAMILY_RE.search(body)
        if match:
            srcs.setdefault(_unquote(match.group(1)), []).extend(u.strip() for u in _URL_RE.findall(body))
    return srcs


def _font_face_families(css: str) -> set[str]:
    return set(_font_face_srcs(css))


def _font_face_urls(css: str) -> set[str]:
    """`@font-face` 引用的 `/assets/` 绝对路径。"""
    return {u for urls in _font_face_srcs(css).values() for u in urls if u.startswith(_ASSET_PREFIX)}


def _font_wiring_problems(index_css: str, packed_css: str, paths: set[str]) -> list[str]:
    problems: list[str] = []
    decls = _primary_font_family_decls(index_css)
    primaries = dict(decls)
    if set(primaries) != {"sans", "mono"}:
        problems.append(f"index.css 缺少 --font-sans/--font-mono 声明：{sorted(primaries)}")
    for kind in sorted(primaries):
        seen = sorted({family for k, family in decls if k == kind})
        if len(seen) > 1:
            problems.append(f"--font-{kind} 多处声明的首选族不一致：{seen}")
    srcs = _font_face_srcs(packed_css)
    for kind, family in sorted(primaries.items()):
        if family not in srcs:
            problems.append(f"--font-{kind} 首选族 {family!r} 在打包 CSS 的 @font-face 中不存在：{sorted(srcs)}")
            continue
        embedded = [u for u in srcs[family] if u.startswith(_ASSET_PREFIX) and u.endswith(".woff2") and u in paths]
        if not embedded:
            problems.append(f"--font-{kind} 首选族 {family!r} 没有任何已嵌入 web-ui.pack 的 woff2")
    for family, urls in sorted(srcs.items()):
        for url in sorted({u for u in urls if not u.startswith(_ASSET_PREFIX)}):
            shown = url if len(url) <= 48 else url[:45] + "..."
            problems.append(f"@font-face {family!r} 的 {shown} 不是 {_ASSET_PREFIX} 绝对路径，无法核对是否嵌入")
    for url in sorted(_font_face_urls(packed_css) - paths):
        problems.append(f"@font-face 引用的 {url} 未嵌入 web-ui.pack")
    return problems


class TestPackWebUiFontWiring(unittest.TestCase):
    """`--font-sans/--font-mono` 的首选族必须由打包 CSS 的 `@font-face` 声明，且字体文件都已嵌入。

    Fontsource 升大版本（如 geist 5→6）若改了族名或文件布局，构建照样成功，界面却悄悄
    回退系统字体；这里在真正发布的 `web-ui.pack` 上把这条接线钉住。
    """

    @classmethod
    def setUpClass(cls) -> None:
        packed = pwu._decode_pack(REPO_PACK.read_bytes())
        cls.paths = {p for (p, *_rest) in packed}
        cls.packed_css = "\n".join(
            raw.decode("utf-8") for (p, _m, _e, _gz, _pl, raw) in packed if p.endswith(".css")
        )
        cls.index_css = INDEX_CSS.read_text(encoding="utf-8")

    def test_committed_pack_declares_theme_font_families_and_embeds_files(self) -> None:
        self.assertEqual(_font_wiring_problems(self.index_css, self.packed_css, self.paths), [])
        primaries = _primary_font_families(self.index_css)
        self.assertEqual(primaries, {"sans": "Geist Variable", "mono": "Geist Mono Variable"})
        # 每个首选族都至少有一个已嵌入的 woff2 子集（按族分别断言，sans 全丢也能单独报出）。
        srcs = _font_face_srcs(self.packed_css)
        for kind, family in primaries.items():
            embedded = [u for u in srcs.get(family, []) if u.endswith(".woff2") and u in self.paths]
            self.assertTrue(embedded, f"--font-{kind} {family!r} 没有已嵌入的 woff2")
        # 底线：所有 @font-face url 都是可核对的 `/assets/` 路径，且确实匹配到了文件。
        all_urls = [u for urls in srcs.values() for u in urls]
        self.assertGreaterEqual(len(_font_face_urls(self.packed_css)), len(primaries))
        self.assertEqual(len(set(all_urls)), len(_font_face_urls(self.packed_css)))

    def test_parsers_accept_quoted_and_minified_forms(self) -> None:
        css = "@font-face{font-family:'Geist Variable';src:url('/assets/a.woff2')format(\"woff2\")}" \
              "@font-face{font-family:Geist Mono Variable;src:url(/assets/b.woff2)}" \
              "@font-face{font-family:\"Geist Variable\";src:url( \"/assets/c.woff2\" )}"
        self.assertEqual(_font_face_families(css), {"Geist Variable", "Geist Mono Variable"})
        self.assertEqual(_font_face_urls(css), {"/assets/a.woff2", "/assets/b.woff2", "/assets/c.woff2"})
        self.assertEqual(
            _font_face_srcs(css),
            {"Geist Variable": ["/assets/a.woff2", "/assets/c.woff2"], "Geist Mono Variable": ["/assets/b.woff2"]},
        )
        theme = "@theme inline {\n  --font-sans: \"Geist Variable\", sans-serif;\n  --font-mono: 'Geist Mono Variable';\n}"
        self.assertEqual(_primary_font_families(theme), {"sans": "Geist Variable", "mono": "Geist Mono Variable"})

    def test_renamed_family_is_detected(self) -> None:
        renamed = self.packed_css.replace("Geist Variable", "Geist Sans Variable")
        problems = _font_wiring_problems(self.index_css, renamed, self.paths)
        self.assertTrue(any("'Geist Variable'" in p for p in problems), problems)

    def test_theme_pointing_at_undeclared_family_is_detected(self) -> None:
        theme = self.index_css.replace("'Geist Mono Variable'", "'Geist Mono'", 1)
        problems = _font_wiring_problems(theme, self.packed_css, self.paths)
        self.assertTrue(any("--font-mono" in p for p in problems), problems)

    def test_missing_font_file_is_detected(self) -> None:
        some_url = sorted(_font_face_urls(self.packed_css))[0]
        problems = _font_wiring_problems(self.index_css, self.packed_css, self.paths - {some_url})
        self.assertEqual(problems, [f"@font-face 引用的 {some_url} 未嵌入 web-ui.pack"])

    def test_family_losing_every_file_is_reported_on_its_own(self) -> None:
        sans_urls = set(_font_face_srcs(self.packed_css)["Geist Variable"])
        self.assertTrue(sans_urls)
        problems = _font_wiring_problems(self.index_css, self.packed_css, self.paths - sans_urls)
        self.assertIn("--font-sans 首选族 'Geist Variable' 没有任何已嵌入 web-ui.pack 的 woff2", problems)
        self.assertFalse(any(p.startswith("--font-mono") for p in problems), problems)
        self.assertEqual(sum("未嵌入 web-ui.pack" in p and p.startswith("@font-face") for p in problems), len(sans_urls))

    def test_non_asset_font_urls_are_not_silently_skipped(self) -> None:
        # Vite `base` 改成相对路径 / 加前缀：url 仍在，但不再是 `/assets/`。
        rebased = self.packed_css.replace("url(/assets/", "url(./assets/")
        problems = _font_wiring_problems(self.index_css, rebased, self.paths)
        self.assertTrue(any("不是 /assets/ 绝对路径" in p for p in problems), problems)
        for kind in ("sans", "mono"):
            self.assertTrue(any(p.startswith(f"--font-{kind}") and "woff2" in p for p in problems), problems)
        # `assetsInlineLimit` 把字体内联成 data:。
        inlined = re.sub(r"url\(/assets/[^)]+\)", "url(data:font/woff2;base64,d09GMgABAAAA)", self.packed_css)
        problems = _font_wiring_problems(self.index_css, inlined, self.paths)
        self.assertTrue(any("data:font/woff2" in p and "无法核对" in p for p in problems), problems)
        self.assertTrue(any("没有任何已嵌入" in p for p in problems), problems)

    def test_conflicting_duplicate_theme_token_is_detected(self) -> None:
        dup = self.index_css + "\n:root {\n  --font-sans: 'Inter Variable', sans-serif;\n}\n"
        problems = _font_wiring_problems(dup, self.packed_css, self.paths)
        self.assertIn("--font-sans 多处声明的首选族不一致：['Geist Variable', 'Inter Variable']", problems)
        # 相同首选族的重复声明不算问题。
        same = self.index_css + "\n:root {\n  --font-sans: 'Geist Variable', system-ui;\n}\n"
        self.assertEqual(_font_wiring_problems(same, self.packed_css, self.paths), [])

    def test_missing_theme_token_is_detected(self) -> None:
        theme = re.sub(r"^\s*--font-mono\s*:[^;]+;", "", self.index_css, count=1, flags=re.MULTILINE)
        problems = _font_wiring_problems(theme, self.packed_css, self.paths)
        self.assertTrue(any("缺少" in p for p in problems), problems)


_CSS_URL = re.compile(r"url\(\s*['\"]?(/assets/[^'\")\s]+)['\"]?\s*\)")
_HASHED_MONO = re.compile(r"^/assets/(geist-mono-[a-z0-9-]+-wght-(?:normal|italic))-[A-Za-z0-9_-]{8}\.woff2$")
WEB_DIR = REPO_ROOT / "web"
MONO_PKG = WEB_DIR / "node_modules/@fontsource-variable/geist-mono"


def _missing_css_url_refs(entries: list) -> list[str]:
    """每个打包 CSS 里 `url(/assets/..)` 引用、但包里没有的资源路径。"""
    paths = {item[0] for item in entries}
    missing: list[str] = []
    for url_path, _mime, _etag, _gz, _payload, raw in entries:
        if url_path.endswith(".css"):
            missing += [ref for ref in _CSS_URL.findall(raw.decode("utf-8")) if ref not in paths]
    return sorted(set(missing))


class TestRepoPackFonts(unittest.TestCase):
    """已提交 pack 里的 Geist Mono 字体须与样式表引用、与锁文件安装的字体包一致。"""

    def setUp(self) -> None:
        self.entries = pwu._decode_pack(REPO_PACK.read_bytes())

    def test_every_font_url_in_packed_css_is_embedded(self) -> None:
        css = [item for item in self.entries if item[0].endswith(".css")]
        self.assertTrue(css)
        refs = [r for item in css for r in _CSS_URL.findall(item[5].decode("utf-8"))]
        self.assertTrue(any(_HASHED_MONO.match(r) for r in refs), refs)
        self.assertEqual(_missing_css_url_refs(self.entries), [])

    def test_dropped_font_is_reported_missing(self) -> None:
        mono = next(item for item in self.entries if _HASHED_MONO.match(item[0]))
        kept = [item for item in self.entries if item[0] != mono[0]]
        reencoded = pwu._decode_pack(pwu._encode_pack(kept))
        self.assertEqual(_missing_css_url_refs(reencoded), [mono[0]])

    def test_packed_geist_mono_matches_lockfile_package(self) -> None:
        lock = json.loads((WEB_DIR / "package-lock.json").read_text(encoding="utf-8"))
        want = lock["packages"]["node_modules/@fontsource-variable/geist-mono"]["version"]
        pkg_json = MONO_PKG / "package.json"
        if not pkg_json.is_file():
            self.skipTest("web/node_modules 未安装")
        have = json.loads(pkg_json.read_text(encoding="utf-8"))["version"]
        if have != want:
            self.skipTest(f"node_modules geist-mono {have} 与锁文件 {want} 不一致，先 npm ci")
        packed = {}
        for url_path, _m, _e, _g, _p, raw in self.entries:
            match = _HASHED_MONO.match(url_path)
            if match:
                packed[match.group(1)] = raw
        self.assertTrue(packed)
        # 应用只引入 index.css（normal 字重轴），其每个 @font-face 文件都须按字节进包。
        index_css = (MONO_PKG / "index.css").read_text(encoding="utf-8")
        expected = set(re.findall(r"\./files/(geist-mono-[a-z0-9-]+)\.woff2", index_css))
        self.assertEqual(set(packed), expected)
        for name, raw in packed.items():
            self.assertEqual(raw, (MONO_PKG / "files" / f"{name}.woff2").read_bytes(), name)

    def test_require_dist_fails_when_built_dist_is_missing(self) -> None:
        from unittest import mock

        missing = REPO_PACK.parent / "__nonexistent_dist__"
        self.assertEqual(pwu._check_pack(missing, REPO_PACK), 0)
        self.assertEqual(pwu._check_pack(missing, REPO_PACK, require_dist=True), 1)
        # Single `is_file()` check: a disappearing index.html must never skip parity under --require-dist.
        with mock.patch.object(Path, "is_file", side_effect=[True, False]):
            self.assertEqual(pwu._check_pack(missing, REPO_PACK, require_dist=True), 1)


if __name__ == "__main__":
    unittest.main()
