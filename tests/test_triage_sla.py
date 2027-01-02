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
import urllib.error
from contextlib import redirect_stdout
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "ci"))
import triage_sla as ts  # noqa: E402

NOW = datetime(2026, 12, 30, 12, 0, tzinfo=timezone.utc)


def _raw(number, *, labels=(), assignees=(), age=timedelta(days=5), idle=None, pr=False, draft=None):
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
    if draft is not None:
        raw["draft"] = draft
    return raw


def _item(number, **kw):
    return ts.item_from_api(_raw(number, **kw))


DEFAULT_POLICY = ts.Policy()


def _plan(*items, policy=DEFAULT_POLICY):
    return ts.build_plan(items, NOW, policy)


TRIAGED = {"labels": ("P1-high", "bug"), "assignees": ("alice",)}


def _http_error(code, headers=None, body=b""):
    return urllib.error.HTTPError("https://api.github.com/x", code, "err", headers or {}, io.BytesIO(body))


class FakeClient:
    def __init__(self, fail=()):
        self.calls = []
        self.fail = set(fail)  # {("comment", 30), ("ensure",), ...}
        self.comments = {}  # {number: [body, ...]}

    def _record(self, call):
        self.calls.append(call)
        if call[:2] in self.fail or call[:1] in self.fail:
            raise _http_error(403, {"x-ratelimit-remaining": "0"})

    def ensure_label(self):
        self._record(("ensure",))

    def add_label(self, n):
        self._record(("add", n))

    def remove_label(self, n):
        self._record(("remove", n))

    def has_marker_comment(self, n, marker):
        if ("check_comments", n) in self.fail:
            raise _http_error(500)
        return any(body.startswith(marker) for body in self.comments.get(n, ()))

    def comment(self, n, body):
        self._record(("comment", n, body))
        self.comments.setdefault(n, []).append(body)


class FakeResponse:
    def __init__(self, body=b"[]", headers=None):
        self._body = body
        self.headers = headers or {}

    def read(self):
        return self._body

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


class ScriptedOpener:
    """按顺序返回响应或抛出异常的 urlopen 替身，并记录调用。"""

    def __init__(self, *outcomes):
        self.outcomes = list(outcomes)
        self.methods = []

    def __call__(self, req, timeout=None):
        self.methods.append(req.get_method())
        outcome = self.outcomes.pop(0)
        if isinstance(outcome, Exception):
            raise outcome
        return outcome


