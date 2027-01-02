#!/usr/bin/env python3
"""只读架构 GC 扫描器：热度×体量、精确克隆、语义近重复函数名三路信号 + Top-3 GC 候选模板。

本脚本是 ``docs/GC_AUDIT_CONTRACT.md`` 中 “GC Auditor” 角色的取证工具，**严格只读**：

* 只调用只读 git 子命令（``rev-parse`` / ``ls-files`` / ``log`` / ``show -s``），只读取受跟踪文件；
* 可选的 ``jscpd`` 子进程把报告写进临时目录，扫描结束即删除，不落盘到仓库；
* 唯一的写操作是把 JSON / Markdown 结果写到调用方显式给出的输出路径（``--json-out`` /
  ``--md-out`` / ``--summary-out``），缺省只打印到 stdout；
* 从不修改、暂存或提交任何代码。

三路信号（只依赖标准库；jscpd 可选）：

* **Signal A — Heat × Size**：以 HEAD 提交时间为锚点往前 ``--days``（默认 14）天的非合并提交触达
  次数 × 非测试 LOC（``rust/**/*.rs``，跳过 ``tests/`` 目录、``tests.rs``、``*_tests.rs``、
  ``*_test.rs``，并剔除 ``#[cfg(test)]`` 项）。锚定 HEAD 时间而不是墙钟，保证同一 HEAD 结果恒定。
* **Signal B — Exact Clones**：``jscpd --min-lines 20 --min-tokens 120`` 的 JSON 报告（或
  ``--jscpd-report`` 现成报告）按确定性键排序；工具缺失/失败时给出结构化 ``skipped`` 状态而不报错。
* **Signal C — Semantic Near-Duplicate Function Names**：抽取非测试 ``fn`` 声明，snake_case 分词并
  去掉泛化停用词（get/set/is/with/for/to/from/by/in/of …），两两比较 token 集合：
  Jaccard ≥ 0.6，或“至少共享 2 个 token 且覆盖较短名字 ≥ 2/3”（子集包含，用来捕获
  ``block_child_shown`` ⊂≈ ``block_child_layer_effect`` 这类前缀同源、后缀改写的 helper）。
  只连接跨文件的函数对，或同一巨型文件（非测试 LOC ≥ ``--giant-loc``）内部的函数对；
  连通分量即近重复簇。

最后输出排名前三的 **Top-3 GC Candidates** 模板，每个候选必须填满 4 个字段：
``evidence``（精确 ``file:line``）、``est_net_deleted_lines``（必须 ≤ 0）、
``behavior_invariant_check``、``regression_test_commands``；并显式禁止以“新 trait / 框架 / 泛化”
为手段的膨胀式重构（``validate_candidate`` 机械校验）。

用法::

    python3 scripts/audit/gc_scan.py [--repo DIR] [--days 14] [--top 15] [--jscpd auto|off]
        [--jscpd-report PATH] [--json-out PATH] [--md-out PATH] [--summary-out PATH]
"""
from __future__ import annotations

import argparse
import bisect
import itertools
import json
import re
import shutil
import subprocess
import sys
import tempfile
from collections import defaultdict
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

SCHEMA_VERSION = 1
REPO_ROOT = Path(__file__).resolve().parents[2]

RUST_GLOB = "rust/**/*.rs"
DEFAULT_MANIFEST = "rust/cadpeek_rs/Cargo.toml"
# 与 ci.yml 的 nextest 一致：maiyulao-cad 用 CLI 特性集测试（默认特性会拉 pyo3）。
DEFAULT_MANIFEST_FEATURES = "--no-default-features --features cli"
DEFAULT_DAYS = 14
DEFAULT_TOP = 15
DEFAULT_GIANT_LOC = 3000
JACCARD_THRESHOLD = 0.6
CONTAINMENT_THRESHOLD = 2 / 3
MIN_SHARED_TOKENS = 2
MIN_NAME_TOKENS = 2
MAX_CANDIDATES = 3
MAX_TEST_CMDS = 4
MAX_CLUSTER = 12
COMMON_DF_RATIO = 0.01
COMMON_DF_MIN = 8
CONTAINMENT_WEIGHT = 0.9
CROSS_FILE_BONUS = 1.5
JSCPD_MIN_LINES = 20
JSCPD_MIN_TOKENS = 120
JSCPD_TIMEOUT_S = 900

# 泛化停用词：动词前缀/介词/连接词，它们不区分“做什么”，只会制造假相似。
STOP_TOKENS = frozenset(
    {
        "get", "set", "is", "has", "with", "for", "to", "from", "by", "in", "of", "on",
        "at", "as", "and", "or", "the", "a", "an", "into", "try", "do", "new", "impl",
        "fn", "mut", "ref", "opt", "maybe", "inner", "raw", "helper", "util",
    }
)

# 候选描述里出现即判违约的“膨胀式”重构手段（合同 §3：禁止新 trait/框架/泛化）。
FORBIDDEN_BLOAT_PATTERNS = (
    re.compile(r"\bnew\s+trait\b", re.IGNORECASE),
    re.compile(r"\btrait\s+object", re.IGNORECASE),
    re.compile(r"\bframework\b", re.IGNORECASE),
    re.compile(r"\bgenerali[sz](?:e|ed|es|ing|ation)\b", re.IGNORECASE),
    re.compile(r"\babstraction\s+layer\b", re.IGNORECASE),
    re.compile(r"\bplugin\s+system\b", re.IGNORECASE),
    re.compile(r"新\s*trait|框架|泛化|抽象层"),
)
REQUIRED_CANDIDATE_FIELDS = (
    "evidence",
    "est_net_deleted_lines",
    "behavior_invariant_check",
    "regression_test_commands",
)
EVIDENCE_RE = re.compile(r"^[A-Za-z0-9_./\-]+\.[A-Za-z0-9]+:[1-9][0-9]*(?:-[1-9][0-9]*)?$")
PLACEHOLDER_RE = re.compile(r"\bTODO\b|<fill|\?\?\?", re.IGNORECASE)

