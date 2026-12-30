"""scripts/ci/triage_sla.py 的正反例测试（#1210 Issue/PR triage SLA）。

只依赖标准库；判定逻辑为纯函数，不访问网络。
"""

from __future__ import annotations

import io
import json
import re
import sys
import tempfile
import unittest
import unittest.mock
from contextlib import redirect_stdout
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "ci"))
import triage_sla as ts  # noqa: E402

NOW = datetime(2026, 12, 30, 12, 0, tzinfo=timezone.utc)


def _raw(number, *, labels=(), assignees=(), age=timedelta(days=5), idle=None, pr=False):
    created = NOW - age
    updated = NOW - (idle if idle is not None else age)
    raw = {
        "number": number,
        "title": f"item {number}",
        "labels": [{"name": n} for n in labels],
        "assignees": [{"login": a} for a in assignees],
        "created_at": created.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "updated_at": updated.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "html_url": f"https://github.com/o/r/issues/{number}",
    }
    if pr:
        raw["pull_request"] = {"url": "x"}
    return raw


def _item(number, **kw):
    return ts.item_from_api(_raw(number, **kw))


DEFAULT_POLICY = ts.Policy()


def _plan(*items, policy=DEFAULT_POLICY):
    return ts.build_plan(items, NOW, policy)


TRIAGED = {"labels": ("P1-high", "bug"), "assignees": ("alice",)}


class FakeClient:
    def __init__(self):
        self.calls = []

    def ensure_label(self):
        self.calls.append(("ensure",))

    def add_label(self, n):
        self.calls.append(("add", n))

    def remove_label(self, n):
        self.calls.append(("remove", n))

    def comment(self, n, body):
        self.calls.append(("comment", n, body))


class IssueTriageTests(unittest.TestCase):
    def test_fully_triaged_issue_is_not_flagged(self):
        plan = _plan(_item(1, **TRIAGED))
        self.assertEqual(plan.untriaged, [])
        self.assertEqual(plan.add_label, [])

    def test_unlabelled_issue_past_sla_reports_every_missing_facet(self):
        plan = _plan(_item(2))
        self.assertEqual(len(plan.untriaged), 1)
        _, facets = plan.untriaged[0]
        self.assertEqual(facets, (ts.FACET_PRIORITY, ts.FACET_TYPE, ts.FACET_CLAIM))
        self.assertEqual([i.number for i in plan.add_label], [2])

    def test_sla_boundary_exactly_48h_is_flagged_just_before_is_not(self):
        at = _plan(_item(3, age=timedelta(hours=48)))
        before = _plan(_item(4, age=timedelta(hours=48) - timedelta(seconds=1)))
        self.assertEqual([i.number for i, _ in at.untriaged], [3])
        self.assertEqual(before.untriaged, [])
        self.assertEqual(before.add_label, [])

    def test_custom_triage_window_is_respected(self):
        plan = _plan(_item(5, age=timedelta(hours=30)), policy=ts.Policy(triage_hours=24))
        self.assertEqual([i.number for i, _ in plan.untriaged], [5])

    def test_missing_only_priority(self):
        plan = _plan(_item(6, labels=("bug",), assignees=("bob",)))
        self.assertEqual(plan.untriaged[0][1], (ts.FACET_PRIORITY,))

    def test_two_priority_labels_is_a_conflict(self):
        plan = _plan(_item(7, labels=("P0-critical", "P2-debt", "bug"), assignees=("bob",)))
        self.assertEqual(plan.untriaged[0][1], (ts.FACET_PRIORITY_CONFLICT,))

    def test_claimable_label_satisfies_claim_without_assignee(self):
        for claim in ts.CLAIMABLE_LABELS:
            with self.subTest(claim=claim):
                plan = _plan(_item(8, labels=("P3-later", "enhancement", claim)))
                self.assertEqual(plan.untriaged, [])

    def test_label_matching_is_case_insensitive(self):
        plan = _plan(_item(9, labels=("p1-HIGH", "Bug"), assignees=("a",)))
        self.assertEqual(plan.untriaged, [])

    def test_rfc_counts_as_type(self):
        plan = _plan(_item(10, labels=("P3-later", "rfc"), assignees=("a",)))
        self.assertEqual(plan.untriaged, [])

    def test_already_labelled_untriaged_issue_is_not_relabelled(self):
        plan = _plan(_item(11, labels=(ts.NEEDS_TRIAGE,)))
        self.assertEqual([i.number for i, _ in plan.untriaged], [11])
        self.assertEqual(plan.add_label, [])

    def test_needs_triage_removed_once_triaged(self):
        plan = _plan(_item(12, labels=("P2-debt", "documentation", ts.NEEDS_TRIAGE), assignees=("a",)))
        self.assertEqual([i.number for i in plan.remove_label], [12])
        self.assertEqual(plan.untriaged, [])

    def test_disposition_labels_go_to_close_list_not_triage(self):
        for lb in ts.DISPOSITION_LABELS:
            with self.subTest(label=lb):
                plan = _plan(_item(13, labels=(lb, ts.NEEDS_TRIAGE)))
                self.assertEqual([i.number for i in plan.to_close], [13])
                self.assertEqual(plan.untriaged, [])
                self.assertEqual([i.number for i in plan.remove_label], [13])


