#!/usr/bin/env python3
"""``dorny/paths-filter`` 过滤语义的三值求值器（Refs #797）。

``verify_ci_path_filters.py`` 需要判断“某个受跟踪文件一定会触发某个路径过滤”。过滤的真实
语义由 ``dorny/paths-filter`` 决定：``filters`` 是一段 YAML，每条规则是 picomatch glob
（``{dot: true}``），可带变更状态（``added|modified: 'glob'``）和 YAML 锚点引用；多条规则
按 ``predicate-quantifier``（``some`` / ``every`` / ``some-with-excludes``）合并。见
https://github.com/dorny/paths-filter/blob/v4/src/filter.ts 。

本模块只依赖标准库，按三值逻辑（``True`` / ``False`` / ``None`` 表示无法精确判定）求值：

* glob 编译成与 picomatch 输出同构的 Python 正则，覆盖前导 ``!`` 取反（奇偶计数）、
  ``./`` 前缀、``\\`` 转义、``*``、``**``（含 ``a/**``、``**/a``、``a/**/b`` 各特例）、``?``、
  ``{a,b}`` 及嵌套、``[...]`` 字符类（含 picomatch 的字面量备选与 ``[^...]`` 不跨 ``/``）、
  ``(a|b)`` 分组与 ``|`` 分支、``@() ?() +() *() !()`` 扩展 glob、开头的 ``/``（按字面量
  ``/`` 处理：仓库相对路径永远不以 ``/`` 开头，所以这样的 glob 不会命中任何文件）。
* ``dorny/paths-filter@v4`` 当前打包 picomatch 2.3.1，其主干已升级到 ^4.0.7。两版在
  ``{1..3}`` 区间、三个及以上连续 ``*``、``**`` 紧贴 ``(``/``{`` 等写法上结果不同；这些写法
  以及 picomatch 自身的怪癖（双引号转义、``(?`` 正则透传、``+`` 量词透传、字符类内转义、
  POSIX 字符类、未闭合的括号）一律判为“无法精确判定”。调用方据此给出失败关闭且带原因的
  结论，而不是静默放行，也不会因为 glob 合法却罕见而整段崩溃。
* 正确性由 ``tests/test_ci_path_filters.py`` 的金标表（picomatch 2.3.1 与 4.0.7 实测结果）
  保证；``PICOMATCH_DIFF_DIRS`` 指向本地 picomatch 时还会做随机差分测试。

求值域：git 受跟踪文件的仓库相对 POSIX 路径（非空、无首尾 ``/``、无空段、无 ``.``/``..``
段、无换行）。域外路径一律返回 ``None``。
"""
from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Iterable, Optional

Tri = Optional[bool]  # True / False / None（无法精确判定）

# dorny/paths-filter src/file.ts 的 ChangeStatus；None 代表 git 状态码不在 statusMap 内（如
# typechange ``T``），此时只有不带状态限制的规则能命中。
CHANGE_STATUSES: tuple[Optional[str], ...] = (
    "added",
    "copied",
    "deleted",
    "modified",
    "renamed",
    "unmerged",
    None,
)
QUANTIFIERS = ("some", "every", "some-with-excludes")
DEFAULT_QUANTIFIER = "some"

# picomatch constants.REPLACEMENTS：整串替换，先于一切解析。
_REPLACEMENTS = {"***": "*", "**/**": "**", "**/**/**": "**"}
# picomatch parse 的快速路径条件（不满足时 ``|`` 是正则分支，满足时是字面量）。
_FASTPATH_BLOCKERS = re.compile(r'(^[*!]|[/()\[\]{}"])')
# picomatch utils.hasRegexChars。
_REGEX_CHARS = re.compile(r"[-*+?.^${}(|)\[\]]")
# 扩展 glob 分支只接受纯字面量（不含 glob 元字符、空白、转义）。
_PLAIN_BRANCH = re.compile(r'[^\s?*+@!()\[\]{}|\\"]+')