FN_DECL_RE = re.compile(
    r"(?<![A-Za-z0-9_])"
    r"(?:pub(?:\s*\([^)]*\))?\s+)?"
    r"(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?"
    r"(?:extern\s+\"[^\"\n]*\"\s+)?"
    r"fn\s+(?P<name>[A-Za-z_][A-Za-z0-9_]*)"
)
CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
ATTR_START_RE = re.compile(r"#\s*!?\s*\[")


# ---------------------------------------------------------------------------
# Rust 源码掩码：把注释与字符串/字符字面量内容替换为空格（保留换行与长度），
# 之后的括号匹配与 fn 识别就不会被字面量里的 `{`、`fn ` 干扰。
# ---------------------------------------------------------------------------


def mask_rust(src: str) -> str:
    """返回与 ``src`` 等长、换行位置一致的文本，注释和字面量内容被空格替换。"""
    out = list(src)
    n = len(src)
    i = 0

    def blank(a: int, b: int) -> None:
        for k in range(a, min(b, n)):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = src[i]
        nxt = src[i + 1] if i + 1 < n else ""
        if c == "/" and nxt == "/":
            j = src.find("\n", i)
            j = n if j < 0 else j
            blank(i, j)
            i = j
            continue
        if c == "/" and nxt == "*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        prev_ident = i > 0 and (src[i - 1].isalnum() or src[i - 1] == "_")
        # 原始字符串 r"..." / r#"..."# / br#"..."#
        m = None if prev_ident else re.match(r'(?:b|c)?r(#*)"', src[i : i + 260])
        if m:
            hashes = m.group(1)
            start = i + m.end()
            end = src.find('"' + hashes, start)
            end = n if end < 0 else end + 1 + len(hashes)
            blank(start, end - 1 - len(hashes))
            i = end
            continue
        if c == '"' or (c in "bc" and nxt == '"' and not prev_ident):
            j = i + (2 if c != '"' else 1)
            start = j
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            blank(start, j)
            i = j + 1
            continue
        if c == "'" or (c == "b" and nxt == "'" and not prev_ident):
            j = i + (2 if c == "b" else 1)
            # 字符字面量：'x'、'\n'、'\u{..}'；否则是生命周期/标签，原样保留。
            lit = re.match(r"(?:\\u\{[0-9A-Fa-f_]{1,8}\}|\\x[0-9A-Fa-f]{2}|\\.|[^\\'\n])'", src[j : j + 14])
            if lit:
                blank(j, j + lit.end() - 1)
                i = j + lit.end()
                continue
        i += 1
    return "".join(out)


def _match_brace(masked: str, open_idx: int) -> int:
    """``masked[open_idx] == '{'``，返回与之配对的 ``}`` 下标（不配对时返回末尾）。"""
    depth = 0
    for k in range(open_idx, len(masked)):
        ch = masked[k]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return k
    return len(masked) - 1


def _skip_attrs(masked: str, i: int) -> int:
    """跳过 ``i`` 起的空白与（可嵌套方括号的）属性，返回下一个实义字符下标。"""
    n = len(masked)
    while True:
        while i < n and masked[i].isspace():
            i += 1
        m = ATTR_START_RE.match(masked, i)
        if not m:
            return i
        depth, k = 0, m.end() - 1
        while k < n:
            if masked[k] == "[":
                depth += 1
            elif masked[k] == "]":
                depth -= 1
                if depth == 0:
                    break
            k += 1
        i = k + 1


def _item_end(masked: str, i: int) -> int:
    """从项起点 ``i`` 找到项结束：先遇到 ``;`` 则到分号，先遇到 ``{`` 则到配对的 ``}``。"""
    n = len(masked)
    depth_paren = 0
    for k in range(i, n):
        ch = masked[k]
        if ch in "([":
            depth_paren += 1
        elif ch in ")]":
            depth_paren -= 1
        elif ch == ";" and depth_paren <= 0:
            return k
        elif ch == "{" and depth_paren <= 0:
            return _match_brace(masked, k)
    return n - 1


def cfg_test_spans(masked: str) -> list[tuple[int, int]]:
    """``#[cfg(test)]`` 修饰的项（模块、函数、impl、use …）的 ``[start, end]`` 字符区间。"""
    spans = []
    pos = 0
    while True:
        m = CFG_TEST_RE.search(masked, pos)
        if not m:
            return spans
        end = _item_end(masked, _skip_attrs(masked, m.end()))
        spans.append((m.start(), end))
        pos = end + 1


def strip_cfg_test(masked: str) -> str:
    """把 ``#[cfg(test)]`` 修饰的项整体替换为空白，保留换行与长度。"""
    out = list(masked)
    for start, end in cfg_test_spans(masked):
        for k in range(start, min(end + 1, len(out))):
            if out[k] != "\n":
                out[k] = " "
    return "".join(out)