def _client(opener, start=1000.0):
    clock = {"t": start}
    sleeps = []

    def sleep(seconds):
        sleeps.append(seconds)
        clock["t"] += seconds

    gh = ts.GitHub("o/r", "tok", opener=opener, sleep=sleep, clock=lambda: clock["t"], monotonic=lambda: clock["t"])
    return gh, sleeps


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

    def test_draft_pr_is_counted_but_never_nudged(self):
        draft = _item(24, pr=True, age=timedelta(days=90), idle=timedelta(days=60), draft=True)
        ready = _item(25, pr=True, age=timedelta(days=90), idle=timedelta(days=60), draft=False)
        legacy = _item(26, pr=True, age=timedelta(days=90), idle=timedelta(days=60))  # 无 draft 字段
        plan = _plan(draft, ready, legacy)
        self.assertTrue(draft.draft)
        self.assertFalse(legacy.draft)
        self.assertEqual(plan.open_prs, 3)
        self.assertEqual([i.number for i in plan.nudge_pr], [25, 26])
        self.assertEqual([i.number for i in plan.draft_prs], [24])
        self.assertIn("草稿 PR 1 个不催办", ts.render_report(plan, DEFAULT_POLICY))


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
        self.assertEqual(kinds, ["ensure", "comment", "add", "remove", "comment"])
        self.assertEqual(client.calls[1][1], 30)
        self.assertIn(ts.ISSUE_MARKER, client.calls[1][2])
        self.assertEqual(client.calls[2], ("add", 30))
        self.assertEqual(client.calls[3], ("remove", 31))
        self.assertEqual(client.calls[4][1], 32)
        self.assertIn(ts.PR_MARKER, client.calls[4][2])
        self.assertNotIn(("add", 33), client.calls)  # 已处置的 Issue 不催 triage，也不被自动关闭

    def test_failed_reminder_leaves_issue_unlabelled_so_next_run_retries(self):
        client = FakeClient(fail={("comment", 30)})
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            failures = ts.apply_plan(self._mixed_plan(), client, ts.Policy(), NOW)
        self.assertNotIn(("add", 30), client.calls)  # 评论失败就不打标签
        self.assertIn(("remove", 31), client.calls)  # 其余条目照常处理
        self.assertEqual(client.calls[-1][:2], ("comment", 32))
        self.assertEqual(len(failures), 1)
        self.assertIn("#30 comment", failures[0])
        # 下一轮：仍无标签 -> 仍在 add_label 计划里，提醒不会丢
        self.assertEqual([i.number for i in _plan(_item(30)).add_label], [30])

    def test_one_failure_does_not_abort_remaining_writes(self):
        client = FakeClient(fail={("remove", 31), ("ensure",)})
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            failures = ts.apply_plan(self._mixed_plan(), client, ts.Policy(), NOW)
        self.assertEqual([c[:2] for c in client.calls], [("ensure",), ("remove", 31), ("comment", 32)])
        self.assertEqual(len(failures), 2)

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

    def test_explicit_invalid_ceiling_is_a_clean_usage_error(self):
        for bad in ("abc", "0", "-3", "1.5"):
            with (
                self.subTest(bad=bad),
                self.assertRaises(SystemExit) as ctx,
                unittest.mock.patch("sys.stderr", io.StringIO()) as err,
            ):
                ts.parse_args(["--backlog-ceiling", bad])
            self.assertEqual(ctx.exception.code, 2)
            self.assertIn("积压上限必须为正整数", err.getvalue())

    def test_parse_args_does_not_evaluate_env_ceiling(self):
        with unittest.mock.patch.dict("os.environ", {"TRIAGE_BACKLOG_CEILING": "abc"}):
            self.assertIsNone(ts.parse_args([]).backlog_ceiling)
            self.assertEqual(ts.parse_args(["--backlog-ceiling", "7"]).backlog_ceiling, 7)

    def test_env_ceiling(self):
        cases = {"": None, "  ": None, "120": 120, " 80 ": 80, "abc": None, "0": None, "-5": None}
        for raw, want in cases.items():
            with self.subTest(raw=raw), unittest.mock.patch("sys.stderr", io.StringIO()) as err:
                self.assertEqual(ts.ceiling_from_env({"TRIAGE_BACKLOG_CEILING": raw}), want)
                warned = "::warning::" in err.getvalue()
                self.assertEqual(warned, raw.strip() not in ("", "120", "80"))

    def test_misconfigured_env_ceiling_does_not_abort_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "items.json"
            path.write_text(json.dumps([_raw(42)]), encoding="utf-8")
            for bad in ("abc", "0"):
                env = {"GITHUB_STEP_SUMMARY": "", "TRIAGE_BACKLOG_CEILING": bad}
                buf, err = io.StringIO(), io.StringIO()
                with (
                    self.subTest(bad=bad),
                    redirect_stdout(buf),
                    unittest.mock.patch("sys.stderr", err),
                    unittest.mock.patch.dict("os.environ", env),
                ):
                    rc = ts.main(["--items-json", str(path), "--now", NOW.isoformat()])
                self.assertEqual(rc, 0)
                self.assertIn("未设置", buf.getvalue())
                self.assertIn("#42", buf.getvalue())
                self.assertIn("TRIAGE_BACKLOG_CEILING", err.getvalue())
            with redirect_stdout(io.StringIO()) as ok_buf, unittest.mock.patch.dict(
                "os.environ", {"GITHUB_STEP_SUMMARY": "", "TRIAGE_BACKLOG_CEILING": "1"}
            ):
                ts.main(["--items-json", str(path), "--now", NOW.isoformat()])
            self.assertIn("积压上限：1（当前 1，未超出）", ok_buf.getvalue())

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