_STAR = "[^/]*?"
_GLOBSTAR = ".*"  # 求值域内 picomatch globstar 与 ``.*`` 等价（域内没有 ./.. 段）
_ONE_CHAR = "(?=.)"
_NO_DOTS = r"(?!(?:^|/)\.{1,2}(?:/|$))"
_NO_DOTS_SLASH = r"(?!\.{1,2}(?:/|$))"
_NO_DOT_SLASH = r"(?!\.{0,1}(?:/|$))"


class GlobUnknown(Exception):
    """glob 落在两版 picomatch 不一致或 picomatch 怪癖区域，无法精确求值。"""


class FilterSyntaxError(ValueError):
    """过滤 YAML 本身不合法（dorny/paths-filter 运行时同样会失败）。"""


def k_not(a: Tri) -> Tri:
    return None if a is None else not a


def k_any(values: Iterable[Tri]) -> Tri:
    unknown = False
    for v in values:
        if v is True:
            return True
        if v is None:
            unknown = True
    return None if unknown else False


def k_all(values: Iterable[Tri]) -> Tri:
    unknown = False
    for v in values:
        if v is False:
            return False
        if v is None:
            unknown = True
    return None if unknown else True


def is_domain_path(path: str) -> bool:
    return (
        bool(path)
        and "\n" not in path
        and "\r" not in path
        and "\0" not in path
        and all(seg not in ("", ".", "..") for seg in path.split("/"))
    )


# --------------------------------------------------------------------------- glob


@dataclass(frozen=True)
class Glob:
    """一个 picomatch(pattern, {dot: true}) 匹配器的三值模型。"""

    raw: str
    negated: bool
    regex: Optional[re.Pattern[str]]
    unknown_reason: Optional[str] = None

    @property
    def known(self) -> bool:
        return self.regex is not None

    def match(self, path: str) -> Tri:
        """等价于 picomatch 匹配器 ``matcher(path)``（取反 glob 已含取反）。"""
        if path == self.raw:  # picomatch.test 的整串相等快路径
            return True
        if not is_domain_path(path) or self.regex is None:
            return None
        hit = self.regex.match(path) is not None
        return (not hit) if self.negated else hit


def _strip_prefix(s: str) -> str:
    return s[2:] if s.startswith("./") else s


def _negation_run(s: str) -> tuple[bool, str]:
    """picomatch parse 的 negate()：首字符 ``!``（非 ``!(``）起的连续 ``!`` 按奇偶取反。"""
    if not s.startswith("!") or _starts_negate_extglob(s, 0):
        return False, s
    i, count = 1, 1
    while i < len(s) and s[i] == "!" and (s[i + 1 : i + 2] != "(" or s[i + 2 : i + 3] == "?"):
        i += 1
        count += 1
    return count % 2 == 1, s[i:]


def _starts_negate_extglob(s: str, i: int) -> bool:
    return s[i + 1 : i + 2] == "(" and (s[i + 2 : i + 3] != "?" or s[i + 3 : i + 4] not in tuple("!=<:"))


def _class_escape(ch: str) -> str:
    return "\\" + ch if ch in "\\]^-[" else ch


