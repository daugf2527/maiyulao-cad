"""scripts/ci/verify_docs_identity.py 的正反例测试（Refs #1209）。

只依赖标准库，可用 ``python3 -m unittest tests/test_docs_identity.py`` 直接运行。
"""

from __future__ import annotations

import datetime as dt
import io
import shutil
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "ci"))
import verify_docs_identity as gate  # noqa: E402

TODAY = dt.date(2026, 12, 30)
CURRENT = (13, 5, 0)
GOOD = "> **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2026-12-30 · **Applies to:** v13.5.0"


def _doc(header: str | None, title: str = "# Title") -> str:
    lines = [title, ""]
    if header is not None:
        lines += [header, ""]
    return "\n".join(lines + ["Body."]) + "\n"


def _run(docs: dict[str, str], baseline: list[str] | None = None, **kw) -> gate.Report:
    kw.setdefault("today", TODAY)
    kw.setdefault("current_version", CURRENT)
    return gate.check(docs, docs.__getitem__, baseline or [], **kw)


def _parse(header: str) -> gate.Identity:
    return gate.parse_header(header, today=TODAY, current_version=CURRENT)


class ParseHeaderTests(unittest.TestCase):
    def test_valid_header(self):
        ident = _parse(GOOD)
        self.assertEqual(ident.status, "active")
        self.assertEqual(ident.owners, ("@daugf2527",))
        self.assertEqual(ident.last_verified, TODAY)
        self.assertEqual(ident.applies_to, CURRENT)

    def test_multiple_owners_and_team(self):
        ident = _parse(GOOD.replace("@daugf2527", "@daugf2527, @acme/docs-team"))
        self.assertEqual(ident.owners, ("@daugf2527", "@acme/docs-team"))

    def test_older_version_and_draft_are_legal(self):
        ident = _parse(GOOD.replace("active", "draft").replace("v13.5.0", "v10.0.0"))
        self.assertEqual((ident.status, ident.applies_to), ("draft", (10, 0, 0)))

    def test_boundary_today_and_current_version_accepted(self):
        # 等于今天、等于当前版本都是合法边界
        _parse(GOOD)

    def test_future_date_tolerates_one_day_for_east_timezones(self):
        # UTC+8 维护者早上 8 点前填本地当天，CI 的 UTC 日期还是前一天：+1 天必须放行。
        ident = _parse(GOOD.replace("2026-12-30", "2026-12-31"))
        self.assertEqual(ident.last_verified, dt.date(2026, 12, 31))
        with self.assertRaisesRegex(gate.HeaderError, "按 UTC 计.*最晚 2026-12-31"):
            _parse(GOOD.replace("2026-12-30", "2027-01-01"))

    def test_default_clock_is_utc_date(self):
        # 前后各取一次 UTC 日期把调用夹住：即使恰好跨过 UTC 零点，结果也只能是其中之一。
        before = dt.datetime.now(dt.timezone.utc).date()
        got = gate._utc_today()
        after = dt.datetime.now(dt.timezone.utc).date()
        self.assertIn(got, {before, after})

    def test_default_today_is_utc_date(self):
        # 不传 --today 时 main() 用 _utc_today()；容忍 1 天后，“UTC 明天”的身份证总能通过，后天一定失败。
        # 时钟固定为同一天，main() 与断言读的是同一个“今天”，跨 UTC 零点也不会偶发失败。
        utc_today = dt.date(2026, 12, 31)
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch.object(gate, "_utc_today", return_value=utc_today):
            root = _git_repo(Path(tmp), {"docs/a.md": _doc(GOOD.replace(
                "2026-12-30", (utc_today + dt.timedelta(days=1)).isoformat()))})
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(["--repo", str(root)]), 0)
            (root / "docs" / "a.md").write_text(_doc(GOOD.replace(
                "2026-12-30", (utc_today + dt.timedelta(days=2)).isoformat())), encoding="utf-8")
            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(gate.main(["--repo", str(root)]), 1)
            self.assertIn("[DOC-ID-INVALID] docs/a.md", buf.getvalue())

    def test_rejections(self):
        cases = {
            "未知状态": GOOD.replace("active", "current"),
            "非法账号": GOOD.replace("@daugf2527", "daugf2527"),
            "账号含空格": GOOD.replace("@daugf2527", "@dau gf"),
            "日期格式": GOOD.replace("2026-12-30", "2026/12/30"),
            "不存在的日期": GOOD.replace("2026-12-30", "2026-02-30"),
            "超出时区容忍的未来日期": GOOD.replace("2026-12-30", "2027-01-01"),
            "版本缺 v": GOOD.replace("v13.5.0", "13.5.0"),
            "版本两段": GOOD.replace("v13.5.0", "v13.5"),
            "高于当前版本": GOOD.replace("v13.5.0", "v13.5.1"),
            "缺字段": GOOD.replace(" · **Applies to:** v13.5.0", ""),
            "重复字段": GOOD + " · **Owner:** @x",
            "未知字段": GOOD + " · **Reviewer:** @x",
            "空值": GOOD.replace("@daugf2527", ""),
            "无法解析": GOOD.replace("**Owner:**", "Owner:"),
        }
        for name, header in cases.items():
            with self.subTest(name), self.assertRaises(gate.HeaderError):
                _parse(header)


