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
  草稿（draft）PR 是维护者显式「搁置」的处置结果，不催办，只计入开放 PR 数。

写操作按 GitHub REST 二级限流的官方建议执行：写请求之间至少间隔 1 秒，
遇 403/429 限流时优先遵循 ``Retry-After``，其次 ``x-ratelimit-reset``，
否则指数退避；5xx/网络异常只对幂等请求重试，发评论失败时先按 marker 确认是否
已落地，绝不盲目重发；单个条目写失败只记录并继续处理其余条目，最终以非零码退出。

默认只读（打印报告 + 写 ``$GITHUB_STEP_SUMMARY``）；``--apply`` 才会写标签/评论。
只依赖标准库，判定逻辑为纯函数，便于 ``tests/test_triage_sla.py`` 正反例覆盖。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import time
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
    draft: bool = False


@dataclass
class Plan:
    add_label: list[Item] = field(default_factory=list)
    remove_label: list[Item] = field(default_factory=list)
    nudge_pr: list[Item] = field(default_factory=list)
    draft_prs: list[Item] = field(default_factory=list)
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
        draft=bool(raw.get("draft")),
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
            if item.draft:  # 转 draft 是 CONTRIBUTING 认可的处置方式，不再催办
                plan.draft_prs.append(item)
            elif now - item.updated_at >= stale:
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
        f"- 超过 {policy.stale_pr_days:g} 天无动态的 PR：{len(plan.nudge_pr)}（草稿 PR {len(plan.draft_prs)} 个不催办）",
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


WRITE_INTERVAL_S = 1.0  # GitHub 文档：大量写请求之间至少等 1 秒，避免二级限流
SECONDARY_LIMIT_WAIT_S = 60.0  # 二级限流且无 Retry-After/reset 时至少等 1 分钟
MAX_ATTEMPTS = 3
MAX_WAIT_S = 300.0  # 单次等待封顶，保证整轮不超出工作流 timeout
IDEMPOTENT_METHODS = frozenset({"GET", "HEAD", "PUT", "DELETE"})
CLOCK_SKEW_S = 120.0  # 确认评论是否已落地时，``since`` 往前放宽的秒数


def _header(headers: Any, name: str) -> str | None:
    if headers is None:
        return None
    value = headers.get(name)
    if value is None:
        value = headers.get(name.lower())
    return None if value is None else str(value)


def retry_delay(code: int, headers: Any, attempt: int, now_epoch: float, body: str = "") -> float | None:
    """按 GitHub REST 限流规范给出重试等待秒数；``None`` 表示不应重试。

    顺序：``Retry-After`` > ``x-ratelimit-remaining: 0`` 时等到 ``x-ratelimit-reset``
    > 429 或正文声明 rate limit 的 403（二级限流），至少 60s 并指数退避 > 5xx 短退避。
    普通权限不足的 403 与其余 4xx 不重试。
    """
    retry_after = _header(headers, "Retry-After")
    if retry_after is not None and code in (403, 429, 503):
        try:
            return min(max(float(retry_after), 0.0), MAX_WAIT_S)
        except ValueError:
            pass
    if code in (403, 429):
        if _header(headers, "x-ratelimit-remaining") == "0":
            reset = _header(headers, "x-ratelimit-reset")
            try:
                return min(max(float(reset or "") - now_epoch, 0.0) + 1.0, MAX_WAIT_S)
            except ValueError:
                pass
            return min(SECONDARY_LIMIT_WAIT_S * 2**attempt, MAX_WAIT_S)
        if code == 429 or "rate limit" in body.casefold():
            return min(SECONDARY_LIMIT_WAIT_S * 2**attempt, MAX_WAIT_S)
        return None  # 普通权限不足的 403：重试无意义
    if code >= 500:
        return min(2.0 * 2**attempt, MAX_WAIT_S)
    return None