class _Compiler:
    """把 picomatch glob 编译成同构 Python 正则主体；遇到无法精确判定的写法抛 GlobUnknown。"""

    def __init__(self, src: str, fast: bool):
        self.s = src
        self.n = len(src)
        self.fast = fast
        self.out: list[str] = []
        self.kinds: list[str] = ["bos"]  # 已产生 token 的类型（对应 picomatch token.type）
        self.values: list[str] = [""]
        self.stack: list[dict] = []  # brace / paren / extglob
        self.paren_deficit = False

    # ---- helpers
    def push(self, kind: str, output: str, value: str = "") -> None:
        self.out.append(output)
        self.kinds.append(kind)
        self.values.append(value)

    def ch(self, k: int) -> str:
        return self.s[k] if 0 <= k < self.n else ""

    def in_parens(self) -> bool:
        return any(e["kind"] in ("paren", "extglob") for e in self.stack)

    def in_braces(self) -> bool:
        return any(e["kind"] == "brace" for e in self.stack)

    def top(self) -> Optional[str]:
        return self.stack[-1]["kind"] if self.stack else None

    @staticmethod
    def unknown(reason: str) -> GlobUnknown:
        return GlobUnknown(reason)

    # ---- main loop
    def compile(self) -> str:
        s, n = self.s, self.n
        i = 0
        while i < n:
            c = s[i]
            if c == "\\":
                if self.fast:
                    raise self.unknown("backslash escape in a fast-path glob")
                nxt = self.ch(i + 1)
                if nxt in ("/", ".", ";"):
                    i += 1  # picomatch 丢弃反斜杠，下一字符照常解析
                    continue
                if nxt == "" or nxt == "\\":
                    raise self.unknown("trailing or repeated backslash")
                if nxt.isascii() and nxt.isalnum():
                    raise self.unknown(f"'\\{nxt}' is passed to the regex engine as an escape class")
                self.push("text", re.escape(nxt), nxt)
                i += 2
                continue
            if c in ('"', "\0"):
                raise self.unknown("double quotes / NUL are picomatch quoting syntax")
            if c == "(":
                self.stack.append({"kind": "paren"})
                self.push("paren", "(", "(")
                i += 1
                continue
            if c == ")":
                i = self._close_paren(i)
                continue
            if c == "[":
                i = self._bracket(i)
                continue
            if c == "]":
                self.push("text", r"\]", "]")
                i += 1
                continue
            if c == "{":
                self.stack.append({"kind": "brace", "out": len(self.out), "comma": False})
                self.push("brace", "(", "{")
                i += 1
                continue
            if c == "}":
                i = self._close_brace(i)
                continue
            if c == ",":
                if self.top() == "brace":
                    self.stack[-1]["comma"] = True
                    self.push("comma", "|", ",")
                else:
                    self.push("comma", ",", ",")
                i += 1
                continue
            if c == "|":
                self.push("text", r"\|" if self.fast else "|", "|")
                i += 1
                continue
            if c == "/":
                self.push("slash", "/", "/")
                i += 1
                continue
            if c == ".":
                if self.in_braces() and self.kinds[-1] == "dot":
                    raise self.unknown("brace range '{x..y}' differs between picomatch 2.x and 4.x")
                in_group = self.in_braces() or self.in_parens() or self.paren_deficit
                kind = "dot" if in_group or self.kinds[-1] in ("bos", "slash") else "text"
                self.push(kind, r"\.", ".")
                i += 1
                continue
            if c == "?":
                is_group = self.values[-1] == "("
                if not is_group and self.ch(i + 1) == "(" and self.ch(i + 2) != "?":
                    i = self._extglob_open(i, "qmark")
                    continue
                if self.kinds[-1] == "paren":
                    raise self.unknown("'?' after a parenthesis is passed to the regex engine")
                self.push("qmark", "[^/]", "?")
                i += 1
                continue
            if c == "!":
                if _starts_negate_extglob(s, i):
                    i = self._extglob_open(i, "negate")
                    continue
                self.push("text", re.escape(c), c)
                i += 1
                continue
            if c == "+":
                if self.ch(i + 1) == "(" and self.ch(i + 2) != "?":
                    i = self._extglob_open(i, "plus")
                    continue
                if self.values[-1] == "(":
                    self.push("plus", r"\+", "+")
                elif self.kinds[-1] in ("bracket", "paren", "brace") or self.in_parens():
                    raise self.unknown("'+' after a group is passed to the regex engine as a quantifier")
                else:
                    self.push("plus", r"\+", "+")
                i += 1
                continue
            if c == "@":
                if self.ch(i + 1) == "(" and self.ch(i + 2) != "?":
                    self.push("at", "", "@")  # 随后的 ( 按普通分组解析
                else:
                    self.push("text", "@", "@")
                i += 1
                continue
            if c == "*":
                i = self._stars(i)
                continue
            self.push("text", re.escape(c), c)
            i += 1

        if self.stack:
            raise self.unknown("unclosed '{', '(' or extglob")
        return "".join(self.out)

    # ---- parens / extglobs
    def _close_paren(self, i: int) -> int:
        if not self.stack:
            if re.search(r"[(){]", self.s[i + 1 :]):
                raise self.unknown("unbalanced ')' makes picomatch's paren counter negative")
            self.paren_deficit = True  # picomatch: parens < 0，此后 '.' 一律按 dot token 处理
            self.push("paren", r"\)", ")")
            return i + 1
        if self.top() == "brace":
            raise self.unknown("interleaved braces and parentheses")
        entry = self.stack.pop()
        if entry["kind"] == "paren":
            self.push("paren", ")", ")")
            return i + 1
        kind = entry["type"]
        body = self.s[entry["start"] + 2 : i]
        if kind in ("plus", "star", "negate"):
            branches = body.split("|")
            if not all(_PLAIN_BRANCH.fullmatch(b) for b in branches):
                raise self.unknown(f"non-literal body in '{self.s[entry['start']]}(...)'")
            if kind in ("plus", "star") and _repeated_char_overlap(branches):
                raise self.unknown("repeated-char extglob branches are rewritten by picomatch 4.x only")
            if kind == "negate" and "/" in body:
                raise self.unknown("'!(...)' containing '/' switches picomatch to a globstar body")
        if kind == "qmark":
            close = ")?"
        elif kind == "plus":
            close = ")+"
        elif kind == "star":
            close = ")*"
        else:  # negate
            rest = self.s[i + 1 :]
            close = ")$))" + _STAR if (i == self.n - 1 or re.fullmatch(r"\)+", rest)) else "))" + _STAR + ")"
        self.push("paren", close, ")")
        return i + 1

    def _extglob_open(self, i: int, kind: str) -> int:
        self.stack.append({"kind": "extglob", "type": kind, "start": i})
        self.push(kind, "" if "".join(self.out) else _ONE_CHAR, self.s[i])
        self.push("paren", "(?:(?!(?:" if kind == "negate" else "(?:", "(")
        return i + 2

    # ---- braces
    def _close_brace(self, i: int) -> int:
        if not self.in_braces():
            self.push("text", r"\}", "}")
            return i + 1
        if self.top() != "brace":
            raise self.unknown("interleaved braces and parentheses")
        entry = self.stack.pop()
        if entry["comma"]:
            self.push("brace", ")", "}")
        else:  # 没有逗号：picomatch 输出字面量 {…}，内部 glob 照常生效
            self.out[entry["out"]] = r"\{"
            self.push("brace", r"\}", "}")
        return i + 1

    # ---- brackets
    def _bracket(self, i: int) -> int:
        s = self.s
        if "]" not in s[i + 1 :]:
            self.push("bracket", r"\[", "[")
            return i + 1
        j, buf = i + 1, ""
        while j < self.n:
            ch = s[j]
            if ch == "\\":
                raise self.unknown("escape inside a character class")
            if ch == "]" and buf not in ("", "^"):
                break
            buf += ch
            j += 1
        else:
            raise self.unknown("unclosed character class")
        if "[" in buf and ":" in buf:
            raise self.unknown("POSIX character class")
        negated = buf.startswith("^")
        body = buf[1:] if negated else buf
        items: list[str] = []
        k = 0
        while k < len(body):
            a = body[k]
            if k + 2 < len(body) and body[k + 1] == "-":
                b = body[k + 2]
                if ord(a) > ord(b):
                    raise self.unknown("reversed range makes the regex invalid")
                items.append(f"{_class_escape(a)}-{_class_escape(b)}")
                k += 3
            else:
                items.append(_class_escape(a))
                k += 1
        if negated and "/" not in buf:
            items.append("/")
        cls = "[" + ("^" if negated else "") + "".join(items) + "]"
        if not _REGEX_CHARS.search(buf):
            cls = "(?:" + re.escape("[" + buf + "]") + "|" + cls + ")"
        self.push("bracket", cls, "[" + buf + "]")
        return j + 1

    # ---- stars
    def _star_prefix(self, i: int, after: str) -> str:
        """picomatch 给段首 ``*`` 加的前瞻：NO_DOT(S)_SLASH 与 ONE_CHAR（快速路径没有）。"""
        if self.fast:
            return ""
        prev = self.kinds[-1]
        if prev == "dot":
            head = _NO_DOT_SLASH
        elif i == 0 or prev == "slash":
            head = _NO_DOTS_SLASH
        else:
            return ""
        return head + ("" if after.startswith("*") else _ONE_CHAR)

    def _stars(self, i: int) -> int:
        s, n = self.s, self.n
        run = 1
        while i + run < n and s[i + run] == "*":
            run += 1
        after = s[i + run :]
        if run == 1:
            if re.match(r"\([^?]", after):
                return self._extglob_open(i, "star")
            self.push("star", self._star_prefix(i, after) + _STAR, "*")
            return i + 1
        if run > 2:
            raise self.unknown("three or more consecutive '*' differ between picomatch 2.x and 4.x")
        if re.match(r"\([^?]", after):
            raise self.unknown("'**(' differs between picomatch 2.x and 4.x")
        prior = self.kinds[-1]
        if prior not in ("bos", "slash"):
            if prior == "paren" or (self.in_braces() and prior in ("comma", "brace")):
                raise self.unknown("'**' next to a group boundary")
            self.push("star", _STAR, "**")  # 非整段的 ** 等同单个 *
            return i + 2
        j = i + 2
        # picomatch 剥掉紧随其后的 ``/**``（后面是 / 或结尾）
        while s[j : j + 3] == "/**" and (j + 3 >= n or s[j + 3] == "/"):
            j += 3
        r = s[j : j + 1]
        if r and r != "/":
            if self.stack or r in "{()\\" or (r in "@!+?" and s[j + 1 : j + 2] == "("):
                raise self.unknown("'**' followed by a group or extglob")
            self.push("star", _STAR, "**")  # globstar 后接普通字符时 picomatch 退化为 *
            return j
        if self.stack:
            raise self.unknown("'**' segment inside a group")
        before = self.kinds[-2] if len(self.kinds) >= 2 else "bos"
        if not r:  # 结尾
            if prior == "bos":
                self.push("globstar", _GLOBSTAR, "**")
            elif before != "bos" and before not in ("star", "globstar"):
                self.out[-1] = "(?:/"
                self.push("globstar", _GLOBSTAR + "|$)", "**")
            else:
                self.push("globstar", _GLOBSTAR, "**")
            return j
        # r == "/"
        if prior == "slash" and before != "bos":
            end = "|$" if j + 1 < n else ""
            self.out[-1] = "(?:/"
            self.push("globstar", _GLOBSTAR + "/|/" + end + ")", "**")
            self.push("slash", "", "/")
            return j + 1
        if prior == "bos":
            self.push("globstar", "(?:^|/|" + _GLOBSTAR + "/)", "**")
            self.push("slash", "", "/")
            return j + 1
        self.push("globstar", _GLOBSTAR, "**")  # 以 /** 开头：普通 globstar，/ 照常解析
        return j