class PullRequestTests(unittest.TestCase):
    def test_prs_never_enter_issue_triage(self):
        plan = _plan(_item(20, pr=True, idle=timedelta(days=1)))
        self.assertEqual((plan.open_prs, plan.open_issues), (1, 0))
        self.assertEqual(plan.untriaged, [])
        self.assertEqual(plan.add_label, [])

    def test_stale_boundary_14_days(self):
        stale = _item(21, pr=True, age=timedelta(days=30), idle=timedelta(days=14))
        fresh = _item(22, pr=True, age=timedelta(days=30), idle=timedelta(days=14) - timedelta(seconds=1))
        plan = _plan(stale, fresh)
        self.assertEqual([i.number for i in plan.nudge_pr], [21])

    def test_old_but_active_pr_is_not_nudged(self):
        plan = _plan(_item(23, pr=True, age=timedelta(days=90), idle=timedelta(hours=2)))
        self.assertEqual(plan.nudge_pr, [])


class ApplyAndReportTests(unittest.TestCase):
    def _mixed_plan(self):
        return _plan(
            _item(30),
            _item(31, labels=("P1-high", "bug", ts.NEEDS_TRIAGE), assignees=("a",)),
            _item(32, pr=True, idle=timedelta(days=20), age=timedelta(days=20)),
            _item(33, labels=("duplicate",)),
        )

    def test_apply_only_labels_and_comments(self):
        client = FakeClient()
        ts.apply_plan(self._mixed_plan(), client, ts.Policy(), NOW)
        kinds = [c[0] for c in client.calls]
        self.assertEqual(kinds, ["ensure", "add", "comment", "remove", "comment"])
        self.assertEqual(client.calls[1], ("add", 30))
        self.assertIn(ts.ISSUE_MARKER, client.calls[2][2])
        self.assertEqual(client.calls[3], ("remove", 31))
        self.assertEqual(client.calls[4][1], 32)
        self.assertIn(ts.PR_MARKER, client.calls[4][2])
        self.assertNotIn(("add", 33), client.calls)  # 已处置的 Issue 不催 triage，也不被自动关闭

    def test_nothing_to_do_makes_no_calls(self):
        client = FakeClient()
        ts.apply_plan(_plan(_item(34, **TRIAGED)), client, ts.Policy(), NOW)
        self.assertEqual(client.calls, [])

    def test_report_counts_and_ceiling(self):
        plan = self._mixed_plan()
        unset = ts.render_report(plan, ts.Policy())
        self.assertIn("开放 Issue：3；开放 PR：1；合计：4", unset)
        self.assertIn("未设置", unset)
        self.assertIn("超出", ts.render_report(plan, ts.Policy(backlog_ceiling=3)))
        self.assertIn("未超出", ts.render_report(plan, ts.Policy(backlog_ceiling=4)))

    def test_issue_comment_lists_missing_facets(self):
        body = ts.issue_comment((ts.FACET_PRIORITY, ts.FACET_CLAIM), ts.Policy())
        self.assertIn("48 小时", body)
        self.assertIn(ts.FACET_TEXT[ts.FACET_PRIORITY], body)
        self.assertNotIn(ts.FACET_TEXT[ts.FACET_TYPE], body)