def count_code_lines(text: str) -> int:
    return sum(1 for line in text.splitlines() if line.strip())


# ---------------------------------------------------------------------------
# 文件枚举
# ---------------------------------------------------------------------------


def is_test_path(path: str) -> bool:
    p = PurePosixPath(path)
    if "tests" in p.parts[:-1] or "benches" in p.parts[:-1]:
        return True
    name = p.name
    return name == "tests.rs" or name.endswith(("_tests.rs", "_test.rs"))


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), *args], check=True, capture_output=True, text=True, encoding="utf-8"
    ).stdout


def list_rust_files(repo: Path) -> list[str]:
    out = _git(repo, "ls-files", "-z", "--", "rust/*.rs", "rust/**/*.rs")
    return sorted({p for p in out.split("\0") if p.endswith(".rs")})


def list_rust_sources(repo: Path) -> list[str]:
    return [p for p in list_rust_files(repo) if not is_test_path(p)]


@dataclass(frozen=True)
class FnDecl:
    name: str
    path: str
    line: int
    end_line: int
    is_pub: bool

    @property
    def loc(self) -> int:
        return self.end_line - self.line + 1


@dataclass(frozen=True)
class TestFn:
    """一个 ``#[test]`` 函数：名字、所在文件和（掩码后）函数体里出现的标识符。"""

    name: str
    path: str
    line: int
    idents: frozenset[str]


@dataclass
class SourceFile:
    path: str
    loc: int
    fns: list[FnDecl]
    tests: list[TestFn] = field(default_factory=list)


IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
TEST_ATTR_RE = re.compile(r"#\s*\[\s*(?:[A-Za-z_:]+::)?test\b")


def _line_index(masked: str):
    starts = [0] + [i + 1 for i, ch in enumerate(masked) if ch == "\n"]

    def line_of(offset: int) -> int:
        return bisect.bisect_right(starts, offset)

    return line_of


def _fn_decls(masked: str):
    for m in FN_DECL_RE.finditer(masked):
        yield m, _item_end(masked, m.end())


def _test_fns(path: str, masked: str, regions: list[tuple[int, int]], line_of) -> list[TestFn]:
    tests = []
    for m, end in _fn_decls(masked):
        if not any(a <= m.start() <= b for a, b in regions):
            continue
        head = masked[max(0, m.start() - 240) : m.start()]
        head = head[max(head.rfind("}"), head.rfind(";"), head.rfind("{")) + 1 :]
        if not TEST_ATTR_RE.search(head):
            continue
        body = masked[m.end() : end + 1]
        tests.append(TestFn(m.group("name"), path, line_of(m.start("name")), frozenset(IDENT_RE.findall(body))))
    return tests


def analyze_source(path: str, text: str, *, with_tests: bool = False) -> SourceFile:
    """非测试 LOC（非空行，剔除 ``#[cfg(test)]`` 项）、非测试 ``fn`` 声明，以及可选的测试函数。

    测试路径（``tests/``、``tests.rs``、``*_tests.rs``）的 ``fns`` 与 ``loc`` 为空/0，只产出 ``tests``。
    """
    full = mask_rust(text)
    line_of = _line_index(full)
    test_file = is_test_path(path)
    regions = [(0, len(full))] if test_file else cfg_test_spans(full)
    tests = _test_fns(path, full, regions, line_of) if with_tests else []
    if test_file:
        return SourceFile(path=path, loc=0, fns=[], tests=tests)
    masked = strip_cfg_test(full)
    fns = []
    for m, end in _fn_decls(masked):
        name = m.group("name")
        if name.startswith("test_"):
            continue
        fns.append(
            FnDecl(
                name=name,
                path=path,
                line=line_of(m.start("name")),
                end_line=line_of(end),
                is_pub=masked[m.start() : m.start("name")].lstrip().startswith("pub"),
            )
        )
    return SourceFile(path=path, loc=count_code_lines(masked), fns=fns, tests=tests)


def load_sources(repo: Path, paths: list[str], *, with_tests: bool = False) -> list[SourceFile]:
    files = []
    for p in paths:
        text = (repo / p).read_text(encoding="utf-8", errors="replace")
        files.append(analyze_source(p, text, with_tests=with_tests))
    return files


# ---------------------------------------------------------------------------
# Signal A — Heat × Size
# ---------------------------------------------------------------------------


def head_info(repo: Path) -> dict:
    sha, ts = _git(repo, "show", "-s", "--format=%H %ct", "HEAD").split()
    shallow = _git(repo, "rev-parse", "--is-shallow-repository").strip() == "true"
    first = _git(repo, "log", "HEAD", "--no-merges", "--reverse", "--format=%ct").split()
    return {
        "sha": sha,
        "commit_time": int(ts),
        "shallow": shallow,
        "oldest_commit_time": int(first[0]) if first else int(ts),
    }


def commit_heat(repo: Path, days: int, anchor_ts: int) -> dict[str, int]:
    """锚点往前 ``days`` 天内每个文件被非合并提交触达的次数。

    无父提交（仓库根提交、浅克隆的嫁接边界）相对空树 diff，会把全部文件记一次“触达”，不计入热度。
    """
    since = anchor_ts - days * 86400
    out = _git(
        repo, "log", "HEAD", "--no-merges", "--no-renames", "--format=%x00%H %P",
        f"--since={since}", f"--until={anchor_ts}", "--name-only", "--", "rust/",
    )
    return parse_heat_log(out)