def _repeated_char_overlap(branches: list[str]) -> bool:
    if len(branches) < 2:
        return False
    vals = [b for b in branches if b and b == b[0] * len(b)]
    for x in range(len(vals)):
        for y in range(x + 1, len(vals)):
            a, b = vals[x], vals[y]
            if a[0] == b[0]:
                return True
    return False


def _fastpath_source(src: str) -> Optional[str]:
    """picomatch ``parse.fastpaths``（输入以 ``.`` 或 ``*`` 开头时优先使用）。"""
    s = _strip_prefix(_REPLACEMENTS.get(src, src))
    lead = "(?:" + _NO_DOTS + _GLOBSTAR + "/)?"
    table = {
        "*": _NO_DOTS + _ONE_CHAR + _STAR,
        ".*": r"\." + _ONE_CHAR + _STAR,
        "*.*": _NO_DOTS + _STAR + r"\." + _ONE_CHAR + _STAR,
        "*/*": _NO_DOTS + _STAR + "/" + _ONE_CHAR + _NO_DOTS_SLASH + _STAR,
        "**": _NO_DOTS + _GLOBSTAR,
        "**/*": lead + _NO_DOTS_SLASH + _ONE_CHAR + _STAR,
        "**/*.*": lead + _NO_DOTS_SLASH + _STAR + r"\." + _ONE_CHAR + _STAR,
        "**/.*": lead + r"\." + _ONE_CHAR + _STAR,
    }

    def create(x: str) -> Optional[str]:
        if x in table:
            return table[x]
        m = re.fullmatch(r"(.*?)\.(\w+)", x, re.ASCII)
        if not m:
            return None
        head = create(m.group(1))
        return None if head is None else head + r"\." + m.group(2)

    source = create(s)
    return None if source is None else source + "/?"