class CheckTests(unittest.TestCase):
    def test_new_doc_with_identity_passes(self):
        report = _run({"docs/new.md": _doc(GOOD)})
        self.assertEqual(report.errors, [])
        self.assertEqual(report.checked, 1)

    def test_new_doc_without_identity_fails(self):
        report = _run({"docs/new.md": _doc(None)})
        self.assertEqual(len(report.errors), 1)
        self.assertIn("[DOC-ID-MISSING] docs/new.md", report.errors[0])

    def test_header_outside_window_counts_as_missing(self):
        text = "\n" * gate.HEADER_WINDOW + GOOD + "\n"
        report = _run({"docs/new.md": text})
        self.assertIn("[DOC-ID-MISSING]", report.errors[0])

    def test_indented_header_is_not_an_identity(self):
        # 缩进 4 格是缩进代码块（展示模板用），不能当成真身份证；缩进 1 格也不认，要求顶格。
        for indent in ("    ", " "):
            with self.subTest(indent=len(indent)):
                report = _run({"docs/new.md": _doc(indent + GOOD)})
                self.assertIn("[DOC-ID-MISSING] docs/new.md", report.errors[0])
        # 正文已有真身份证时，缩进示例不会被算作“第二张”
        text = _doc(GOOD) + "\n    " + GOOD.replace("active", "current") + "\n"
        self.assertEqual(_run({"docs/a.md": text}).errors, [])

    def test_fenced_code_block_template_is_ignored(self):
        bad = GOOD.replace("active", "current")
        for fence in ("```", "~~~~", "```markdown"):
            with self.subTest(fence=fence):
                opener, closer = fence, fence[:3] if fence[0] == "`" else fence
                example = f"# T\n\n{opener}\n{bad}\n{closer}\n\n{GOOD}\n"
                self.assertEqual(_run({"docs/a.md": example}).errors, [])
                only_example = f"# T\n\n{opener}\n{GOOD}\n{closer}\n"
                self.assertIn("[DOC-ID-MISSING]", _run({"docs/a.md": only_example}).errors[0])
        # 闭合围栏比开启围栏短、或换了字符，都不算闭合：后面的行仍在代码块内
        unclosed = f"# T\n\n````\n```\n~~~~\n{GOOD}\n````\n"
        self.assertIn("[DOC-ID-MISSING]", _run({"docs/a.md": unclosed}).errors[0])

    def test_two_headers_rejected(self):
        report = _run({"docs/a.md": _doc(GOOD + "\n" + GOOD)})
        self.assertIn("[DOC-ID-INVALID]", report.errors[0])

    def test_invalid_header_fails_even_when_baselined(self):
        bad = GOOD.replace("active", "current")
        report = _run({"docs/a.md": _doc(bad)}, baseline=["docs/a.md"])
        self.assertTrue(any("[DOC-ID-INVALID] docs/a.md" in e for e in report.errors))

    def test_baselined_doc_without_identity_passes(self):
        self.assertEqual(_run({"docs/old.md": _doc(None)}, baseline=["docs/old.md"]).errors, [])

    def test_baseline_ratchet_requires_removal_once_identified(self):
        report = _run({"docs/old.md": _doc(GOOD)}, baseline=["docs/old.md"])
        self.assertEqual(len(report.errors), 1)
        self.assertIn("[DOC-ID-BASELINE] docs/old.md 已带身份证", report.errors[0])

    def test_baseline_rejects_stale_duplicate_and_exempt_entries(self):
        docs = {
            "docs/old.md": _doc(None),
            "CHANGELOG.md": "# Changelog\n",
            "docs/archive/plan.md": _doc(None),
        }
        baseline = ["docs/old.md", "docs/old.md", "docs/gone.md", "CHANGELOG.md", "docs/archive/plan.md"]
        errors = _run(docs, baseline=baseline).errors
        joined = "\n".join(errors)
        self.assertIn("docs/old.md 在基线中重复登记", joined)
        self.assertIn("docs/gone.md 已不是受跟踪", joined)
        self.assertIn("CHANGELOG.md 属于豁免", joined)
        self.assertIn("docs/archive/plan.md 属于豁免", joined)
        self.assertEqual(len(errors), 4)

    def test_exempt_files_are_skipped(self):
        docs = {
            "CHANGELOG.md": "# Changelog\n",
            ".github/PULL_REQUEST_TEMPLATE.md": "## Summary\n",
            "tests/fixtures/PROVENANCE.md": "# Provenance\n",
        }
        report = _run(docs)
        self.assertEqual((report.errors, report.checked), ([], 0))

    def test_archive_dir_needs_no_identity_but_must_say_archived(self):
        archived = GOOD.replace("active", "archived")
        self.assertEqual(_run({"docs/archive/a.md": _doc(None)}).errors, [])
        self.assertEqual(_run({"docs/archive/a.md": _doc(archived)}).errors, [])
        errors = _run({"docs/archive/a.md": _doc(GOOD)}).errors
        self.assertIn("[DOC-ID-ARCHIVE] docs/archive/a.md 位于 archive/", errors[0])

    def test_archived_status_outside_archive_dir_rejected(self):
        errors = _run({"docs/a.md": _doc(GOOD.replace("active", "archived"))}).errors
        self.assertIn("[DOC-ID-ARCHIVE] docs/a.md 标为 archived", errors[0])

    def test_archive_segment_must_be_a_directory(self):
        # 文件名里含 archive 不等于在归档目录
        self.assertFalse(gate.is_archive_path("docs/archive.md"))
        self.assertTrue(gate.is_archive_path("web/docs/archive/old.md"))

    def test_staleness_is_warning_by_default_and_error_when_strict(self):
        old = GOOD.replace("2026-12-30", "2026-07-02")  # 181 天
        edge = GOOD.replace("2026-12-30", "2026-07-03")  # 恰好 180 天
        docs = {"docs/old.md": _doc(old), "docs/edge.md": _doc(edge)}
        report = _run(docs)
        self.assertEqual(report.errors, [])
        self.assertEqual(len(report.warnings), 1)
        self.assertIn("[DOC-ID-STALE] docs/old.md 已 181 天", report.warnings[0])
        strict = _run(docs, strict_staleness=True)
        self.assertEqual((len(strict.errors), strict.warnings), (1, []))

    def test_archived_docs_never_stale(self):
        old_archived = GOOD.replace("active", "archived").replace("2026-12-30", "2020-01-01")
        report = _run({"docs/archive/a.md": _doc(old_archived)}, strict_staleness=True)
        self.assertEqual((report.errors, report.warnings), ([], []))

    def test_new_baseline_entry_relative_to_base_rejected(self):
        # 复核反例：新建缺证文档并顺手往基线加一行，不能绕过门禁。
        docs = {"docs/old.md": _doc(None), "docs/zz_new.md": _doc(None)}
        baseline = ["docs/old.md", "docs/zz_new.md"]
        self.assertEqual(_run(docs, baseline=baseline).errors, [])  # 不比较时无法识别
        errors = _run(docs, baseline=baseline, base_baseline=["docs/old.md"]).errors
        self.assertEqual(len(errors), 1)
        self.assertIn("[DOC-ID-BASELINE] docs/zz_new.md 是相对基准分支新增的基线登记", errors[0])

    def test_baseline_shrinking_relative_to_base_passes(self):
        docs = {"docs/old.md": _doc(None), "docs/fixed.md": _doc(GOOD)}
        report = _run(docs, baseline=["docs/old.md"], base_baseline=["docs/old.md", "docs/fixed.md"])
        self.assertEqual(report.errors, [])

    def test_baseline_comments_and_blank_lines(self):
        self.assertEqual(gate.parse_baseline("# 注释\n\nREADME.md  # 行尾注释\n docs/a.md \n"), ["README.md", "docs/a.md"])