class ParsingTests(unittest.TestCase):
    def test_parse_ts_is_utc_aware(self):
        dt = ts.parse_ts("2026-12-30T10:09:13Z")
        self.assertEqual(dt.tzinfo, timezone.utc)
        self.assertEqual(ts.parse_ts("2026-12-30T18:09:13+08:00"), dt)

    def test_next_link(self):
        hdr = '<https://api.github.com/r?page=2>; rel="next", <https://api.github.com/r?page=5>; rel="last"'
        self.assertEqual(ts.next_link(hdr), "https://api.github.com/r?page=2")
        self.assertIsNone(ts.next_link('<https://api.github.com/r?page=1>; rel="prev"'))
        self.assertIsNone(ts.next_link(""))

    def test_rejects_non_positive_thresholds(self):
        for argv in (["--triage-hours", "0"], ["--stale-pr-days", "-1"], ["--backlog-ceiling", "0"]):
            with (
                self.subTest(argv=argv),
                self.assertRaises(SystemExit),
                redirect_stdout(io.StringIO()),
                unittest.mock.patch("sys.stderr", io.StringIO()),
            ):
                ts.parse_args(argv)

    def test_offline_cli_report_and_apply_guard(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "items.json"
            path.write_text(json.dumps([_raw(40), _raw(41, pr=True, idle=timedelta(days=15))]), encoding="utf-8")
            buf = io.StringIO()
            with redirect_stdout(buf), unittest.mock.patch.dict("os.environ", {"GITHUB_STEP_SUMMARY": ""}):
                rc = ts.main(["--items-json", str(path), "--now", NOW.isoformat()])
            self.assertEqual(rc, 0)
            self.assertIn("#40", buf.getvalue())
            self.assertIn("#41", buf.getvalue())
            with redirect_stdout(io.StringIO()), unittest.mock.patch("sys.stderr", io.StringIO()):
                self.assertEqual(ts.main(["--items-json", str(path), "--apply"]), 2)


class PolicyConsistencyTests(unittest.TestCase):
    """CONTRIBUTING、工作流与脚本默认值必须一致，避免规则漂移。"""

    def test_contributing_documents_script_thresholds(self):
        text = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        self.assertIn("## Triage & SLA", text)
        self.assertIn(f"{ts.Policy.triage_hours:g} hours", text)
        self.assertIn(f"{ts.Policy.stale_pr_days:g} days", text)
        for name in (*ts.PRIORITY_LABELS, *ts.TYPE_LABELS, *ts.CLAIMABLE_LABELS, *ts.DISPOSITION_LABELS, ts.NEEDS_TRIAGE):
            self.assertIn(f"`{name}`", text, name)

    def test_workflow_is_scheduled_least_privilege_and_safe(self):
        wf = (REPO / ".github" / "workflows" / "triage.yml").read_text(encoding="utf-8")
        self.assertRegex(wf, r"schedule:\s*\n\s*- cron:")
        self.assertIn("scripts/ci/triage_sla.py --apply", wf)
        self.assertIn("issues: write", wf)
        self.assertIn("pull-requests: write", wf)
        self.assertNotIn("pull_request_target", wf)
        self.assertNotRegex(wf, r"contents:\s*write")
        self.assertIsNone(re.search(r"\bgh (issue|pr) close\b", wf))


if __name__ == "__main__":
    unittest.main()