def compile_glob(pattern: str) -> Glob:
    """编译 picomatch(pattern, {dot: true})；空 glob 与 picomatch 一样直接报错。"""
    if not isinstance(pattern, str) or pattern == "":
        raise FilterSyntaxError("empty glob pattern (picomatch throws on it)")
    if pattern[0] in ".*":
        fast_source = _fastpath_source(pattern)
        if fast_source is not None:
            return Glob(pattern, False, re.compile("(?:" + fast_source + r")\Z", re.DOTALL))
    src = _REPLACEMENTS.get(pattern, pattern)
    src = _strip_prefix(src)
    fast = not _FASTPATH_BLOCKERS.search(src)
    negated, src = _negation_run(src)
    while src.startswith("./"):
        src = src[2:]
    try:
        body = _Compiler(src, fast).compile()
        regex = re.compile("(?:" + body + r")\Z", re.DOTALL)
    except GlobUnknown as exc:
        return Glob(pattern, negated, None, str(exc))
    except re.error as exc:  # pragma: no cover - 防御：同构正则在 Python 里不合法
        return Glob(pattern, negated, None, f"regex error: {exc}")
    return Glob(pattern, negated, regex)


# ------------------------------------------------------------------------- filters


@dataclass(frozen=True)
class Rule:
    """dorny/paths-filter 的 FilterRuleItem：一组 glob（OR）加可选状态限制。"""

    globs: tuple[Glob, ...]
    status: Optional[frozenset[str]] = None

    def status_ok(self, status: Optional[str]) -> bool:
        return self.status is None or status in self.status

    def is_match(self, path: str) -> Tri:
        return k_any(g.match(path) for g in self.globs)