def _git_repo(root: Path, docs: dict[str, str], baseline: str = "") -> Path:
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    (root / "package.json").write_text('{"version": "13.5.0"}', encoding="utf-8")
    (root / "scripts" / "ci").mkdir(parents=True)
    (root / gate.BASELINE_REL).write_text(baseline, encoding="utf-8")
    for rel, text in docs.items():
        (root / rel).parent.mkdir(parents=True, exist_ok=True)
        (root / rel).write_text(text, encoding="utf-8")
    subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
    return root


def _commit(root: Path, msg: str) -> None:
    subprocess.run(
        ["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
         "commit", "-q", "--no-gpg-sign", "-m", msg],
        check=True,
    )


class RepositoryTests(unittest.TestCase):
    def test_repository_passes_gate(self):
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = gate.main(["--repo", str(REPO)])
        self.assertEqual(rc, 0, buf.getvalue())

    @unittest.skipUnless(shutil.which("git"), "需要 git")
    def test_new_untracked_doc_in_real_git_repo_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "package.json").write_text('{"version": "13.5.0"}', encoding="utf-8")
            (root / "scripts" / "ci").mkdir(parents=True)
            (root / gate.BASELINE_REL).write_text("README.md\n", encoding="utf-8")
            (root / "README.md").write_text("# Readme\n", encoding="utf-8")
            (root / "docs").mkdir()
            (root / "docs" / "new.md").write_text("# New\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = gate.main(["--repo", str(root), "--today", "2026-12-30"])
            self.assertEqual(rc, 1)
            self.assertIn("[DOC-ID-MISSING] docs/new.md", buf.getvalue())
            self.assertNotIn("README.md", buf.getvalue().split("门禁失败")[0])

            (root / "docs" / "new.md").write_text(_doc(GOOD), encoding="utf-8")
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(["--repo", str(root), "--today", "2026-12-30"]), 0)

    @unittest.skipUnless(shutil.which("git"), "需要 git")
    def test_baselined_doc_deleted_in_real_git_repo_requires_baseline_sync(self):
        # 合入主干时并发 PR 删掉了基线里的文档：基线必须同步删行，不能留死条目。
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "package.json").write_text('{"version": "13.5.0"}', encoding="utf-8")
            (root / "scripts" / "ci").mkdir(parents=True)
            (root / "docs").mkdir()
            (root / "docs" / "plan.md").write_text("# Plan\n", encoding="utf-8")
            (root / gate.BASELINE_REL).write_text("docs/plan.md\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(["--repo", str(root), "--today", "2026-12-30"]), 0)

            subprocess.run(["git", "-C", str(root), "rm", "-q", "-f", "docs/plan.md"], check=True)
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = gate.main(["--repo", str(root), "--today", "2026-12-30"])
            self.assertEqual(rc, 1)
            self.assertIn("[DOC-ID-BASELINE] docs/plan.md 已不是受跟踪的 .md 文件", buf.getvalue())

            (root / gate.BASELINE_REL).write_text("# 基线已清空\n", encoding="utf-8")
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(["--repo", str(root), "--today", "2026-12-30"]), 0)

    @unittest.skipUnless(shutil.which("git"), "需要 git")
    def test_base_ref_rejects_new_baseline_entry_in_real_git_repo(self):
        # 复核实测场景：base 上基线只有 docs/old.md，PR 新建缺证 docs/zz_new.md 并往基线追加一行。
        with tempfile.TemporaryDirectory() as tmp:
            root = _git_repo(Path(tmp), {"docs/old.md": "# Old\n"}, baseline="docs/old.md\n")
            _commit(root, "base")
            subprocess.run(["git", "-C", str(root), "tag", "base"], check=True)
            (root / "docs" / "zz_new.md").write_text("# New\n", encoding="utf-8")
            (root / gate.BASELINE_REL).write_text("docs/old.md\ndocs/zz_new.md\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            args = ["--repo", str(root), "--today", "2026-12-30"]

            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(args), 0)  # 不给 base 时只能做自洽校验
            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(gate.main(args + ["--base-ref", "base"]), 1)
            self.assertIn("[DOC-ID-BASELINE] docs/zz_new.md 是相对基准分支新增的基线登记", buf.getvalue())
            self.assertNotIn("docs/old.md", buf.getvalue())

            # 正确做法：基线不动、新文档带证
            (root / gate.BASELINE_REL).write_text("docs/old.md\n", encoding="utf-8")
            (root / "docs" / "zz_new.md").write_text(_doc(GOOD), encoding="utf-8")
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(args + ["--base-ref", "base"]), 0)

            # base 解析不到：失败关闭
            with redirect_stdout(io.StringIO()), self.assertRaises(SystemExit) as cm:
                gate.main(args + ["--base-ref", "no-such-ref"])
            self.assertIn("无法解析", str(cm.exception.code))

    @unittest.skipUnless(shutil.which("git"), "需要 git")
    def test_base_ref_without_baseline_file_compares_with_base_docs(self):
        # 门禁首次上线的 PR：base 上还没有基线文件，基线只能登记 base 上已跟踪的存量 .md；
        # 首发 PR 顺手新建缺证文档并写进基线，同样要被拦下（Codex HOLD 的首发变体）。
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            (root / "docs").mkdir()
            (root / "docs" / "old.md").write_text("# Old\n", encoding="utf-8")
            (root / "docs" / "notes.txt").write_text("x\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            _commit(root, "base")
            subprocess.run(["git", "-C", str(root), "tag", "base"], check=True)
            _git_repo(root, {"docs/old.md": "# Old\n"}, baseline="docs/old.md\n")
            args = ["--repo", str(root), "--today", "2026-12-30", "--base-ref", "base"]
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = gate.main(args)
            self.assertEqual(rc, 0, buf.getvalue())
            self.assertIn("::notice::", buf.getvalue())

            (root / "docs" / "zz_new.md").write_text("# New\n", encoding="utf-8")
            (root / gate.BASELINE_REL).write_text("docs/old.md\ndocs/zz_new.md\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(gate.main(args), 1)
            out = buf.getvalue()
            self.assertIn("[DOC-ID-BASELINE] docs/zz_new.md 是相对基准分支新增的基线登记", out)
            self.assertNotIn("docs/old.md 是相对", out)

            # 正确做法：新文档带证、不进基线
            (root / gate.BASELINE_REL).write_text("docs/old.md\n", encoding="utf-8")
            (root / "docs" / "zz_new.md").write_text(_doc(GOOD), encoding="utf-8")
            subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main(args), 0)

    def test_static_gates_job_runs_gate_and_its_tests(self):
        # 防止合并 ci.yml 冲突时丢掉本门禁或相邻门禁（如 API 稳定性门禁）。
        ci = (REPO / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        for needle in (
            "python3 scripts/ci/verify_docs_identity.py",
            'docs_id_args=(--base-ref "${BASE_SHA}")',
            'verify_docs_identity.py "${docs_id_args[@]}"',
            'verify_reason_codes_frozen.py --base-ref "${BASE_SHA}"',
            "python3 -m unittest tests/test_docs_identity.py",
            "python3 scripts/ci/verify_api_stability.py",
        ):
            self.assertEqual(ci.count(needle), 1, needle)
        self.assertNotRegex(ci, r"(?m)^(<{7}|={7}|>{7})")


if __name__ == "__main__":
    unittest.main()