def parse_heat_log(out: str) -> dict[str, int]:
    """解析 ``--format=%x00%H %P --name-only`` 输出；首行只有一个哈希（无父）的提交被跳过。"""
    heat: dict[str, int] = defaultdict(int)
    for block in out.split("\0"):
        lines = [ln.strip() for ln in block.splitlines()]
        if not lines or len(lines[0].split()) < 2:
            continue
        for path in sorted({ln for ln in lines[1:] if ln}):
            heat[path] += 1
    return dict(heat)


def score_hotspots(files: list[SourceFile], heat: dict[str, int], top: int) -> list[dict]:
    rows = []
    for f in files:
        commits = heat.get(f.path, 0)
        if commits <= 0 or f.loc <= 0:
            continue
        rows.append({"path": f.path, "commits": commits, "loc": f.loc, "score": commits * f.loc})
    rows.sort(key=lambda r: (-r["score"], -r["loc"], r["path"]))
    for rank, r in enumerate(rows[:top], 1):
        r["rank"] = rank
    return rows[:top]


# ---------------------------------------------------------------------------
# Signal B — Exact Clones (jscpd, optional)
# ---------------------------------------------------------------------------


def _loc_line(part: dict, key: str) -> int:
    loc = part.get(f"{key}Loc")
    if isinstance(loc, dict) and isinstance(loc.get("line"), int):
        return loc["line"]
    val = part.get(key)
    return val if isinstance(val, int) else 0


def parse_jscpd_report(data: dict, repo: Path | None = None, top: int = DEFAULT_TOP) -> dict:
    """解析 jscpd JSON 报告，路径归一到仓库相对路径，按确定性键排序。"""
    root = str(repo.resolve()) + "/" if repo else ""
    dups = []
    for d in data.get("duplicates") or []:
        sides = []
        for key in ("firstFile", "secondFile"):
            part = d.get(key) or {}
            name = str(part.get("name", "")).replace("\\", "/")
            if root and name.startswith(root):
                name = name[len(root):]
            name = name.removeprefix("./")
            sides.append({"path": name, "start": _loc_line(part, "start"), "end": _loc_line(part, "end")})
        sides.sort(key=lambda s: (s["path"], s["start"], s["end"]))
        lines = int(d.get("lines") or (sides[0]["end"] - sides[0]["start"] + 1))
        dups.append(
            {
                "lines": lines,
                "tokens": int(d.get("tokens") or 0),
                "format": str(d.get("format") or ""),
                "a": sides[0],
                "b": sides[1],
            }
        )
    dups.sort(key=lambda x: (-x["lines"], -x["tokens"], x["a"]["path"], x["a"]["start"], x["b"]["path"], x["b"]["start"]))
    total = (data.get("statistics") or {}).get("total") or {}
    return {
        "status": "ok",
        "clone_count": len(dups),
        "duplicated_lines": total.get("duplicatedLines"),
        "percentage": total.get("percentage"),
        "top": dups[:top],
    }


def skipped(reason: str) -> dict:
    return {"status": "skipped", "reason": reason, "clone_count": 0, "top": []}