def filter_matches(rules: list[Rule], path: str, status: Optional[str], quantifier: str) -> Tri:
    """等价于 dorny/paths-filter ``Filter.isMatch(file, rules)``，按三值逻辑求值。"""
    if quantifier == "every":
        return k_all((r.is_match(path) if r.status_ok(status) else False) for r in rules)
    if quantifier == "some-with-excludes":
        # 排除是终局的、与顺序无关：结论 = 没有任何取反 glob 排除它 且 至少一个普通 glob 命中。
        applicable = [r for r in rules if r.status_ok(status)]
        excluded = k_any(k_not(g.match(path)) for r in applicable for g in r.globs if g.negated)
        included = k_any(g.match(path) for r in applicable for g in r.globs if not g.negated)
        return k_all((k_not(excluded), included))
    return k_any((r.is_match(path) if r.status_ok(status) else False) for r in rules)


def covers(rules: list[Rule], path: str, quantifier: str) -> tuple[Tri, list[Optional[str]]]:
    """文件在任意变更状态下都会触发过滤吗？返回 (结论, 未命中或未知的状态列表)。"""
    results = {st: filter_matches(rules, path, st, quantifier) for st in CHANGE_STATUSES}
    verdict = k_all(results.values())
    missing = [st for st, v in results.items() if v is not True]
    return verdict, missing


# ------------------------------------------------------------------ workflow YAML


@dataclass
class PathsFilterConfig:
    """一个 dorny/paths-filter 步骤的 ``filters`` 与 ``predicate-quantifier``。"""

    rules: dict[str, list[Rule]]
    raw: dict[str, list[str]]  # 每个过滤展开后的原始 glob（含状态规则里的 glob）
    quantifier: str


_KEY_LINE = re.compile(r"([A-Za-z0-9_.-]+):(?:\s+&([A-Za-z0-9_-]+))?\s*(?:#.*)?")
_YAML_PLAIN_FORBIDDEN_START = tuple("-?:,[]{}#&*!|>'\"%@`")


def _strip_comment(text: str) -> str:
    out, quote = [], ""
    for idx, ch in enumerate(text):
        if quote:
            out.append(ch)
            if ch == quote:
                quote = ""
            continue
        if ch in ("'", '"'):
            quote = ch
        elif ch == "#" and (idx == 0 or text[idx - 1].isspace()):
            break
        out.append(ch)
    return "".join(out).rstrip()


