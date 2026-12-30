#!/usr/bin/env python3
"""Issue/PR triage SLA 守卫（#1210）。

把 CONTRIBUTING.md「Triage & SLA」一节写成可执行规则，每天由
``.github/workflows/triage.yml`` 运行一次：

* 新 Issue 创建满 ``--triage-hours``（默认 48h）后，必须同时具备
  - 恰好一个优先级标签（``P0-critical``/``P1-high``/``P2-debt``/``P3-later``）；
  - 至少一个类型标签（``bug``/``enhancement``/``documentation``/``rfc``/...）；
  - 认领状态：有 assignee，或显式挂 ``help wanted``/``good first issue`` 待认领。
  缺任一项就打 ``needs-triage`` 并留一次提醒；补齐后自动摘掉该标签。
* 已打 ``duplicate``/``invalid``/``wontfix`` 的开放 Issue 视为已处置但未关闭，
  只列入报告，由人工在每周 triage 时关闭（脚本不自动关闭任何 Issue/PR）。
* PR 超过 ``--stale-pr-days``（默认 14 天）无任何动态，留一条催办评论；
  评论本身刷新 ``updated_at``，因此同一 PR 至多每 14 天被催一次。

默认只读（打印报告 + 写 ``$GITHUB_STEP_SUMMARY``）；``--apply`` 才会写标签/评论。
只依赖标准库，判定逻辑为纯函数，便于 ``tests/test_triage_sla.py`` 正反例覆盖。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import urllib.error
import urllib.request
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from typing import Any

PRIORITY_LABELS = ("P0-critical", "P1-high", "P2-debt", "P3-later")
TYPE_LABELS = (
    "bug",
    "enhancement",
    "documentation",
    "rfc",
    "question",
    "accessibility",
    "dependencies",
)
CLAIMABLE_LABELS = ("help wanted", "good first issue")
DISPOSITION_LABELS = ("duplicate", "invalid", "wontfix")
NEEDS_TRIAGE = "needs-triage"
NEEDS_TRIAGE_COLOR = "ededed"
NEEDS_TRIAGE_DESC = "Missing priority/type label or claim status after the triage SLA"
ISSUE_MARKER = "<!-- triage-sla:issue -->"
PR_MARKER = "<!-- triage-sla:stale-pr -->"

FACET_PRIORITY = "priority"
FACET_PRIORITY_CONFLICT = "priority-conflict"
FACET_TYPE = "type"
FACET_CLAIM = "claim"
FACET_TEXT = {
    FACET_PRIORITY: "缺优先级标签（P0-critical/P1-high/P2-debt/P3-later 选一）",
    FACET_PRIORITY_CONFLICT: "优先级标签多于一个，请只保留一个",
    FACET_TYPE: "缺类型标签（bug/enhancement/documentation/rfc/...）",
    FACET_CLAIM: "无认领状态（指派 assignee，或标 help wanted / good first issue）",
}


@dataclass(frozen=True)
class Policy:
    triage_hours: float = 48.0
    stale_pr_days: float = 14.0
    backlog_ceiling: int | None = None


@dataclass(frozen=True)
class Item:
    number: int
    title: str
    is_pr: bool
    labels: frozenset[str]
    assignees: tuple[str, ...]
    created_at: datetime
    updated_at: datetime
    url: str = ""


@dataclass
class Plan:
    add_label: list[Item] = field(default_factory=list)
    remove_label: list[Item] = field(default_factory=list)
    nudge_pr: list[Item] = field(default_factory=list)
    untriaged: list[tuple[Item, tuple[str, ...]]] = field(default_factory=list)
    to_close: list[Item] = field(default_factory=list)
    open_issues: int = 0
    open_prs: int = 0


def parse_ts(value: str) -> datetime:
    """解析 GitHub 的 ISO-8601 时间（``...Z``），统一为 aware UTC。"""
    dt = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=timezone.utc)
    return dt.astimezone(timezone.utc)


def item_from_api(raw: dict[str, Any]) -> Item:
    """REST ``/issues`` 列表项 -> Item；该端点同时返回 PR（带 ``pull_request`` 键）。"""
    return Item(
        number=int(raw["number"]),
        title=str(raw.get("title") or ""),
        is_pr="pull_request" in raw,
        labels=frozenset(str(lb["name"]) for lb in raw.get("labels") or ()),
        assignees=tuple(str(a["login"]) for a in raw.get("assignees") or ()),
        created_at=parse_ts(raw["created_at"]),
        updated_at=parse_ts(raw["updated_at"]),
        url=str(raw.get("html_url") or ""),
    )


def _has(labels: frozenset[str], names: Iterable[str]) -> list[str]:
    folded = {lb.casefold() for lb in labels}
    return [n for n in names if n.casefold() in folded]


def missing_facets(item: Item) -> tuple[str, ...]:
    """返回该 Issue 尚缺的 triage 维度；空元组表示 triage 完整。"""
    out: list[str] = []
    prios = _has(item.labels, PRIORITY_LABELS)
    if not prios:
        out.append(FACET_PRIORITY)
    elif len(prios) > 1:
        out.append(FACET_PRIORITY_CONFLICT)
    if not _has(item.labels, TYPE_LABELS):
        out.append(FACET_TYPE)
    if not item.assignees and not _has(item.labels, CLAIMABLE_LABELS):
        out.append(FACET_CLAIM)
    return tuple(out)


def _plan_issue(item: Item, now: datetime, policy: Policy, plan: Plan) -> None:
    labelled = bool(_has(item.labels, (NEEDS_TRIAGE,)))
    if _has(item.labels, DISPOSITION_LABELS):
        plan.to_close.append(item)
        if labelled:
            plan.remove_label.append(item)
        return
    facets = missing_facets(item)
    if not facets:
        if labelled:
            plan.remove_label.append(item)
        return
    if now - item.created_at < timedelta(hours=policy.triage_hours):
        return
    plan.untriaged.append((item, facets))
    if not labelled:
        plan.add_label.append(item)


def build_plan(items: Iterable[Item], now: datetime, policy: Policy) -> Plan:
    """纯函数：根据开放 Issue/PR 与当前时间给出要执行的动作与报告数据。"""
    plan = Plan()
    stale = timedelta(days=policy.stale_pr_days)
    for item in sorted(items, key=lambda it: it.number):
        if item.is_pr:
            plan.open_prs += 1
            if now - item.updated_at >= stale:
                plan.nudge_pr.append(item)
            continue
        plan.open_issues += 1
        _plan_issue(item, now, policy, plan)
    return plan


def issue_comment(facets: Iterable[str], policy: Policy) -> str:
    lines = [
        ISSUE_MARKER,
        f"Triage 提醒：本 Issue 已超过 {policy.triage_hours:g} 小时仍未完成分流，已标记 `{NEEDS_TRIAGE}`：",
    ]
    lines += [f"- {FACET_TEXT[f]}" for f in facets]
    lines.append("补齐后该标签会在下一次每日巡检时自动移除。规则见 CONTRIBUTING.md「Triage & SLA」。")
    return "\n".join(lines)


def pr_comment(item: Item, now: datetime) -> str:
    idle = (now - item.updated_at).days
    return "\n".join(
        [
            PR_MARKER,
            (
                f"催办：该 PR 已 {idle} 天无任何动态。请作者更新/回应评审，或由维护者给出合入、"
                "转 draft 或关闭（注明 Carries/替代关系）的结论。规则见 CONTRIBUTING.md「Triage & SLA」。"
            ),
        ]
    )


def _line(item: Item, extra: str = "") -> str:
    suffix = f" — {extra}" if extra else ""
    return f"- #{item.number} {item.title}{suffix}"


def render_report(plan: Plan, policy: Policy) -> str:
    total = plan.open_issues + plan.open_prs
    if policy.backlog_ceiling is None:
        ceiling = "积压上限：未设置（仓库变量 `TRIAGE_BACKLOG_CEILING`）"
    else:
        verdict = "超出" if total > policy.backlog_ceiling else "未超出"
        ceiling = f"积压上限：{policy.backlog_ceiling}（当前 {total}，{verdict}）"
    out = [
        "## Triage SLA 报告",
        "",
        f"- 开放 Issue：{plan.open_issues}；开放 PR：{plan.open_prs}；合计：{total}",
        f"- {ceiling}",
        f"- 超过 {policy.triage_hours:g}h 未完成 triage 的 Issue：{len(plan.untriaged)}",
        f"- 超过 {policy.stale_pr_days:g} 天无动态的 PR：{len(plan.nudge_pr)}",
        f"- 已处置（duplicate/invalid/wontfix）待关闭的 Issue：{len(plan.to_close)}",
    ]
    sections = (
        ("待 triage 的 Issue", [_line(i, "；".join(FACET_TEXT[f] for f in fs)) for i, fs in plan.untriaged]),
        ("待催办的 PR", [_line(i) for i in plan.nudge_pr]),
        ("待关闭的 Issue", [_line(i) for i in plan.to_close]),
    )
    for title, rows in sections:
        if rows:
            out += ["", f"### {title}", *rows]
    return "\n".join(out) + "\n"


class GitHub:
    """极简 REST 客户端（标准库 urllib）；只用到 triage 所需的几个端点。"""

    def __init__(self, repo: str, token: str, api: str = "https://api.github.com") -> None:
        self.repo = repo
        self.token = token
        self.api = api.rstrip("/")

    def request(self, method: str, path: str, body: Any = None) -> tuple[Any, dict[str, str]]:
        url = path if path.startswith("http") else f"{self.api}{path}"
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(url, data=data, method=method)
        req.add_header("Accept", "application/vnd.github+json")
        req.add_header("X-GitHub-Api-Version", "2022-11-28")
        if self.token:
            req.add_header("Authorization", f"Bearer {self.token}")
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read()
            return (json.loads(raw) if raw else None), dict(resp.headers)

    def open_items(self) -> list[dict[str, Any]]:
        url: str | None = f"/repos/{self.repo}/issues?state=open&per_page=100"
        out: list[dict[str, Any]] = []
        while url:
            page, headers = self.request("GET", url)
            out.extend(page or [])
            url = next_link(headers.get("Link") or headers.get("link") or "")
        return out

    def ensure_label(self) -> None:
        try:
            self.request("GET", f"/repos/{self.repo}/labels/{NEEDS_TRIAGE}")
        except urllib.error.HTTPError as exc:
            if exc.code != 404:
                raise
            body = {"name": NEEDS_TRIAGE, "color": NEEDS_TRIAGE_COLOR, "description": NEEDS_TRIAGE_DESC}
            self.request("POST", f"/repos/{self.repo}/labels", body)

    def add_label(self, number: int) -> None:
        self.request("POST", f"/repos/{self.repo}/issues/{number}/labels", {"labels": [NEEDS_TRIAGE]})

    def remove_label(self, number: int) -> None:
        try:
            self.request("DELETE", f"/repos/{self.repo}/issues/{number}/labels/{NEEDS_TRIAGE}")
        except urllib.error.HTTPError as exc:
            if exc.code != 404:  # 已被人工摘掉：幂等
                raise

    def comment(self, number: int, body: str) -> None:
        self.request("POST", f"/repos/{self.repo}/issues/{number}/comments", {"body": body})


_LINK_NEXT_RE = re.compile(r'<([^>]+)>\s*;\s*rel="next"')


def next_link(header: str) -> str | None:
    m = _LINK_NEXT_RE.search(header)
    return m.group(1) if m else None


def apply_plan(plan: Plan, client: Any, policy: Policy, now: datetime) -> None:
    """按计划写标签/评论；不关闭、不合并、不删除任何东西。"""
    if plan.add_label:
        client.ensure_label()
    facets = {item.number: fs for item, fs in plan.untriaged}
    for item in plan.add_label:
        client.add_label(item.number)
        client.comment(item.number, issue_comment(facets[item.number], policy))
    for item in plan.remove_label:
        client.remove_label(item.number)
    for item in plan.nudge_pr:
        client.comment(item.number, pr_comment(item, now))


def _positive(kind: Callable[[str], float]) -> Callable[[str], float]:
    def parse(text: str) -> float:
        value = kind(text)
        if value <= 0:
            raise argparse.ArgumentTypeError("必须为正数")
        return value

    return parse


def _ceiling(text: str) -> int | None:
    text = (text or "").strip()
    if not text:
        return None
    value = int(text)
    if value <= 0:
        raise argparse.ArgumentTypeError("积压上限必须为正整数")
    return value


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    ap.add_argument("--triage-hours", type=_positive(float), default=Policy.triage_hours)
    ap.add_argument("--stale-pr-days", type=_positive(float), default=Policy.stale_pr_days)
    ap.add_argument("--backlog-ceiling", type=_ceiling, default=_ceiling(os.environ.get("TRIAGE_BACKLOG_CEILING", "")))
    ap.add_argument("--apply", action="store_true", help="写标签与评论（默认只读报告）")
    ap.add_argument("--items-json", help="离线：从文件读 /issues 列表 JSON（测试/复盘用）")
    ap.add_argument("--now", help="离线：覆盖当前 UTC 时间（ISO-8601）")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    policy = Policy(args.triage_hours, args.stale_pr_days, args.backlog_ceiling)
    now = parse_ts(args.now) if args.now else datetime.now(timezone.utc)
    client = None
    if args.items_json:
        with open(args.items_json, encoding="utf-8") as fh:
            raw_items = json.load(fh)
    else:
        if not args.repo:
            print("error: 需要 --repo 或 GITHUB_REPOSITORY", file=sys.stderr)
            return 2
        client = GitHub(args.repo, os.environ.get("GITHUB_TOKEN", ""))
        raw_items = client.open_items()
    plan = build_plan((item_from_api(r) for r in raw_items), now, policy)
    report = render_report(plan, policy)
    sys.stdout.write(report)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(report)
    if args.apply:
        if client is None:
            print("error: --apply 不能与 --items-json 同用", file=sys.stderr)
            return 2
        apply_plan(plan, client, policy, now)
    return 0


if __name__ == "__main__":
    sys.exit(main())