class RateLimitTests(unittest.TestCase):
    def test_retry_delay_follows_github_rules(self):
        now = 1000.0
        self.assertEqual(ts.retry_delay(403, {"Retry-After": "7"}, 0, now), 7.0)
        self.assertEqual(ts.retry_delay(429, {"retry-after": "3"}, 0, now), 3.0)
        self.assertEqual(ts.retry_delay(403, {"Retry-After": "99999"}, 0, now), ts.MAX_WAIT_S)
        primary = {"x-ratelimit-remaining": "0", "x-ratelimit-reset": "1030"}
        self.assertEqual(ts.retry_delay(403, primary, 0, now), 31.0)
        self.assertEqual(ts.retry_delay(429, {}, 0, now), ts.SECONDARY_LIMIT_WAIT_S)
        self.assertEqual(ts.retry_delay(429, {}, 1, now), 2 * ts.SECONDARY_LIMIT_WAIT_S)
        body = '{"message": "You have exceeded a secondary rate limit."}'
        self.assertEqual(ts.retry_delay(403, {"x-ratelimit-remaining": "4000"}, 0, now, body), 60.0)
        self.assertEqual(ts.retry_delay(502, {}, 0, now), 2.0)

    def test_non_rate_limit_errors_are_not_retried(self):
        perm = '{"message": "Resource not accessible by integration"}'
        self.assertIsNone(ts.retry_delay(403, {"x-ratelimit-remaining": "4000"}, 0, 1000.0, perm))
        for code in (400, 401, 404, 410, 422):
            with self.subTest(code=code):
                self.assertIsNone(ts.retry_delay(code, {}, 0, 1000.0))

    def test_request_retries_after_secondary_limit_then_succeeds(self):
        opener = ScriptedOpener(_http_error(403, {"Retry-After": "5"}), FakeResponse(b'{"id": 1}'))
        gh, sleeps = _client(opener)
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            data, _ = gh.request("POST", "/repos/o/r/issues/1/comments", {"body": "x"})
        self.assertEqual(data, {"id": 1})
        self.assertEqual(opener.methods, ["POST", "POST"])
        self.assertIn(5.0, sleeps)

    def test_request_gives_up_after_max_attempts(self):
        opener = ScriptedOpener(*[_http_error(429) for _ in range(ts.MAX_ATTEMPTS)])
        gh, _ = _client(opener)
        with unittest.mock.patch("sys.stderr", io.StringIO()), self.assertRaises(urllib.error.HTTPError):
            gh.request("POST", "/x", {})
        self.assertEqual(len(opener.methods), ts.MAX_ATTEMPTS)

    def test_permission_error_raises_immediately(self):
        opener = ScriptedOpener(_http_error(403, {"x-ratelimit-remaining": "10"}, b'{"message":"Forbidden"}'))
        gh, sleeps = _client(opener)
        with self.assertRaises(urllib.error.HTTPError):
            gh.request("POST", "/x", {})
        self.assertEqual((len(opener.methods), sleeps), (1, []))

    def test_network_error_is_retried(self):
        opener = ScriptedOpener(urllib.error.URLError("reset"), FakeResponse(b""))
        gh, sleeps = _client(opener)
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            self.assertEqual(gh.request("GET", "/x")[0], None)
        self.assertEqual(sleeps, [2.0])

    def test_network_error_on_post_is_not_blindly_retried(self):
        for exc in (urllib.error.URLError("timed out"), TimeoutError("read timed out"), _http_error(502)):
            with self.subTest(exc=type(exc).__name__):
                opener = ScriptedOpener(exc, FakeResponse(b'{"id": 1}'))
                gh, sleeps = _client(opener)
                with self.assertRaises(type(exc)):
                    gh.request("POST", "/repos/o/r/issues/1/comments", {"body": "x"})
                self.assertEqual((opener.methods, sleeps), (["POST"], []))

    def test_idempotent_requests_retry_5xx_and_timeouts(self):
        opener = ScriptedOpener(_http_error(502), TimeoutError("slow"), FakeResponse(b"[]"))
        gh, sleeps = _client(opener)
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            self.assertEqual(gh.request("GET", "/x")[0], [])
        self.assertEqual(sleeps, [2.0, 4.0])
        opener = ScriptedOpener(urllib.error.URLError("reset"), FakeResponse(b"[]"))
        gh, _ = _client(opener)
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            gh.add_label(7)  # 追加已有标签是 no-op，POST 声明为幂等
        self.assertEqual(opener.methods, ["POST", "POST"])

    def test_comment_timeout_that_landed_is_not_reposted(self):
        body = ts.issue_comment((ts.FACET_PRIORITY,), ts.Policy())
        bot = {"login": "github-actions[bot]", "type": "Bot"}
        page1 = FakeResponse(
            json.dumps([{"body": "unrelated"}]).encode(),
            {"Link": '<https://api.github.com/repos/o/r/issues/1/comments?page=2>; rel="next"'},
        )
        page2 = FakeResponse(json.dumps([{"body": body, "user": bot}]).encode())
        opener = ScriptedOpener(urllib.error.URLError("timed out"), page1, page2)
        gh, _ = _client(opener)
        gh.comment(1, body)
        self.assertEqual(opener.methods, ["POST", "GET", "GET"])

    def test_has_marker_comment_ignores_spoofed_non_bot_authors(self):
        marker = ts.ISSUE_MARKER
        spoofs = [
            {"body": marker, "user": {"login": "random-user", "type": "User"}},
            {"body": marker, "user": {"login": "github-actions[bot]", "type": "User"}},
            {"body": marker},
        ]
        bot_hit = {"body": marker, "user": {"login": "github-actions[bot]", "type": "Bot"}}
        opener = ScriptedOpener(
            FakeResponse(
                json.dumps(spoofs).encode(),
                {"Link": '<https://api.github.com/repos/o/r/issues/9/comments?page=2>; rel="next"'},
            ),
            FakeResponse(json.dumps([]).encode()),
        )
        gh, _ = _client(opener)
        self.assertFalse(gh.has_marker_comment(9, marker))

        opener2 = ScriptedOpener(
            FakeResponse(
                json.dumps(spoofs).encode(),
                {"Link": '<https://api.github.com/repos/o/r/issues/9/comments?page=2>; rel="next"'},
            ),
            FakeResponse(json.dumps([bot_hit]).encode()),
        )
        gh2, _ = _client(opener2)
        self.assertTrue(gh2.has_marker_comment(9, marker))

    def test_comment_timeout_that_did_not_land_raises_without_repost(self):
        body = ts.pr_comment(_item(2, pr=True, idle=timedelta(days=20)), NOW)
        other = FakeResponse(json.dumps([{"body": "other"}]).encode())
        for check in (other, FakeResponse(b"<html>"), _http_error(404)):
            with self.subTest(check=type(check).__name__):
                opener = ScriptedOpener(_http_error(504), check)
                gh, _ = _client(opener)
                with self.assertRaises(urllib.error.HTTPError):
                    gh.comment(2, body)
                self.assertEqual(opener.methods, ["POST", "GET"])

    def test_comment_client_error_skips_landing_check(self):
        opener = ScriptedOpener(_http_error(422))
        gh, _ = _client(opener)
        with self.assertRaises(urllib.error.HTTPError):
            gh.comment(3, "x")
        self.assertEqual(opener.methods, ["POST"])

    def test_non_json_response_is_a_per_item_failure_not_a_crash(self):
        class HtmlClient(FakeClient):
            def comment(self, n, body):
                self.calls.append(("comment", n))
                json.loads("<html>502 Bad Gateway</html>")

        client = HtmlClient()
        plan = _plan(_item(60), _item(61, pr=True, idle=timedelta(days=20), age=timedelta(days=20)))
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            failures = ts.apply_plan(plan, client, ts.Policy(), NOW)
        self.assertEqual([c[:2] for c in client.calls], [("ensure",), ("comment", 60), ("comment", 61)])
        self.assertNotIn(("add", 60), client.calls)
        self.assertEqual(len(failures), 2)

    def test_writes_are_paced_and_reads_are_not(self):
        opener = ScriptedOpener(*[FakeResponse() for _ in range(5)])
        gh, sleeps = _client(opener)
        gh.request("GET", "/a")
        gh.request("GET", "/b")
        self.assertEqual(sleeps, [])
        gh.request("POST", "/c", {})
        gh.request("POST", "/d", {})
        gh.request("DELETE", "/e")
        self.assertEqual(sleeps, [ts.WRITE_INTERVAL_S, ts.WRITE_INTERVAL_S])

    def test_retry_after_label_failure_does_not_double_post_issue_comment(self):
        client = FakeClient(fail={("add", 70)})
        plan = _plan(_item(70))
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            first_failures = ts.apply_plan(plan, client, ts.Policy(), NOW)
        self.assertEqual(len(first_failures), 1)
        self.assertEqual(sum(1 for c in client.calls if c[:2] == ("comment", 70)), 1)
        # Retry once label writes recover: existing marker skips duplicate comment and applies label.
        client.fail.clear()
        second_failures = ts.apply_plan(plan, client, ts.Policy(), NOW)
        self.assertEqual(second_failures, [])
        self.assertEqual(sum(1 for c in client.calls if c[:2] == ("comment", 70)), 1)
        self.assertEqual(sum(1 for c in client.calls if c == ("add", 70)), 2)

    def test_comment_check_failure_fails_safe_without_posting(self):
        client = FakeClient(fail={("check_comments", 71)})
        plan = _plan(_item(71))
        with unittest.mock.patch("sys.stderr", io.StringIO()):
            failures = ts.apply_plan(plan, client, ts.Policy(), NOW)
        self.assertEqual(len(failures), 1)
        self.assertEqual(sum(1 for c in client.calls if c[:2] == ("comment", 71)), 0)
        self.assertEqual(sum(1 for c in client.calls if c == ("add", 71)), 0)

    def test_main_exits_nonzero_when_writes_fail(self):
        class Boom(FakeClient):
            def open_items(self):
                return [_raw(50)]

        client = Boom(fail={("comment", 50)})
        env = {"GITHUB_STEP_SUMMARY": "", "TRIAGE_BACKLOG_CEILING": ""}
        with (
            unittest.mock.patch.object(ts, "GitHub", lambda *a, **k: client),
            unittest.mock.patch.dict("os.environ", env),
            redirect_stdout(io.StringIO()),
            unittest.mock.patch("sys.stderr", io.StringIO()) as err,
        ):
            rc = ts.main(["--repo", "o/r", "--apply", "--now", NOW.isoformat()])
        self.assertEqual(rc, 1)
        self.assertNotIn(("add", 50), client.calls)
        self.assertIn("1 个写操作失败", err.getvalue())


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
        # 仓库已迁到 maiyulao-collective：守卫写旧名会让 job 每天静默 skipped
        guards = re.findall(r"^\s*if:\s*(.+)$", wf, re.MULTILINE)
        self.assertEqual(len(guards), 2)
        for g in guards:
            self.assertIn("github.repository == 'maiyulao-collective/maiyulao-cad'", g)
        # cron 仅跑只读报告；写操作必须显式 workflow_dispatch + apply=true
        self.assertIn("github.event_name == 'schedule' || inputs.apply != true", guards[0])
        self.assertIn("github.event_name == 'workflow_dispatch' && inputs.apply == true", guards[1])
        self.assertRegex(wf, r"default:\s*false")
        self.assertRegex(wf, r"uses:\s*actions/checkout@[0-9a-f]{40}\b")
        self.assertNotIn("actions/checkout@v7", wf)
        self.assertNotIn("daugf2527", wf)

    def test_contributing_documents_draft_exemption(self):
        text = (REPO / "CONTRIBUTING.md").read_text(encoding="utf-8")
        self.assertIn("Draft PRs are not nudged", text)


if __name__ == "__main__":
    unittest.main()