def _scalar(text: str, line: str) -> str:
    text = text.strip()
    if len(text) >= 2 and text[0] == text[-1] == "'":
        return text[1:-1].replace("''", "'")
    if len(text) >= 2 and text[0] == text[-1] == '"':
        inner = text[1:-1]
        if "\\" in inner:
            try:
                import json

                return json.loads('"' + inner + '"')
            except ValueError as exc:
                raise FilterSyntaxError(f"bad double-quoted scalar in {line!r}") from exc
        return inner
    if not text or text.startswith(_YAML_PLAIN_FORBIDDEN_START) or ": " in text:
        raise FilterSyntaxError(
            f"not a plain YAML scalar (quote the glob): {line!r}"
        )
    return text


def _flow_list(text: str, line: str) -> list[str]:
    inner = text.strip()[1:-1]
    items, cur, quote = [], "", ""
    for ch in inner:
        if quote:
            cur += ch
            if ch == quote:
                quote = ""
        elif ch in ("'", '"'):
            quote = ch
            cur += ch
        elif ch == ",":
            items.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        items.append(cur)
    return [_scalar(x, line) for x in items]


def _find_filters_block(lines: list[str]) -> tuple[int, int, str]:
    for idx, line in enumerate(lines):
        if re.match(r"^\s*filters:\s*[|>][-+]?\s*$", line):
            indent = len(line) - len(line.lstrip())
            return idx, indent, line
    raise FilterSyntaxError("no 'filters: |' block found in workflow")


def _quantifier(lines: list[str], start: int, indent: int) -> str:
    """同一 ``with:`` 映射里的 ``predicate-quantifier``（缺省 some）。"""
    lo = start
    while lo > 0:
        prev = lines[lo - 1]
        if prev.strip() and len(prev) - len(prev.lstrip()) < indent:
            break
        lo -= 1
    hi = start + 1
    while hi < len(lines):
        nxt = lines[hi]
        if nxt.strip() and len(nxt) - len(nxt.lstrip()) < indent:
            break
        hi += 1
    for line in lines[lo:hi]:
        if len(line) - len(line.lstrip()) != indent:
            continue
        m = re.match(r"^\s*predicate-quantifier:\s*(.*)$", line)
        if m:
            value = _scalar(_strip_comment(m.group(1)), line)
            if value not in QUANTIFIERS:
                raise FilterSyntaxError(
                    f"invalid predicate-quantifier {value!r}; valid: {', '.join(QUANTIFIERS)}"
                )
            return value
    return DEFAULT_QUANTIFIER


_STATUS_KEY = re.compile(r"([A-Za-z]+(?:\s*\|\s*[A-Za-z]+)*)\s*:(?:\s+(.*))?")


def _status_entry(match: re.Match[str], line: str) -> list:
    statuses = frozenset(x.strip().lower() for x in match.group(1).split("|") if x.strip())
    value = (match.group(2) or "").strip()
    if not value:
        globs: list[str] = []  # 值写在下面缩进的块序列里
    elif value.startswith("["):
        if not value.endswith("]"):
            raise FilterSyntaxError(f"unterminated flow sequence in {line!r}")
        globs = _flow_list(value, line)
    else:
        globs = [_scalar(value, line)]
    return ["status", statuses, globs]


