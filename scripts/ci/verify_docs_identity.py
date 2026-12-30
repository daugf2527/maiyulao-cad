#!/usr/bin/env python3
"""文档身份证门禁（Refs #1209）。

问题：仓库里用户说明、贡献者规矩、AI 指令、内部计划与进度流水混在一起，任何一份
``.md`` 都看不出“现在还算不算数”——谁负责、是现行/草案/已归档、最后一次核实是哪天、
针对哪个版本。读者和 AI 只能靠猜，过期文档（例如仍标 v10.0.0 的架构说明）无法被机器识别。

本门禁给每份活跃文档一张固定格式的“身份证”，并保证新增文档不能再缺：

身份证格式（文档前 ``HEADER_WINDOW`` 行内、单独一行的引用块，GitHub 上对读者可见）::

    > **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2026-12-30 · **Applies to:** v13.5.0

* ``Status``：``active``（现行）/ ``draft``（草案）/ ``archived``（已归档）；
* ``Owner``：一个或多个 GitHub 账号或团队（``@user``、``@org/team``，逗号分隔）；
* ``Last verified``：ISO 日期 ``YYYY-MM-DD``，不得晚于今天；
* ``Applies to``：``vMAJOR.MINOR.PATCH``，不得高于 ``package.json`` 的当前版本。

规则：

1. ``git ls-files '*.md'`` 中除 ``EXEMPT_PREFIXES``/``EXEMPT_FILES`` 外的每份文档都必须带合法
   身份证；身份证一旦出现，格式错误一律报错（失败关闭，不做“看不懂就放过”）。
2. 存量缺证文档登记在 ``docs_identity_baseline.txt``，是只减不增的棘轮：登记项补上身份证、
   被删除、或落入豁免范围时，必须同步从基线删掉；基线不得重复登记。新文档不能进基线。
3. ``archived`` 只能出现在 ``archive/`` 目录下；``archive/`` 下的文档靠目录即可表明已归档，
   不强制带证，但若带证则状态必须是 ``archived``。
4. ``Last verified`` 超过 ``--max-age-days``（默认 180 天）只报告、不拦截——按 #1209 的落地
   顺序，日期超期最后才转硬门禁；需要时用 ``--strict-staleness`` 打开。

只依赖标准库。用法::

    python3 scripts/ci/verify_docs_identity.py [--repo DIR] [--today YYYY-MM-DD]
        [--max-age-days N] [--strict-staleness]
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import re
import subprocess
import sys
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
BASELINE_REL = "scripts/ci/docs_identity_baseline.txt"
HEADER_WINDOW = 20
DEFAULT_MAX_AGE_DAYS = 180

STATUSES = ("active", "draft", "archived")
FIELDS = ("Status", "Owner", "Last verified", "Applies to")
TEMPLATE = (
    "> **Status:** active · **Owner:** @<github-user> · "
    "**Last verified:** YYYY-MM-DD · **Applies to:** vX.Y.Z"
)

# 豁免：自身有固定格式或会被原样复制到别处的 Markdown，不属于“活跃文档”。
EXEMPT_FILES = frozenset({
    "CHANGELOG.md",  # 发版流水，格式由发版流程决定
})
EXEMPT_PREFIXES = (
    ".github/",  # Issue/PR 模板会原样渲染进每个 Issue/PR 正文
    "tests/fixtures/",  # 样本出处与许可声明，跟随样本而非文档体系
)
ARCHIVE_SEGMENT = "archive"

_HEADER_LINE = re.compile(r"^\s*>\s*\*\*Status:\*\*")
_FIELD = re.compile(r"^\*\*(?P<key>[^*]+?):\*\*\s*(?P<value>.*?)\s*$")
_OWNER = re.compile(r"^@[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})(?:/[A-Za-z0-9][A-Za-z0-9._-]*)?$")
_VERSION = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")


@dataclass(frozen=True)
class Identity:
    status: str
    owners: tuple[str, ...]
    last_verified: dt.date
    applies_to: tuple[int, int, int]


@dataclass
class Report:
    errors: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    checked: int = 0


class HeaderError(ValueError):
    """身份证存在但不合法。"""


def is_exempt(path: str) -> bool:
    return path in EXEMPT_FILES or path.startswith(EXEMPT_PREFIXES)


def is_archive_path(path: str) -> bool:
    return ARCHIVE_SEGMENT in path.split("/")[:-1]


def _parse_version(text: str) -> tuple[int, int, int] | None:
    m = _VERSION.match(text)
    return (int(m[1]), int(m[2]), int(m[3])) if m else None


def find_header(text: str) -> tuple[int, str] | None:
    """返回 (1 起始行号, 行文本)；前 HEADER_WINDOW 行内出现多张身份证视为错误。"""
    hits = [
        (i, line)
        for i, line in enumerate(text.splitlines()[:HEADER_WINDOW], start=1)
        if _HEADER_LINE.match(line)
    ]
    if len(hits) > 1:
        raise HeaderError(f"第 {hits[0][0]} 与 {hits[1][0]} 行出现多张身份证，只允许一张")
    return hits[0] if hits else None


def parse_header(line: str, *, today: dt.date, current_version: tuple[int, int, int]) -> Identity:
    body = line.strip()[1:].strip()  # 去掉引用符 ``>``
    values: dict[str, str] = {}
    for part in body.split("·"):
        m = _FIELD.match(part.strip())
        if not m:
            raise HeaderError(f"无法解析字段 {part.strip()!r}，应为 **Key:** value")
        key, value = m["key"], m["value"]
        if key not in FIELDS:
            raise HeaderError(f"未知字段 {key!r}，只允许 {', '.join(FIELDS)}")
        if key in values:
            raise HeaderError(f"字段 {key!r} 重复")
        if not value:
            raise HeaderError(f"字段 {key!r} 为空")
        values[key] = value
    missing = [k for k in FIELDS if k not in values]
    if missing:
        raise HeaderError(f"缺少字段 {', '.join(missing)}")

    status = values["Status"]
    if status not in STATUSES:
        raise HeaderError(f"Status={status!r} 不合法，只允许 {'/'.join(STATUSES)}")

    owners = tuple(o.strip() for o in values["Owner"].split(","))
    bad = [o for o in owners if not _OWNER.match(o)]
    if bad:
        raise HeaderError(f"Owner 含非法账号 {bad!r}，应为 @user 或 @org/team")

    raw_date = values["Last verified"]
    try:
        if not _DATE.match(raw_date):
            raise ValueError
        verified = dt.date.fromisoformat(raw_date)
    except ValueError:
        raise HeaderError(f"Last verified={raw_date!r} 不是合法的 YYYY-MM-DD 日期") from None
    if verified > today:
        raise HeaderError(f"Last verified={raw_date} 晚于今天 {today.isoformat()}")

    version = _parse_version(values["Applies to"])
    if version is None:
        raise HeaderError(f"Applies to={values['Applies to']!r} 应为 vMAJOR.MINOR.PATCH")
    if version > current_version:
        cur = "v" + ".".join(map(str, current_version))
        raise HeaderError(f"Applies to={values['Applies to']} 高于当前版本 {cur}")

    return Identity(status, owners, verified, version)


def parse_baseline(text: str) -> list[str]:
    entries = []
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if line:
            entries.append(line)
    return entries


def check(
    files: Iterable[str],
    read: Callable[[str], str],
    baseline: list[str],
    *,
    today: dt.date,
    current_version: tuple[int, int, int],
    max_age_days: int = DEFAULT_MAX_AGE_DAYS,
    strict_staleness: bool = False,
) -> Report:
    report = Report()
    tracked = sorted(set(files))
    tracked_set = set(tracked)

    seen: set[str] = set()
    for entry in baseline:
        if entry in seen:
            report.errors.append(f"[DOC-ID-BASELINE] {entry} 在基线中重复登记")
        seen.add(entry)
    baseline_set = seen

    for entry in sorted(baseline_set):
        if entry not in tracked_set:
            report.errors.append(f"[DOC-ID-BASELINE] {entry} 已不是受跟踪的 .md 文件，请从基线删除")
        elif is_exempt(entry) or is_archive_path(entry):
            report.errors.append(f"[DOC-ID-BASELINE] {entry} 属于豁免/归档范围，无需登记，请从基线删除")

    for path in tracked:
        if is_exempt(path):
            continue
        archived_dir = is_archive_path(path)
        report.checked += 1
        try:
            hit = find_header(read(path))
            identity = (
                parse_header(hit[1], today=today, current_version=current_version) if hit else None
            )
        except HeaderError as exc:
            report.errors.append(f"[DOC-ID-INVALID] {path}: {exc}")
            continue

        if identity is None:
            if archived_dir or path in baseline_set:
                continue
            report.errors.append(
                f"[DOC-ID-MISSING] {path} 缺少文档身份证；请在前 {HEADER_WINDOW} 行加入：{TEMPLATE}"
            )
            continue

        if path in baseline_set:
            report.errors.append(
                f"[DOC-ID-BASELINE] {path} 已带身份证，请从 {BASELINE_REL} 删除（棘轮只减不增）"
            )
        if archived_dir and identity.status != "archived":
            report.errors.append(f"[DOC-ID-ARCHIVE] {path} 位于 archive/ 下，Status 必须是 archived")
        if not archived_dir and identity.status == "archived":
            report.errors.append(f"[DOC-ID-ARCHIVE] {path} 标为 archived，必须移到 archive/ 目录")
        age = (today - identity.last_verified).days
        if identity.status != "archived" and age > max_age_days:
            msg = f"[DOC-ID-STALE] {path} 已 {age} 天未核实（上限 {max_age_days} 天），请核实后更新 Last verified 或改为归档"
            (report.errors if strict_staleness else report.warnings).append(msg)
    return report


def _tracked_markdown(repo: Path) -> list[str]:
    out = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z", "--", "*.md"],
        check=True, capture_output=True, text=True,
    ).stdout
    return [p for p in out.split("\0") if p]


def _current_version(repo: Path) -> tuple[int, int, int]:
    raw = json.loads((repo / "package.json").read_text(encoding="utf-8"))["version"]
    version = _parse_version("v" + raw)
    if version is None:
        raise SystemExit(f"package.json version {raw!r} 不是 MAJOR.MINOR.PATCH")
    return version


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", type=Path, default=REPO_ROOT)
    ap.add_argument("--today", type=dt.date.fromisoformat, default=dt.date.today())
    ap.add_argument("--max-age-days", type=int, default=DEFAULT_MAX_AGE_DAYS)
    ap.add_argument("--strict-staleness", action="store_true")
    args = ap.parse_args(argv)

    repo: Path = args.repo.resolve()
    baseline = parse_baseline((repo / BASELINE_REL).read_text(encoding="utf-8"))
    report = check(
        _tracked_markdown(repo),
        lambda rel: (repo / rel).read_text(encoding="utf-8"),
        baseline,
        today=args.today,
        current_version=_current_version(repo),
        max_age_days=args.max_age_days,
        strict_staleness=args.strict_staleness,
    )
    for w in report.warnings:
        print(f"::warning::{w}")
    for e in report.errors:
        print(f"::error::{e}")
    remaining = len(set(baseline))
    if report.errors:
        print(f"文档身份证门禁失败：{len(report.errors)} 项错误（检查 {report.checked} 份，基线待补 {remaining} 份）")
        return 1
    print(f"文档身份证门禁通过：检查 {report.checked} 份，基线待补 {remaining} 份，超期提醒 {len(report.warnings)} 项")
    return 0


if __name__ == "__main__":
    sys.exit(main())