class GitHub:
    """极简 REST 客户端（标准库 urllib）；只用到 triage 所需的几个端点。"""

    def __init__(
        self,
        repo: str,
        token: str,
        api: str = "https://api.github.com",
        *,
        opener: Callable[..., Any] = urllib.request.urlopen,
        sleep: Callable[[float], None] = time.sleep,
        clock: Callable[[], float] = time.time,
        monotonic: Callable[[], float] = time.monotonic,
    ) -> None:
        self.repo = repo
        self.token = token
        self.api = api.rstrip("/")
        self._open = opener
        self._sleep = sleep
        self._clock = clock
        self._monotonic = monotonic
        self._last_write: float | None = None

    def _pace(self, method: str) -> None:
        if method == "GET":
            return
        if self._last_write is not None:
            gap = WRITE_INTERVAL_S - (self._monotonic() - self._last_write)
            if gap > 0:
                self._sleep(gap)
        self._last_write = self._monotonic()

    def request(
        self, method: str, path: str, body: Any = None, *, idempotent: bool | None = None
    ) -> tuple[Any, dict[str, str]]:
        """发请求并按限流规范重试。

        403/429 限流表示服务端拒绝了本次请求、未执行写入，任何方法都可安全重试；
        5xx 与网络层异常（超时、连接被重置）则可能已在服务端落地，只对幂等请求
        （默认 GET/HEAD/PUT/DELETE，调用方可用 ``idempotent`` 显式声明）重试，
        非幂等的 POST（如发评论）直接抛出，由调用方决定如何确认，避免重复写入。
        """
        url = path if path.startswith("http") else f"{self.api}{path}"
        data = None if body is None else json.dumps(body).encode()
        retry_unsure = idempotent if idempotent is not None else method in IDEMPOTENT_METHODS
        for attempt in range(MAX_ATTEMPTS):
            req = urllib.request.Request(url, data=data, method=method)
            req.add_header("Accept", "application/vnd.github+json")
            req.add_header("X-GitHub-Api-Version", "2022-11-28")
            if self.token:
                req.add_header("Authorization", f"Bearer {self.token}")
            self._pace(method)
            try:
                with self._open(req, timeout=30) as resp:
                    raw = resp.read()
                    return (json.loads(raw) if raw else None), dict(resp.headers)
            except urllib.error.HTTPError as exc:
                try:
                    detail = exc.read().decode("utf-8", "replace")
                except Exception:  # noqa: BLE001 - 正文只用于判定限流
                    detail = ""
                delay = retry_delay(exc.code, exc.headers, attempt, self._clock(), detail)
                if exc.code >= 500 and not retry_unsure:
                    raise
                if delay is None or attempt == MAX_ATTEMPTS - 1:
                    raise
            except (urllib.error.URLError, OSError):  # 含 TimeoutError/ConnectionResetError
                if not retry_unsure or attempt == MAX_ATTEMPTS - 1:
                    raise
                delay = min(2.0 * 2**attempt, MAX_WAIT_S)
            print(f"::notice::GitHub {method} {path} 第 {attempt + 1} 次失败，{delay:g}s 后重试", file=sys.stderr)
            self._sleep(delay)
        raise AssertionError("unreachable")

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
        # 给 Issue 追加已存在的标签是 no-op，POST 在这里是幂等的，可放心重试
        path = f"/repos/{self.repo}/issues/{number}/labels"
        self.request("POST", path, {"labels": [NEEDS_TRIAGE]}, idempotent=True)

    def remove_label(self, number: int) -> None:
        try:
            self.request("DELETE", f"/repos/{self.repo}/issues/{number}/labels/{NEEDS_TRIAGE}")
        except urllib.error.HTTPError as exc:
            if exc.code != 404:  # 已被人工摘掉：幂等
                raise

    def has_marker_comment(self, number: int, marker: str, *, since: str | None = None) -> bool:
        """检查目标 Issue/PR 是否已存在官方 Bot 发出的以 `marker` 开头的评论（分页遍历）。"""
        query = f"since={since}&per_page=100" if since else "per_page=100"
        url: str | None = f"/repos/{self.repo}/issues/{number}/comments?{query}"
        while url:
            page, headers = self.request("GET", url)
            if any(_is_bot_marker_comment(c, marker) for c in page or ()):
                return True
            url = next_link(headers.get("Link") or headers.get("link") or "")
        return False

    def comment(self, number: int, body: str) -> None:
        """发评论；评论不是幂等写入，不做盲目重试。

        超时/5xx 时服务端可能已经写入：先按 marker 查本次发出之后的评论，
        已落地就视为成功，否则原样抛出，由下一轮巡检重新提醒，保证不会重复评论。
        """
        path = f"/repos/{self.repo}/issues/{number}/comments"
        started = self._clock()
        try:
            self.request("POST", path, {"body": body})
        except urllib.error.HTTPError as exc:
            if exc.code < 500 or not self._comment_landed(number, body, started):
                raise
        except (urllib.error.URLError, OSError):
            if not self._comment_landed(number, body, started):
                raise

    def _comment_landed(self, number: int, body: str, started: float) -> bool:
        marker = body.split("\n", 1)[0]
        since = datetime.fromtimestamp(started - CLOCK_SKEW_S, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        try:
            return self.has_marker_comment(number, marker, since=since)
        except (urllib.error.URLError, OSError, ValueError):
            return False


_BOT_LOGINS = frozenset({"github-actions[bot]"})


def _is_bot_marker_comment(comment: object, marker: str) -> bool:
    if not isinstance(comment, dict):
        return False
    if not str(comment.get("body") or "").startswith(marker):
        return False
    user = comment.get("user")
    return isinstance(user, dict) and user.get("type") == "Bot" and user.get("login") in _BOT_LOGINS


_LINK_NEXT_RE = re.compile(r'<([^>]+)>\s*;\s*rel="next"')


def next_link(header: str) -> str | None:
    m = _LINK_NEXT_RE.search(header)
    return m.group(1) if m else None


def _try(failures: list[str], what: str, action: Callable[[], None]) -> bool:
    try:
        action()
    # HTTPError 是 URLError 子类；ValueError 覆盖响应不是合法 JSON（含 UnicodeDecodeError）
    except (urllib.error.URLError, OSError, ValueError) as exc:
        failures.append(f"{what}: {exc}")
        print(f"::warning::triage {what} 失败：{exc}", file=sys.stderr)
        return False
    return True


def apply_plan(plan: Plan, client: Any, policy: Policy, now: datetime) -> list[str]:
    """按计划写标签/评论；不关闭、不合并、不删除任何东西。

    单个条目失败不中断其余条目，返回失败描述列表。Issue 先评论后打标签：
    标签是「已提醒」的幂等标记，评论失败时不打标签，下一轮会重新提醒，
    提醒不会因标签先落地而永久丢失。
    """
    failures: list[str] = []
    label_ready = not plan.add_label or _try(failures, "ensure label", client.ensure_label)
    facets = {item.number: fs for item, fs in plan.untriaged}
    for item in plan.add_label if label_ready else ():
        body = issue_comment(facets[item.number], policy)
        already = False
        check_ok = False
        def _check(n=item.number) -> None:
            nonlocal already, check_ok
            already = client.has_marker_comment(n, ISSUE_MARKER)
            check_ok = True
        if not _try(failures, f"#{item.number} check comments", _check) or not check_ok:
            continue
        if already or _try(failures, f"#{item.number} comment", lambda n=item.number, b=body: client.comment(n, b)):
            _try(failures, f"#{item.number} add label", lambda n=item.number: client.add_label(n))
    for item in plan.remove_label:
        _try(failures, f"#{item.number} remove label", lambda n=item.number: client.remove_label(n))
    for item in plan.nudge_pr:
        body = pr_comment(item, now)
        _try(failures, f"#{item.number} nudge", lambda n=item.number, b=body: client.comment(n, b))
    return failures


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
    try:
        value = int(text)
    except ValueError:
        raise argparse.ArgumentTypeError(f"积压上限必须为正整数，收到 {text!r}") from None
    if value <= 0:
        raise argparse.ArgumentTypeError(f"积压上限必须为正整数，收到 {text!r}")
    return value


def ceiling_from_env(environ: Any = os.environ) -> int | None:
    """读仓库变量 ``TRIAGE_BACKLOG_CEILING``。

    该值只影响报告中的一行，误填（``abc``/``0``）不应让整轮巡检失败：
    降级为未设置并输出 Actions 告警。显式 ``--backlog-ceiling`` 仍走 argparse 严格校验。
    """
    raw = environ.get("TRIAGE_BACKLOG_CEILING", "")
    try:
        return _ceiling(raw)
    except argparse.ArgumentTypeError as exc:
        print(f"::warning::忽略仓库变量 TRIAGE_BACKLOG_CEILING：{exc}", file=sys.stderr)
        return None


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY", ""))
    ap.add_argument("--triage-hours", type=_positive(float), default=Policy.triage_hours)
    ap.add_argument("--stale-pr-days", type=_positive(float), default=Policy.stale_pr_days)
    ap.add_argument("--backlog-ceiling", type=_ceiling, default=None, help="默认读仓库变量 TRIAGE_BACKLOG_CEILING")
    ap.add_argument("--apply", action="store_true", help="写标签与评论（默认只读报告）")
    ap.add_argument("--items-json", help="离线：从文件读 /issues 列表 JSON（测试/复盘用）")
    ap.add_argument("--now", help="离线：覆盖当前 UTC 时间（ISO-8601）")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    ceiling = args.backlog_ceiling if args.backlog_ceiling is not None else ceiling_from_env()
    policy = Policy(args.triage_hours, args.stale_pr_days, ceiling)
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
        failures = apply_plan(plan, client, policy, now)
        if failures:
            print(f"error: {len(failures)} 个写操作失败：", *failures, sep="\n  ", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