def parse_paths_filter(workflow_text: str) -> PathsFilterConfig:
    """解析工作流里第一个 ``filters: |`` 块（dorny/paths-filter 的输入）。

    支持 dorny 文档列出的 YAML 写法：字符串规则；``状态|状态: glob``、``状态: [glob, ...]``
    或值写成下一级块序列的状态规则（同一条目里可有多个状态键）；过滤名上的锚点
    ``name: &anchor`` 与引用 ``- *anchor``。其余 YAML 结构按语法错误报告。
    """
    lines = workflow_text.splitlines()
    start, base_indent, _ = _find_filters_block(lines)
    quantifier = _quantifier(lines, start, base_indent)
    raw: dict[str, list[list]] = {}
    anchors: dict[str, str] = {}
    current: Optional[str] = None
    key_indent: Optional[int] = None
    item_indent: Optional[int] = None
    item_entries: list[list] = []  # 当前条目里的状态规则（可继续追加）
    for line in lines[start + 1 :]:
        if not line.strip():
            continue
        indent = len(line) - len(line.lstrip())
        if indent <= base_indent:
            break
        body = _strip_comment(line.strip())
        if not body:
            continue
        if key_indent is None:
            key_indent = indent
        if indent == key_indent:
            m = _KEY_LINE.fullmatch(body)
            if not m:
                raise FilterSyntaxError(f"cannot parse path filter line: {line!r}")
            current = m.group(1)
            if current in raw:
                raise FilterSyntaxError(f"duplicate path filter {current!r}")
            raw[current] = []
            if m.group(2):
                anchors[m.group(2)] = current
            item_indent, item_entries = None, []
            continue
        if current is None or indent < key_indent:
            raise FilterSyntaxError(f"cannot parse path filter line: {line!r}")
        if item_indent is not None and indent > item_indent and item_entries:
            # 状态条目的续行：同一映射的另一个状态键，或上一个状态键的块序列元素
            sm = _STATUS_KEY.fullmatch(body)
            if sm and not body.startswith(("- ", "'", '"')):
                entry = _status_entry(sm, line)
                item_entries.append(entry)
                raw[current].append(entry)
                continue
            if body.startswith("- ") and not item_entries[-1][2]:
                item_entries[-1].append("block")
            if body.startswith("- ") and item_entries[-1][-1] == "block":
                item_entries[-1][2].append(_scalar(body[2:], line))
                continue
            raise FilterSyntaxError(f"cannot parse path filter line: {line!r}")
        if not body.startswith("- "):
            raise FilterSyntaxError(f"cannot parse path filter line: {line!r}")
        item_indent, item_entries = indent, []
        item = body[2:].strip()
        if item.startswith("*"):
            name = item[1:]
            if name not in anchors:
                raise FilterSyntaxError(f"unknown YAML alias {item!r} in {line!r}")
            raw[current].append(["alias", anchors[name]])
            continue
        sm = _STATUS_KEY.fullmatch(item)
        if sm and not item.startswith(("'", '"')):
            entry = _status_entry(sm, line)
            item_entries.append(entry)
            raw[current].append(entry)
            continue
        raw[current].append(["glob", _scalar(item, line)])

    rules: dict[str, list[Rule]] = {}
    flat: dict[str, list[str]] = {}

    def expand(name: str, seen: tuple[str, ...]) -> tuple[list[Rule], list[str]]:
        if name in seen:
            raise FilterSyntaxError(f"recursive YAML alias through {name!r}")
        out_rules: list[Rule] = []
        out_raw: list[str] = []
        for entry in raw[name]:
            if entry[0] == "alias":
                sub_rules, sub_raw = expand(entry[1], seen + (name,))
                out_rules.extend(sub_rules)
                out_raw.extend(sub_raw)
            elif entry[0] == "status":
                if not entry[2]:
                    raise FilterSyntaxError(f"status rule {sorted(entry[1])} in {name!r} has no glob")
                out_rules.append(Rule(tuple(compile_glob(p) for p in entry[2]), entry[1]))
                out_raw.extend(entry[2])
            else:
                out_rules.append(Rule((compile_glob(entry[1]),)))
                out_raw.append(entry[1])
        return out_rules, out_raw

    for name in raw:
        rules[name], flat[name] = expand(name, ())
    return PathsFilterConfig(rules, flat, quantifier)


def unknown_globs(rules: Iterable[Rule]) -> list[Glob]:
    return [g for r in rules for g in r.globs if not g.known]


def dead_globs(rules: Iterable[Rule], tracked: Iterable[str]) -> list[str]:
    """可精确求值、却一个受跟踪文件都不命中的非取反 glob（如误写开头的 ``/``）。"""
    files = list(tracked)
    dead = []
    for r in rules:
        for g in r.globs:
            if g.negated or not g.known:
                continue
            if not any(g.match(f) is True for f in files):
                dead.append(g.raw)
    return dead