def run_jscpd(repo: Path, mode: str, report: str | None, top: int) -> dict:
    """返回 Signal B 结果；任何缺失/失败都降级为结构化 ``skipped``，从不抛出。"""
    if report:
        try:
            return parse_jscpd_report(json.loads(Path(report).read_text(encoding="utf-8")), repo, top)
        except (OSError, ValueError) as exc:
            return skipped(f"jscpd report unreadable: {type(exc).__name__}")
    if mode == "off":
        return skipped("jscpd disabled (--jscpd off)")
    exe = shutil.which("jscpd")
    if not exe:
        return skipped("jscpd not found on PATH")
    with tempfile.TemporaryDirectory(prefix="gc-jscpd-") as td:
        cmd = [
            exe, "--min-lines", str(JSCPD_MIN_LINES), "--min-tokens", str(JSCPD_MIN_TOKENS),
            "--format", "rust", "--reporters", "json", "--output", td, "--silent",
            "--ignore", "**/tests/**,**/tests.rs,**/*_tests.rs,**/*_test.rs,**/target/**",
            "--gitignore", "rust",  # 最后一个位置参数：只扫 rust/
        ]
        try:
            proc = subprocess.run(
                cmd, cwd=repo, capture_output=True, text=True, timeout=JSCPD_TIMEOUT_S, check=False
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            return skipped(f"jscpd failed to run: {type(exc).__name__}")
        out = Path(td) / "jscpd-report.json"
        if not out.is_file():
            return skipped(f"jscpd produced no report (exit {proc.returncode})")
        try:
            return parse_jscpd_report(json.loads(out.read_text(encoding="utf-8")), repo, top)
        except ValueError:
            return skipped("jscpd report is not valid JSON")


# ---------------------------------------------------------------------------
# Signal C — Semantic Near-Duplicate Function Names
# ---------------------------------------------------------------------------


def name_tokens(name: str) -> frozenset[str]:
    """snake_case（兼容 camelCase）分词，小写，去停用词与纯数字 token。"""
    spaced = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", name)
    toks = {t.lower() for t in spaced.split("_") if t}
    return frozenset(t for t in toks if t not in STOP_TOKENS and not t.isdigit())


def similarity(a: frozenset[str], b: frozenset[str]) -> tuple[float, float, int]:
    shared = len(a & b)
    union = len(a | b)
    jac = shared / union if union else 0.0
    cont = shared / min(len(a), len(b)) if a and b else 0.0
    return jac, cont, shared


def is_near_duplicate(a: frozenset[str], b: frozenset[str]) -> bool:
    jac, cont, shared = similarity(a, b)
    if shared < MIN_SHARED_TOKENS:
        return False
    return jac >= JACCARD_THRESHOLD or cont >= CONTAINMENT_THRESHOLD - 1e-9


def common_tokens(token_sets: list[frozenset[str]]) -> frozenset[str]:
    """出现在超过 ``COMMON_DF_RATIO`` 比例函数名里的 token（如 parse/build/bbox）。

    只共享这类泛词的两个名字不构成近重复信号；阈值随语料规模缩放，不写死词表。
    """
    df: dict[str, int] = defaultdict(int)
    for toks in token_sets:
        for t in toks:
            df[t] += 1
    limit = max(COMMON_DF_MIN, int(len(token_sets) * COMMON_DF_RATIO))
    return frozenset(t for t, c in df.items() if c > limit)


def cluster_near_duplicates(
    fns: list[FnDecl], giant_files: set[str], top: int = DEFAULT_TOP, max_cluster: int = MAX_CLUSTER
) -> list[dict]:
    """token 对倒排索引生成候选对，按阈值连边，再做星形（leader）聚类。

    * 只连接跨文件的函数对，或同一巨型文件内的函数对；
    * 共享 token 里至少要有一个非泛词；
    * 星形聚类：按度数降序选中心，中心的未分配邻居并入该簇，每个成员都与中心直接相似，
      避免单链接沿泛词“链式”串出巨簇。
    """
    items = [(f, name_tokens(f.name)) for f in fns]
    items = [(f, t) for f, t in items if len(t) >= MIN_NAME_TOKENS]
    items.sort(key=lambda x: (x[0].path, x[0].line, x[0].name))
    common = common_tokens([t for _, t in items])
    index: dict[tuple[str, str], list[int]] = defaultdict(list)
    for i, (_, toks) in enumerate(items):
        for pair in itertools.combinations(sorted(toks), 2):
            index[pair].append(i)
    edges: dict[tuple[int, int], float] = {}
    for bucket in index.values():
        for i, j in itertools.combinations(bucket, 2):
            if (i, j) in edges:
                continue
            fa, ta = items[i]
            fb, tb = items[j]
            if fa.path == fb.path and (fa.path not in giant_files or fa.name == fb.name):
                continue  # 普通文件内部不比；同文件同名多为 trait 的多个 impl
            if not is_near_duplicate(ta, tb) or not ((ta & tb) - common):
                continue
            jac, cont, _ = similarity(ta, tb)
            edges[(i, j)] = round(max(jac, cont * CONTAINMENT_WEIGHT), 4)
    adj: dict[int, dict[int, float]] = defaultdict(dict)
    for (i, j), w in edges.items():
        adj[i][j] = w
        adj[j][i] = w
    order = sorted(adj, key=lambda i: (-len(adj[i]), -sum(adj[i].values()), i))
    assigned: set[int] = set()
    clusters = []
    for hub in order:
        if hub in assigned:
            continue
        nbrs = sorted((j for j in adj[hub] if j not in assigned), key=lambda j: (-adj[hub][j], j))
        if not nbrs:
            continue
        members = [hub] + nbrs[: max_cluster - 1]
        assigned.update(members)
        clusters.append(_cluster_row(items, hub, members, adj, giant_files))
    clusters.sort(key=lambda c: (-c["score"], -c["size"], c["hub"]["evidence"]))
    for rank, c in enumerate(clusters[:top], 1):
        c["rank"] = rank
    return clusters[:top]


def _cluster_row(items, hub: int, members: list[int], adj, giant_files) -> dict:
    fns = [items[i][0] for i in members]
    files = sorted({f.path for f in fns})
    hub_fn, hub_toks = items[hub]
    sims = [adj[hub][j] for j in members if j != hub]
    mean = sum(sims) / len(sims)
    shared = frozenset.intersection(*[items[i][1] for i in members])
    total_loc = sum(f.loc for f in fns)
    # 可删行估计：保留最长实现，其余实现最多删掉其函数体（保守上界，由 auditor 复核）。
    removable = total_loc - max(f.loc for f in fns)
    score = round(mean * removable * (CROSS_FILE_BONUS if len(files) > 1 else 1.0), 3)
    return {
        "hub": {"name": hub_fn.name, "evidence": f"{hub_fn.path}:{hub_fn.line}", "tokens": sorted(hub_toks)},
        "size": len(fns),
        "files": files,
        "cross_file": len(files) > 1,
        "in_giant_file": any(f in giant_files for f in files),
        "shared_tokens": sorted(shared),
        "mean_similarity": round(mean, 4),
        "total_loc": total_loc,
        "est_removable_loc": removable,
        "score": score,
        "members": [
            {
                "name": f.name,
                "evidence": f"{f.path}:{f.line}",
                "loc": f.loc,
                "pub": f.is_pub,
                "similarity_to_hub": 1.0 if i == hub else adj[hub][i],
                "tokens": sorted(items[i][1]),
            }
            for i, f in sorted(zip(members, fns), key=lambda x: (x[1].path, x[1].line, x[1].name))
        ],
    }


# ---------------------------------------------------------------------------
# Top-3 GC 候选模板（4 个必填字段 + 反膨胀约束）
# ---------------------------------------------------------------------------


def test_target(path: str) -> tuple[str, str]:
    """测试所在文件 → (``--lib`` | ``--test <stem>``, 清单)。``tests/`` 下一级文件是集成测试目标。"""
    p = PurePosixPath(path)
    manifest = manifest_for_static(path)
    crate_dir = PurePosixPath(manifest).parent
    rel = p.relative_to(crate_dir) if str(p).startswith(str(crate_dir) + "/") else p
    if len(rel.parts) >= 2 and rel.parts[0] == "tests":
        return f"--test {PurePosixPath(rel.parts[1]).stem}", manifest
    return "--lib", manifest


def manifest_for_static(path: str) -> str:
    """不依赖文件系统的清单推断：``rust/crates/<c>/`` → 该 crate，其余（含 plugins）→ cadpeek_rs。"""
    parts = PurePosixPath(path).parts
    if len(parts) >= 3 and parts[:2] == ("rust", "crates"):
        return f"rust/crates/{parts[2]}/Cargo.toml"
    return DEFAULT_MANIFEST


def module_filter(path: str) -> str | None:
    """``src/`` 下文件的模块路径（``rich_ir/normalize.rs`` → ``rich_ir::normalize``）。"""
    p = PurePosixPath(path)
    if "src" not in p.parts:
        return None
    rel = p.parts[p.parts.index("src") + 1 :]
    if not rel or rel[0] == "bin":
        return None
    mods = list(rel[:-1])
    stem = PurePosixPath(rel[-1]).stem
    if stem not in ("mod", "lib", "main"):
        mods.append(stem)
    return "::".join(mods) or None


def cargo_test(manifest: str, rest: str) -> str:
    feats = f" {DEFAULT_MANIFEST_FEATURES}" if manifest == DEFAULT_MANIFEST else ""
    return f"cargo test --manifest-path {manifest}{feats} {rest}"


def regression_commands(tests: list[TestFn], members: list[tuple[str, str]], limit: int = MAX_TEST_CMDS) -> list[str]:
    """给候选生成可直接执行的回归命令。

    优先引用了成员函数的真实 ``#[test]``（按命中成员数排序）；没有任何测试引用的成员，
    回退到其所在模块的过滤器（``--lib rich_ir::normalize::``）；最后固定跑架构门禁。
    """
    names = {n for n, _ in members if n}
    hits: dict[tuple[str, str, str], int] = {}
    referenced: set[str] = set()
    for t in tests:
        found = names & t.idents
        if found:
            referenced |= found
            flag, manifest = test_target(t.path)
            key = (manifest, flag, t.name)
            hits[key] = max(len(found), hits.get(key, 0))
    ranked = sorted(hits.items(), key=lambda kv: (-kv[1], kv[0]))
    cmds = [cargo_test(manifest, f"{flag} {name}") for (manifest, flag, name), _ in ranked[:limit]]
    fallback: list[str] = []
    for name, path in sorted(members, key=lambda m: (m[1], m[0])):
        if name in referenced:
            continue
        mod = module_filter(path)
        cmd = cargo_test(manifest_for_static(path), f"--lib {mod}::") if mod else None
        if cmd and cmd not in fallback:
            fallback.append(cmd)
    cmds += fallback[: max(0, limit + 2 - len(cmds))]
    if not cmds:
        cmds = sorted({cargo_test(manifest_for_static(p), "--lib") for _, p in members})
    cmds.append("python3 scripts/ci/verify_architecture_gates.py --phase p2")
    return cmds


INVARIANT_TEMPLATE = (
    "TODO(auditor): 写出删除/合并前后必须逐字相等的可观测输出（例如同一 fixture 的 "
    "inspect/measure/render JSON 哈希、返回值真值表），并列出会被影响的调用点。"
)


def build_candidates(clusters: list[dict], clones: dict, hotspots: list[dict], tests: list[TestFn]) -> list[dict]:
    heat = {h["path"]: h["score"] for h in hotspots}
    pool = []
    for c in clusters:
        if c["est_removable_loc"] <= 0:
            continue
        h = max((heat.get(p, 0) for p in c["files"]), default=0)
        pool.append(
            {
                "source": "semantic_near_duplicate",
                "title": "合并近重复 helper：" + " / ".join(m["name"] for m in c["members"][:4]),
                "evidence": [m["evidence"] for m in c["members"]],
                "est_net_deleted_lines": -int(c["est_removable_loc"]),
                "behavior_invariant_check": INVARIANT_TEMPLATE,
                "regression_test_commands": regression_commands(
                    tests, [(m["name"], m["evidence"].rsplit(":", 1)[0]) for m in c["members"]]
                ),
                "_rank": (h > 0, c["score"] * (1 + h / 1e6)),
            }
        )
    for d in clones.get("top") or []:
        if not d["a"]["path"] or not d["b"]["path"]:
            continue
        paths = [d["a"]["path"], d["b"]["path"]]
        h = max(heat.get(p, 0) for p in paths)
        pool.append(
            {
                "source": "exact_clone",
                "title": f"消除 {d['lines']} 行精确克隆",
                "evidence": [f"{s['path']}:{s['start']}-{s['end']}" for s in (d["a"], d["b"])],
                "est_net_deleted_lines": -int(d["lines"]),
                "behavior_invariant_check": INVARIANT_TEMPLATE,
                "regression_test_commands": regression_commands(tests, [("", p) for p in paths]),
                "_rank": (h > 0, d["lines"] * 1.0 * (1 + h / 1e6)),
            }
        )
    pool.sort(key=lambda c: (not c["_rank"][0], -c["_rank"][1], c["evidence"][0]))
    out = []
    for rank, c in enumerate(pool[:MAX_CANDIDATES], 1):
        c.pop("_rank")
        c["rank"] = rank
        c["forbidden"] = "禁止引入新 trait / framework / generalization；只允许删除、内联、复用既有 helper。"
        out.append(c)
    return out


def validate_candidate(cand: dict, *, allow_placeholders: bool = True) -> list[str]:
    """校验 4 个必填字段与反膨胀约束；返回违约信息列表（空表示合规）。"""
    errs = []
    for key in REQUIRED_CANDIDATE_FIELDS:
        if key not in cand or cand[key] in (None, "", []):
            errs.append(f"missing required field: {key}")
    ev = cand.get("evidence")
    if ev is not None:
        if not isinstance(ev, list) or not ev:
            errs.append("evidence must be a non-empty list of file:line")
        else:
            errs += [f"evidence not file:line: {e!r}" for e in ev if not EVIDENCE_RE.match(str(e))]
    net = cand.get("est_net_deleted_lines")
    if net is not None and (isinstance(net, bool) or not isinstance(net, int)):
        errs.append("est_net_deleted_lines must be an integer")
    elif isinstance(net, int) and net > 0:
        errs.append(f"est_net_deleted_lines must be <= 0, got {net}")
    cmds = cand.get("regression_test_commands")
    if cmds is not None and (not isinstance(cmds, list) or not all(isinstance(c, str) and c.strip() for c in cmds)):
        errs.append("regression_test_commands must be a non-empty list of shell commands")
    inv = cand.get("behavior_invariant_check")
    if isinstance(inv, str) and not allow_placeholders and PLACEHOLDER_RE.search(inv):
        errs.append("behavior_invariant_check still contains a placeholder")
    text = " ".join(str(cand.get(k, "")) for k in ("title", "plan", "behavior_invariant_check"))
    for pat in FORBIDDEN_BLOAT_PATTERNS:
        if pat.search(text):
            errs.append(f"forbidden bloat approach: {pat.pattern}")
    return errs


# ---------------------------------------------------------------------------
# 汇总与输出
# ---------------------------------------------------------------------------


def scan(
    repo: Path,
    *,
    days: int = DEFAULT_DAYS,
    top: int = DEFAULT_TOP,
    giant_loc: int = DEFAULT_GIANT_LOC,
    jscpd: str = "auto",
    jscpd_report: str | None = None,
) -> dict:
    head = head_info(repo)
    loaded = load_sources(repo, list_rust_files(repo), with_tests=True)
    files = [f for f in loaded if not is_test_path(f.path)]
    tests = [t for f in loaded for t in f.tests]
    giant = {f.path for f in files if f.loc >= giant_loc}
    heat = commit_heat(repo, days, head["commit_time"])
    hotspots = score_hotspots(files, heat, top)
    clones = run_jscpd(repo, jscpd, jscpd_report, top)
    all_fns = [fn for f in files for fn in f.fns]
    clusters = cluster_near_duplicates(all_fns, giant, top)
    candidates = build_candidates(clusters, clones, hotspots, tests)
    giant_rows = sorted(({"path": f.path, "loc": f.loc} for f in files if f.path in giant),
                        key=lambda r: (-r["loc"], r["path"]))
    return {
        "schema_version": SCHEMA_VERSION,
        "tool": "scripts/audit/gc_scan.py",
        "read_only": True,
        "head": head,
        "params": {
            "days": days,
            "top": top,
            "giant_loc": giant_loc,
            "jaccard_threshold": JACCARD_THRESHOLD,
            "containment_threshold": round(CONTAINMENT_THRESHOLD, 4),
            "min_shared_tokens": MIN_SHARED_TOKENS,
            "common_df_ratio": COMMON_DF_RATIO,
            "max_cluster": MAX_CLUSTER,
            "jscpd_min_lines": JSCPD_MIN_LINES,
            "jscpd_min_tokens": JSCPD_MIN_TOKENS,
            "stop_tokens": sorted(STOP_TOKENS),
        },
        "totals": {
            "rust_files": len(files),
            "non_test_loc": sum(f.loc for f in files),
            "functions": len(all_fns),
            "test_functions": len(tests),
            "files_touched_in_window": sum(1 for f in files if heat.get(f.path)),
        },
        "giant_files": giant_rows,
        "signal_a_hotspots": hotspots,
        "signal_b_exact_clones": clones,
        "signal_c_semantic_clusters": clusters,
        "top_candidates": candidates,
    }


def to_json(result: dict) -> str:
    return json.dumps(result, ensure_ascii=False, indent=2, sort_keys=True) + "\n"


def _md_escape(s: str) -> str:
    return s.replace("|", "\\|")


def render_top3(result: dict) -> str:
    lines = ["## Top-3 GC Candidates", ""]
    lines.append(
        "> 每个候选必须填满 4 个字段：`evidence`（精确 file:line）、`est_net_deleted_lines`（≤ 0）、"
        "`behavior_invariant_check`、`regression_test_commands`。"
        "**禁止**以新 trait / framework / generalization 作为清理手段。"
    )
    lines.append("")
    if not result["top_candidates"]:
        lines += ["_本轮没有满足条件的候选。_", ""]
    for c in result["top_candidates"]:
        lines.append(f"### {c['rank']}. {c['title']}（{c['source']}）")
        lines.append("")
        lines.append("- **evidence**: " + ", ".join(f"`{e}`" for e in c["evidence"]))
        lines.append(f"- **est_net_deleted_lines**: `{c['est_net_deleted_lines']}`（估计值，必须 ≤ 0）")
        lines.append(f"- **behavior_invariant_check**: {c['behavior_invariant_check']}")
        lines.append("- **regression_test_commands**:")
        lines += [f"  - `{cmd}`" for cmd in c["regression_test_commands"]]
        lines.append(f"- **forbidden**: {c['forbidden']}")
        lines.append("")
    return "\n".join(lines)


def render_markdown(result: dict) -> str:
    h, t, p = result["head"], result["totals"], result["params"]
    out = [
        "# Architecture GC Scan",
        "",
        f"- HEAD: `{h['sha']}`（窗口锚点 = HEAD 提交时间 `{h['commit_time']}`，回看 {p['days']} 天）",
        (
            f"- Rust 非测试源文件 {t['rust_files']} 个，非测试 LOC {t['non_test_loc']}，fn 声明 {t['functions']} 个，"
            f"窗口内被触达文件 {t['files_touched_in_window']} 个"
        ),
        f"- 巨型文件（非测试 LOC ≥ {p['giant_loc']}）：{len(result['giant_files'])} 个",
        "- 只读：本报告由 `scripts/audit/gc_scan.py` 生成，不修改任何代码。",
    ]
    if h.get("shallow") or h.get("oldest_commit_time", 0) > h["commit_time"] - p["days"] * 86400:
        out.append("- ⚠️ 可见历史短于回看窗口（浅克隆或历史被压缩），commits 计数只覆盖可见部分。")
    out += [
        "",
        "## Signal A — Heat × Size",
        "",
        "| # | file | commits | non-test LOC | score |",
        "|---|---|---:|---:|---:|",
    ]
    out += [f"| {r['rank']} | `{r['path']}` | {r['commits']} | {r['loc']} | {r['score']} |"
            for r in result["signal_a_hotspots"]]
    clones = result["signal_b_exact_clones"]
    out += ["", "## Signal B — Exact Clones (jscpd)", ""]
    if clones["status"] != "ok":
        out.append(f"_skipped: {clones['reason']}_")
    else:
        out.append(f"- clones: {clones['clone_count']}，duplicated lines: {clones.get('duplicated_lines')}，"
                   f"percentage: {clones.get('percentage')}")
        out += ["", "| lines | tokens | A | B |", "|---:|---:|---|---|"]
        out += [f"| {d['lines']} | {d['tokens']} | `{d['a']['path']}:{d['a']['start']}-{d['a']['end']}` | "
                f"`{d['b']['path']}:{d['b']['start']}-{d['b']['end']}` |" for d in clones["top"]]
    out += [
        "",
        "## Signal C — Semantic Near-Duplicate Function Names",
        "",
        "| # | hub | members | files | mean sim | est. removable LOC | score |",
        "|---|---|---|---:|---:|---:|---:|",
    ]
    for c in result["signal_c_semantic_clusters"]:
        members = "<br>".join(f"`{m['name']}` `{m['evidence']}`" for m in c["members"])
        out.append(f"| {c['rank']} | `{c['hub']['name']}` | {_md_escape(members)} | {len(c['files'])} | "
                   f"{c['mean_similarity']} | {c['est_removable_loc']} | {c['score']} |")
    out += ["", render_top3(result)]
    return "\n".join(out).rstrip() + "\n"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Read-only architecture GC scanner (heat×size, clones, near-dup names)")
    ap.add_argument("--repo", default=str(REPO_ROOT))
    ap.add_argument("--days", type=int, default=DEFAULT_DAYS)
    ap.add_argument("--top", type=int, default=DEFAULT_TOP)
    ap.add_argument("--giant-loc", type=int, default=DEFAULT_GIANT_LOC)
    ap.add_argument("--jscpd", choices=("auto", "off"), default="auto")
    ap.add_argument("--jscpd-report", default=None, help="ingest an existing jscpd JSON report instead of running jscpd")
    ap.add_argument("--json-out", default=None)
    ap.add_argument("--md-out", default=None)
    ap.add_argument("--summary-out", default=None, help="append the Top-3 section (e.g. $GITHUB_STEP_SUMMARY)")
    args = ap.parse_args(argv)
    if args.days <= 0 or args.top <= 0 or args.giant_loc <= 0:
        ap.error("--days/--top/--giant-loc must be positive")
    result = scan(Path(args.repo), days=args.days, top=args.top, giant_loc=args.giant_loc,
                  jscpd=args.jscpd, jscpd_report=args.jscpd_report)
    bad = [e for c in result["top_candidates"] for e in validate_candidate(c)]
    if bad:
        print("gc_scan: candidate schema violation:\n  " + "\n  ".join(bad), file=sys.stderr)
        return 2
    md = render_markdown(result)
    if args.json_out:
        Path(args.json_out).write_text(to_json(result), encoding="utf-8")
    if args.md_out:
        Path(args.md_out).write_text(md, encoding="utf-8")
    if args.summary_out:
        with open(args.summary_out, "a", encoding="utf-8") as fh:
            fh.write(render_top3(result) + "\n")
    if not (args.json_out or args.md_out):
        sys.stdout.write(md)
    return 0


if __name__ == "__main__":
    sys.exit(main())
