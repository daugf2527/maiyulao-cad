#!/usr/bin/env python3
"""校验 ``ci.yml`` 的 ``rust`` 路径过滤覆盖 Rust 构建与测试读取的全部受跟踪输入（Refs #797）。

``changes`` job 用 ``dorny/paths-filter`` 决定 PR 是否运行 Rust 测试与构建。Rust 代码会读取
``rust/`` 之外的受跟踪文件（``include_str!``、``#[path]``、测试里 ``CARGO_MANIFEST_DIR``
拼出的 fixture 路径、Cargo 清单的 ``path`` 键等）；这些文件若不被 ``rust`` 过滤命中，只改它们的
PR 会跳过 Rust checks。手写清单会随新增测试漂移，因此本门禁从源码推导输入集合，再按
paths-filter 的真实语义逐文件、逐变更状态求值。

输入集合（只依赖标准库）：

* 外部输入——``rust/`` 下每个 ``.rs`` 文件中的普通字符串字面量：

  - 以 ``../`` 开头：分别相对该文件目录（``include_str!``/``include_bytes!``/``#[path]``
    的语义）和所属 crate 的清单目录（``env!("CARGO_MANIFEST_DIR")`` 拼接的语义）解析；
  - 其余含 ``/`` 的字面量：相对仓库根解析（测试先求仓库根再 ``join`` 的写法）；
  - ``format!`` 占位符 ``{`` 之后的部分截掉，按其所在目录处理。

  解析结果只有命中受跟踪文件或含受跟踪文件的目录时才算输入；不存在的路径、未入库的路径
  （如 ``web/dist``）、仓库根以及引用文件自身的祖先目录（``"../.."`` 这类拼接基准）不算。这是保守的上界：误把字面量当输入只会多触发 CI，
  不会漏跑。
* ``rust/`` 下每个 ``Cargo.toml`` 中参与编译的路径：任意表里的 ``path``、``package.build``、
  ``workspace.members``/``default-members``。``readme``、``license-file``、``include``、
  ``exclude`` 只影响 ``cargo package``/``publish``，不参与构建与测试，单独列出、不要求覆盖。
* Cargo 分层配置与 rustup 覆盖文件：从各清单目录向上到仓库根的 ``.cargo/config.toml``、
  ``.cargo/config``、``rust-toolchain.toml``、``rust-toolchain``。
* 内部输入——``rust/`` 下的 ``.rs``、``Cargo.toml``、``Cargo.lock``、上述配置文件，以及被字面量
  引用的 ``rust/`` 内文件。过滤可以写排除（``!``）或换量词，因此不再假定 ``rust/**`` 一定生效，
  内部输入同样逐个求值。

过滤语义与 ``dorny/paths-filter@v4`` 一致：

* 从工作流里 ``uses: dorny/paths-filter@…`` 步骤的 ``with`` 读取 ``filters``（内联 YAML，
  或按 action 的规则——不含换行与 ``:``——视为仓库内配置文件路径）与 ``predicate-quantifier``
  （``some``/``every``/``some-with-excludes``，缺省 ``some``，其余取值与 action 一样报错）；
* 过滤 YAML 按 js-yaml（YAML 1.2 core schema）解析，支持锚点/别名、嵌套列表、按变更状态
  限定的条目（``added|modified: 'glob'``）；
* 每个 glob 由 :mod:`picomatch_compat`（picomatch 2.3.1 的逐分支移植，``dot: true``）求值，
  ``!`` 取反、``{}``、``[]``、``()``/扩展 glob、开头的 ``/`` 与 ``./`` 都按真实引擎处理，
  不再以“不支持的语法”拒绝；
* 一个输入只有在 ``added``/``copied``/``deleted``/``modified``/``renamed``/``unmerged`` 六种
  变更状态下都命中过滤才算覆盖——只对部分状态生效的条目会漏跑其余变更。

用法::

    python3 scripts/ci/verify_ci_path_filters.py [--repo DIR] [--workflow PATH] [--filter rust] [--verbose]
"""
from __future__ import annotations

import argparse
import bisect
import re
import subprocess
import sys
import tomllib
from collections.abc import Iterable
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath

sys.path.insert(0, str(Path(__file__).resolve().parent))
import picomatch_compat  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_WORKFLOW = ".github/workflows/ci.yml"
DEFAULT_FILTER = "rust"
RUST_ROOT = "rust"

# dorny/paths-filter 的 ChangeStatus（src/file.ts）。
CHANGE_STATUSES = ("added", "copied", "deleted", "modified", "renamed", "unmerged")
PREDICATE_QUANTIFIERS = ("some", "every", "some-with-excludes")
PATHS_FILTER_ACTION = "dorny/paths-filter"

# Cargo 清单中只影响打包（cargo package / publish）的键，不参与编译与测试。
PACKAGING_ONLY_KEYS = frozenset({"readme", "license-file", "include", "exclude"})
# Cargo 分层配置与 rustup 工具链覆盖文件，从清单目录向上逐级查找。
ANCESTOR_CONFIG_FILES = (
    ".cargo/config.toml",
    ".cargo/config",
    "rust-toolchain.toml",
    "rust-toolchain",
)
# rust/ 内参与构建的文件（除被字面量引用的资源外）。
INTERNAL_BUILD_NAMES = frozenset({"Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml"})

_STRING_LITERAL = re.compile(r'(?<![A-Za-z0-9_#])"((?:[^"\\\n]|\\.)*)"')
# include_str!/include_bytes!/#[path] 的实参总是相对所在源文件目录解析，可以不含 ``/``
# （如 ``include_str!("prelude.js")``）；含 ``/`` 时也不能按仓库根解析。
_FILE_RELATIVE_LITERAL = re.compile(
    r'(?:\binclude_(?:str|bytes)!\s*\(\s*|#\s*\[\s*path\s*=\s*)"((?:[^"\\\n]|\\.)*)"'
)


class FilterError(ValueError):
    """工作流过滤配置缺失、无法解析，或 paths-filter 本身也会拒绝。"""


@dataclass(frozen=True)
class ExternalInput:
    path: str  # 仓库相对 POSIX 路径（受跟踪文件）
    origin: str  # 引用位置，如 rust/cadpeek_rs/tests/x.rs:12


@dataclass(frozen=True)
class Uncovered:
    path: str
    origin: str
    statuses: tuple[str, ...]  # 未命中的变更状态


@dataclass
class Report:
    inputs: list[ExternalInput] = field(default_factory=list)  # rust/ 外
    internal_inputs: list[ExternalInput] = field(default_factory=list)  # rust/ 内
    packaging_only: list[tuple[str, str]] = field(default_factory=list)
    uncovered: list[Uncovered] = field(default_factory=list)


# ------------------------------------------------------------- 过滤 YAML 解析
#
# 只依赖标准库：按 js-yaml（YAML 1.2 core schema）解析 paths-filter 的过滤文档。支持块
# 映射/块序列（含与父键同缩进的序列）、流式序列、单/双引号与普通标量、锚点与别名、注释。
# 块标量、流式映射、标签、多文档等过滤文档用不到的构造按错误处理（失败关闭）。


@dataclass(frozen=True)
class _NonString:
    """YAML 1.2 core schema 下解析为 null/bool/int/float 的普通标量。"""

    token: str

    def __repr__(self) -> str:
        return self.token or "null"


class _Alias:
    __slots__ = ("name",)

    def __init__(self, name: str):
        self.name = name


_NULL_RE = re.compile(r"(?:~|null|Null|NULL)?\Z")
_BOOL_RE = re.compile(r"(?:true|True|TRUE|false|False|FALSE)\Z")
_INT_RE = re.compile(r"(?:[-+]?[0-9][0-9_]*|0o[0-7_]+|0x[0-9a-fA-F_]+|0b[01_]+)\Z")
_FLOAT_RE = re.compile(r"(?:[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))\Z")


def _strip_comment(text: str) -> str:
    """去掉引号外、前面是空白（或行首）的 ``#`` 注释。"""
    quote = ""
    i = 0
    while i < len(text):
        c = text[i]
        if quote:
            if quote == "'" and c == "'":
                if i + 1 < len(text) and text[i + 1] == "'":
                    i += 2
                    continue
                quote = ""
            elif quote == '"' and c == "\\":
                i += 2
                continue
            elif quote == '"' and c == '"':
                quote = ""
        elif c in "'\"" and (i == 0 or text[i - 1] in " \t[,:-"):
            quote = c
        elif c == "#" and (i == 0 or text[i - 1] in " \t"):
            return text[:i].rstrip()
        i += 1
    return text.rstrip()


def _scalar(token: str, where: str):
    """YAML 1.2 core schema 标量；返回 str 或非字符串值（null/bool/int/float）。"""
    token = token.strip()
    if token.startswith("'"):
        if len(token) < 2 or not token.endswith("'"):
            raise FilterError(f"unterminated single-quoted scalar at {where}")
        return token[1:-1].replace("''", "'")
    if token.startswith('"'):
        if len(token) < 2 or not token.endswith('"'):
            raise FilterError(f"unterminated double-quoted scalar at {where}")
        body = token[1:-1]
        try:
            return body.encode("latin-1", "backslashreplace").decode("unicode_escape")
        except UnicodeDecodeError as exc:
            raise FilterError(f"bad escape in double-quoted scalar at {where}") from exc
    if token[:1] in ("|", ">", "{", "[", "!", "%", "@", "`", "&", "*") or token.startswith("<<"):
        raise FilterError(f"unsupported YAML construct {token!r} at {where}")
    if _NULL_RE.match(token) or _BOOL_RE.match(token) or _INT_RE.match(token) or _FLOAT_RE.match(token):
        return _NonString(token)  # js-yaml 解析为 null/bool/number；paths-filter 会拒绝这样的条目
    return token


class _Flow:
    """流式集合（``[...]``/``{...}``，可嵌套）的递归下降解析。"""

    def __init__(self, text: str, where: str):
        self.s, self.i, self.where = text, 0, where

    def error(self, msg: str) -> FilterError:
        return FilterError(f"{msg} in flow collection at {self.where}")

    def ws(self) -> None:
        while self.i < len(self.s) and self.s[self.i] in " \t":
            self.i += 1

    def node(self):
        self.ws()
        if self.i >= len(self.s):
            raise self.error("unexpected end")
        c = self.s[self.i]
        if c == "[":
            return self.seq()
        if c == "{":
            return self.mapping()
        return self.scalar_token(stop=",]}")

    def scalar_token(self, stop: str) -> object:
        start = self.i
        if self.s[self.i] in "'\"":
            q = self.s[self.i]
            self.i += 1
            while self.i < len(self.s):
                if self.s[self.i] == "\\" and q == '"':
                    self.i += 2
                    continue
                if self.s[self.i] == q:
                    if q == "'" and self.s[self.i + 1 : self.i + 2] == "'":
                        self.i += 2
                        continue
                    break
                self.i += 1
            else:
                raise self.error("unterminated quoted scalar")
            self.i += 1
        else:
            while self.i < len(self.s) and self.s[self.i] not in stop:
                if self.s[self.i] == ":" and self.s[self.i + 1 : self.i + 2] in (" ", "") and "}" in stop:
                    break
                self.i += 1
        token = self.s[start : self.i].strip()
        if token.startswith("*"):
            return _Alias(token[1:].strip())
        return _scalar(token, self.where)

    def seq(self) -> list:
        self.i += 1
        out: list = []
        while True:
            self.ws()
            if self.i < len(self.s) and self.s[self.i] == "]":
                self.i += 1
                return out
            out.append(self.node())
            self.ws()
            if self.i < len(self.s) and self.s[self.i] == ",":
                self.i += 1
                continue
            if self.i < len(self.s) and self.s[self.i] == "]":
                continue
            raise self.error("expected ',' or ']'")

    def mapping(self) -> dict:
        self.i += 1
        out: dict = {}
        while True:
            self.ws()
            if self.i < len(self.s) and self.s[self.i] == "}":
                self.i += 1
                return out
            key = self.scalar_token(stop=":,}")
            key = key.token if isinstance(key, _NonString) else key
            if isinstance(key, _Alias) or not isinstance(key, str):
                raise self.error("unsupported mapping key")
            self.ws()
            value: object = _NonString("")
            if self.i < len(self.s) and self.s[self.i] == ":":
                self.i += 1
                self.ws()
                if self.i < len(self.s) and self.s[self.i] not in ",}":
                    value = self.node()
            if key in out:
                raise self.error(f"duplicated mapping key {key!r}")
            out[key] = value
            self.ws()
            if self.i < len(self.s) and self.s[self.i] == ",":
                self.i += 1
                continue
            if self.i < len(self.s) and self.s[self.i] == "}":
                continue
            raise self.error("expected ',' or '}'")


def _flow(token: str, where: str):
    parser = _Flow(token.strip(), where)
    value = parser.node()
    parser.ws()
    if parser.i != len(parser.s):
        raise parser.error("trailing characters")
    return value


def _value_token(token: str, where: str):
    if token.startswith("*"):
        return _Alias(token[1:].strip())
    if token.startswith(("[", "{")):
        return _flow(token, where)
    return _scalar(token, where)


_KEY_RE = re.compile(r"""(?P<key>'(?:[^']|'')*'|"(?:[^"\\]|\\.)*"|[^\s'"#\-?:,\[\]{}&*!|>%@`][^#]*?|-[^\s][^#]*?)\s*:(?:\s+(?P<rest>.*))?\Z""")


def load_filter_yaml(text: str) -> dict:
    """把过滤文档解析成 ``{名字: 值}``；锚点/别名已展开。"""
    lines: list[tuple[int, int, str]] = []  # (行号, 缩进, 内容)
    for lineno, raw in enumerate(text.splitlines(), 1):
        if "\t" in raw[: len(raw) - len(raw.lstrip())]:
            raise FilterError(f"tab indentation is not allowed in YAML (line {lineno})")
        body = _strip_comment(raw)
        if not body.strip():
            continue
        if body.strip() in ("---", "..."):
            raise FilterError(f"multi-document YAML is not supported (line {lineno})")
        lines.append((lineno, len(body) - len(body.lstrip()), body.strip()))
    anchors: dict[str, object] = {}
    pos = 0

    def take_anchor(rest: str) -> tuple[str | None, str]:
        if rest.startswith("&"):
            name, _, tail = rest[1:].partition(" ")
            if not name:
                raise FilterError("empty anchor name")
            return name, tail.strip()
        return None, rest

    def parse_node(indent: int, where: str):
        """解析从 ``pos`` 开始、缩进不小于 ``indent`` 的块节点。"""
        nonlocal pos
        if pos >= len(lines) or lines[pos][1] < indent:
            return None
        _, ind, body = lines[pos]
        if body == "-" or body.startswith("- "):
            return parse_seq(ind)
        return parse_map(ind)

    def parse_seq(indent: int) -> list:
        nonlocal pos
        out: list = []
        while pos < len(lines):
            lineno, ind, body = lines[pos]
            if ind < indent:
                break
            if ind > indent:
                raise FilterError(f"unexpected indentation (line {lineno})")
            if not (body == "-" or body.startswith("- ")):
                break
            rest = body[1:].strip()
            pos += 1
            anchor, rest = take_anchor(rest)
            where = f"line {lineno}"
            if not rest:
                value = parse_node(indent + 1, where)
            elif rest == "-" or rest.startswith("- "):
                # ``- - a``：内联嵌套序列，把剩余部分当作更深缩进的一行重放。
                pos -= 1
                lines[pos] = (lineno, ind + 2, rest)
                value = parse_seq(ind + 2)
            elif _KEY_RE.match(rest) and not rest.startswith(("*", "[")):
                # ``- key: value``：映射条目，后续同列的键属于同一映射。
                pos -= 1
                lines[pos] = (lineno, ind + 2, rest)
                value = parse_map(ind + 2)
            else:
                value = _value_token(rest, where)
            if anchor:
                anchors[anchor] = value
            out.append(value)
        return out

    def parse_map(indent: int) -> dict:
        nonlocal pos
        out: dict = {}
        while pos < len(lines):
            lineno, ind, body = lines[pos]
            if ind < indent:
                break
            if ind > indent:
                raise FilterError(f"unexpected indentation (line {lineno})")
            m = _KEY_RE.match(body)
            if not m or body.startswith("- "):
                if body == "-" or body.startswith("- "):
                    break
                raise FilterError(f"cannot parse filter YAML line {lineno}: {body!r}")
            key_token = m.group("key").strip()
            key = _scalar(key_token, f"line {lineno}")
            if isinstance(key, _NonString):
                key = key.token  # JS 对象键总是字符串
            if key in out:
                raise FilterError(f"duplicated mapping key {key!r} (line {lineno})")
            rest = (m.group("rest") or "").strip()
            pos += 1
            anchor, rest = take_anchor(rest)
            where = f"line {lineno}"
            if rest:
                value = _value_token(rest, where)
            else:
                # 值是下一行起的块节点；块序列可以与键同缩进。
                if pos < len(lines) and lines[pos][1] == indent and (
                    lines[pos][2] == "-" or lines[pos][2].startswith("- ")
                ):
                    value = parse_seq(indent)
                else:
                    value = parse_node(indent + 1, where)
            if anchor:
                anchors[anchor] = value
            out[key] = value
        return out

    if not lines:
        raise FilterError("filter YAML is empty")
    root = parse_node(0, "line 1")
    if pos != len(lines):
        raise FilterError(f"cannot parse filter YAML line {lines[pos][0]}: {lines[pos][2]!r}")
    if isinstance(root, list):
        root = {str(i): v for i, v in enumerate(root)}  # JS：数组也是 object，Object.entries 给出下标键
    if not isinstance(root, dict):
        raise FilterError("Invalid filter YAML format: Root element is not an object")

    def resolve(node, depth: int = 0):
        if depth > 64:
            raise FilterError("alias nesting too deep")
        if isinstance(node, _Alias):
            if node.name not in anchors:
                raise FilterError(f"unknown alias *{node.name}")
            return resolve(anchors[node.name], depth + 1)
        if isinstance(node, list):
            return [resolve(v, depth + 1) for v in node]
        if isinstance(node, dict):
            return {k: resolve(v, depth + 1) for k, v in node.items()}
        return node

    return resolve(root)


# ------------------------------------------------------------ 过滤求值（dorny）


@dataclass(frozen=True)
class FilterRule:
    """``createRuleItem``：一个条目（可含多个 glob，OR 关系）及其限定的变更状态。"""

    status: frozenset[str] | None
    matchers: tuple[picomatch_compat.Matcher, ...]

    def is_match(self, path: str) -> bool:
        return any(m(path) for m in self.matchers)

    def is_include(self, path: str) -> bool | None:
        inc = [m for m in self.matchers if not m.negated]
        return any(m(path) for m in inc) if inc else None

    def is_exclude(self, path: str) -> bool | None:
        exc = [m for m in self.matchers if m.negated]
        return any(not m(path) for m in exc) if exc else None

    def status_ok(self, status: str) -> bool:
        return self.status is None or status in self.status


@dataclass(frozen=True)
class PathFilter:
    name: str
    rules: tuple[FilterRule, ...]
    quantifier: str = "some"

    def matches(self, path: str, status: str) -> bool:
        """``Filter.isMatch``。"""
        if self.quantifier == "every":
            return all(r.status_ok(status) and r.is_match(path) for r in self.rules)
        if self.quantifier == "some-with-excludes":
            included = False
            for r in self.rules:
                if not r.status_ok(status):
                    continue
                if r.is_exclude(path):
                    return False
                if not included and r.is_include(path):
                    included = True
            return included
        return any(r.status_ok(status) and r.is_match(path) for r in self.rules)

    def missing_statuses(self, path: str) -> tuple[str, ...]:
        return tuple(s for s in CHANGE_STATUSES if not self.matches(path, s))

    def covers(self, path: str) -> bool:
        return not self.missing_statuses(path)


def _compile(pattern, where: str) -> picomatch_compat.Matcher:
    if not isinstance(pattern, str):
        raise FilterError(f"Invalid filter YAML format: pattern must be a string, got {pattern!r} in {where}")
    try:
        return picomatch_compat.compile_glob(pattern)
    except picomatch_compat.PicomatchError as exc:
        raise FilterError(f"cannot evaluate glob {pattern!r} in {where}: {exc}") from exc


def _rules_from_item(item, where: str) -> list[FilterRule]:
    """``parseFilterItemYaml``。"""
    if isinstance(item, list):
        return [r for i in item for r in _rules_from_item(i, where)]
    if isinstance(item, str):
        return [FilterRule(None, (_compile(item, where),))]
    if isinstance(item, dict):
        rules = []
        for key, pattern in item.items():
            if not isinstance(key, str) or not isinstance(pattern, (str, list)):
                raise FilterError(
                    f"Invalid filter YAML format: Expected [key:string]= pattern:string | string[], "
                    f"but [{key!r}]= {pattern!r} found in {where}"
                )
            status = frozenset(s.strip().lower() for s in key.split("|") if s.strip())
            patterns = pattern if isinstance(pattern, list) else [pattern]
            rules.append(FilterRule(status, tuple(_compile(p, where) for p in patterns)))
        return rules
    raise FilterError(f"Invalid filter YAML format: Unexpected element type {type(item).__name__!r} in {where}")


def build_filters(filters_yaml: str, quantifier: str = "some") -> dict[str, PathFilter]:
    if quantifier not in PREDICATE_QUANTIFIERS:
        raise FilterError(
            f"Input parameter 'predicate-quantifier' is set to invalid value '{quantifier}'. "
            f"Valid values: {', '.join(PREDICATE_QUANTIFIERS)}"
        )
    doc = load_filter_yaml(filters_yaml)
    return {
        name: PathFilter(name, tuple(_rules_from_item(item, f"filter {name!r}")), quantifier)
        for name, item in doc.items()
    }


# ----------------------------------------------------------- 工作流中的步骤


@dataclass(frozen=True)
class PathsFilterStep:
    line: int  # uses: 所在行号（1 起）
    filters: str  # 过滤 YAML 文本，或配置文件路径
    quantifier: str


def _unquote(value: str, where: str) -> str:
    value = _strip_comment(value).strip()
    if value[:1] in "'\"":
        s = _scalar(value, where)
        if not isinstance(s, str):
            raise FilterError(f"expected a string at {where}")
        return s
    return value


def _block_scalar(lines: list[str], start: int, key_indent: int, header: str, where: str) -> tuple[str, int]:
    """读取 ``key: |``/``|-``/``|+``/``>`` 块标量；返回 (文本, 下一行下标)。"""
    m = re.fullmatch(r"([|>])([1-9])?([-+])?|([|>])([-+])([1-9])", header)
    if not m:
        raise FilterError(f"unsupported block scalar header {header!r} at {where}")
    style = m.group(1) or m.group(4)
    explicit = m.group(2) or m.group(6)
    chomp = m.group(3) or m.group(5) or ""
    body: list[str] = []
    i = start
    indent = key_indent + int(explicit) if explicit else None
    while i < len(lines):
        raw = lines[i]
        if raw.strip():
            ind = len(raw) - len(raw.lstrip(" "))
            if ind <= key_indent:
                break
            if indent is None:
                indent = ind
            if ind < indent:
                raise FilterError(f"bad indentation in block scalar at line {i + 1}")
            body.append(raw[indent:])
        else:
            body.append("")
        i += 1
    if style == ">":
        raise FilterError(f"folded block scalar '>' is not supported for filters at {where}")
    while body and not body[-1]:
        body.pop()
    text = "\n".join(body)
    if chomp != "-":
        text += "\n"
    return text, i


def find_paths_filter_steps(workflow_text: str) -> list[PathsFilterStep]:
    lines = workflow_text.splitlines()
    uses_re = re.compile(
        rf"""^(?P<ind>\s*)(?P<dash>-\s+)?uses:\s*['"]?{re.escape(PATHS_FILTER_ACTION)}@[^\s'"#]+['"]?\s*(?:#.*)?$"""
    )
    steps: list[PathsFilterStep] = []
    for i, line in enumerate(lines):
        m = uses_re.match(line)
        if not m:
            continue
        key_indent = len(m.group("ind")) + (len(m.group("dash")) if m.group("dash") else 0)
        # 找到该步骤（序列项）的起始行。
        start = i
        if not m.group("dash"):
            j = i - 1
            while j >= 0:
                lj = lines[j]
                if lj.strip() and not lj.lstrip().startswith("#"):
                    dm = re.match(r"^(\s*)-\s+", lj)
                    ind = len(lj) - len(lj.lstrip())
                    if dm and len(dm.group(0)) == key_indent:
                        start = j
                        break
                    if ind < key_indent:
                        raise FilterError(f"cannot locate the step owning 'uses:' at line {i + 1}")
                j -= 1
        # 步骤内各行：直到出现缩进小于 key_indent 的非空行。
        end = start + 1
        while end < len(lines):
            le = lines[end]
            if le.strip() and not le.lstrip().startswith("#") and len(le) - len(le.lstrip()) < key_indent:
                break
            end += 1
        step_lines = lines[start:end]
        step_lines[0] = " " * key_indent + step_lines[0][key_indent:]
        with_idx = next(
            (k for k, s in enumerate(step_lines) if re.match(rf"^ {{{key_indent}}}with:\s*(?:#.*)?$", s)),
            None,
        )
        if with_idx is None:
            raise FilterError(f"paths-filter step at line {i + 1} has no 'with:' block")
        filters: str | None = None
        quantifier = "some"
        k = with_idx + 1
        child_indent: int | None = None
        while k < len(step_lines):
            s = step_lines[k]
            if not s.strip() or s.lstrip().startswith("#"):
                k += 1
                continue
            ind = len(s) - len(s.lstrip())
            if ind <= key_indent:
                break
            if child_indent is None:
                child_indent = ind
            if ind != child_indent:
                k += 1
                continue
            km = re.match(r"^\s*([A-Za-z0-9_-]+):\s*(.*)$", s)
            if not km:
                raise FilterError(f"cannot parse 'with:' entry at line {start + k + 1}: {s.strip()!r}")
            key, value = km.group(1), _strip_comment(km.group(2)).strip()
            where = f"line {start + k + 1}"
            if key == "filters":
                if value[:1] in ("|", ">"):
                    filters, k = _block_scalar(step_lines, k + 1, child_indent, value, where)
                    continue
                if not value:
                    raise FilterError(f"empty 'filters' input at {where}")
                filters = _unquote(value, where)
            elif key == "predicate-quantifier":
                quantifier = _unquote(value, where) or "some"
            k += 1
        if filters is None:
            raise FilterError(f"paths-filter step at line {i + 1} has no 'filters' input")
        if "${{" in filters or "${{" in quantifier:
            raise FilterError(f"paths-filter step at line {i + 1} uses a GitHub expression; cannot evaluate statically")
        steps.append(PathsFilterStep(i + 1, filters, quantifier))
    return steps


def _is_path_input(text: str) -> bool:
    """``isPathInput``：不含换行与 ``:`` 的 ``filters`` 是配置文件路径。"""
    return not ("\n" in text or ":" in text)


def load_path_filter(workflow_text: str, filter_name: str, repo: Path | None = None) -> PathFilter:
    """在工作流中找到定义 ``filter_name`` 的 paths-filter 步骤并编译该过滤。"""
    found: list[PathFilter] = []
    for step in find_paths_filter_steps(workflow_text):
        text = step.filters
        if _is_path_input(text):
            if repo is None:
                raise FilterError(f"filters input {text!r} is a config file path; repository root required")
            cfg = repo / text
            if not cfg.is_file():
                raise FilterError(f"Configuration file '{text}' not found")
            text = cfg.read_text(encoding="utf-8")
        filters = build_filters(text, step.quantifier)
        if filter_name in filters:
            found.append(filters[filter_name])
    if not found:
        raise FilterError(f"path filter {filter_name!r} not found in workflow")
    if len(found) > 1:
        raise FilterError(f"path filter {filter_name!r} is defined by more than one paths-filter step")
    return found[0]


def parse_path_filters(workflow_text: str, repo: Path | None = None) -> dict[str, PathFilter]:
    """工作流中全部 paths-filter 步骤定义的过滤（重名时报错）。"""
    result: dict[str, PathFilter] = {}
    for step in find_paths_filter_steps(workflow_text):
        text = step.filters
        if _is_path_input(text):
            if repo is None:
                raise FilterError(f"filters input {text!r} is a config file path; repository root required")
            text = (repo / text).read_text(encoding="utf-8")
        for name, pf in build_filters(text, step.quantifier).items():
            if name in result:
                raise FilterError(f"path filter {name!r} is defined by more than one paths-filter step")
            result[name] = pf
    if not result:
        raise FilterError(f"no {PATHS_FILTER_ACTION} step found in workflow")
    return result


# --------------------------------------------------------------------- repository


def git_tracked_files(repo: Path) -> list[str]:
    out = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z"],
        check=True,
        capture_output=True,
    ).stdout
    return [p.decode("utf-8") for p in out.split(b"\0") if p]


class TrackedTree:
    def __init__(self, files: Iterable[str]):
        self.files = sorted(set(files))
        self._file_set = set(self.files)

    def resolve(self, rel: str) -> list[str]:
        """受跟踪文件 ``rel`` 本身，或目录 ``rel`` 下的全部受跟踪文件。"""
        if rel in ("", "."):
            return []  # 仓库根是拼接基准，不是输入（其余祖先目录由调用方按引用位置排除）
        if rel in self._file_set:
            return [rel]
        prefix = rel.rstrip("/") + "/"
        lo = bisect.bisect_left(self.files, prefix)
        hi = lo
        while hi < len(self.files) and self.files[hi].startswith(prefix):
            hi += 1
        return self.files[lo:hi]


def normalize(base: PurePosixPath, rel: str) -> str | None:
    """仓库相对的词法规整；越出仓库根返回 ``None``。"""
    parts: list[str] = []
    for part in (base / rel).parts:
        if part in ("", "."):
            continue
        if part == "..":
            if not parts:
                return None
            parts.pop()
        else:
            parts.append(part)
    return "/".join(parts)


def is_under(path: str, root: str) -> bool:
    return path == root or path.startswith(root + "/")


def manifest_dir_for(rel_file: str, manifests: set[str]) -> PurePosixPath | None:
    d = PurePosixPath(rel_file).parent
    while True:
        if str(d / "Cargo.toml") in manifests or (str(d) == "." and "Cargo.toml" in manifests):
            return d
        if str(d) in (".", ""):
            return None
        d = d.parent


def _strip_format_tail(lit: str) -> str:
    """``format!`` 字面量截到第一个占位符所在目录。"""
    if "{" not in lit:
        return lit
    head = lit.split("{", 1)[0]
    return head.rsplit("/", 1)[0] if "/" in head else ""


def scan_rust_literals(rel_file: str, text: str, manifest_dir: PurePosixPath | None) -> list[str]:
    candidates: list[str] = []
    file_dir = PurePosixPath(rel_file).parent
    for m in _FILE_RELATIVE_LITERAL.finditer(text):
        lit = m.group(1).replace("\\\\", "\\")
        if lit and "\\" not in lit and not lit.startswith("/"):
            resolved = normalize(file_dir, lit)
            if resolved is not None:
                candidates.append(resolved)
    for m in _STRING_LITERAL.finditer(text):
        lit = _strip_format_tail(m.group(1).replace("\\\\", "\\"))
        if not lit or "\\" in lit or "://" in lit:
            continue
        if lit.startswith("../"):
            bases = [file_dir] + ([manifest_dir] if manifest_dir is not None else [])
            for base in bases:
                resolved = normalize(base, lit)
                if resolved is not None:
                    candidates.append(resolved)
        elif "/" in lit and not lit.startswith("/"):
            resolved = normalize(PurePosixPath("."), lit)
            if resolved is not None:
                candidates.append(resolved)
    return candidates


def _walk_manifest(node, key_path: tuple[str, ...]):
    if isinstance(node, dict):
        for k, v in node.items():
            yield from _walk_manifest(v, key_path + (k,))
    elif isinstance(node, list):
        for v in node:
            yield from _walk_manifest(v, key_path)
    else:
        yield key_path, node


def scan_manifest(rel_manifest: str, text: str) -> tuple[list[str], list[tuple[str, str]]]:
    """返回 (参与编译的路径, [(仅打包键, 路径)])，路径均相对仓库根。"""
    data = tomllib.loads(text)
    base = PurePosixPath(rel_manifest).parent
    build_paths: list[str] = []
    packaging: list[tuple[str, str]] = []
    for key_path, value in _walk_manifest(data, ()):
        if not isinstance(value, str) or not key_path:
            continue
        key = key_path[-1]
        is_build = (
            key == "path"
            or key_path == ("package", "build")
            or key_path in (("workspace", "members"), ("workspace", "default-members"))
        )
        is_packaging = key in PACKAGING_ONLY_KEYS and key_path[0] in ("package", "workspace")
        if not (is_build or is_packaging):
            continue
        resolved = normalize(base, value)
        if resolved is None:
            continue
        if is_build:
            build_paths.append(resolved)
        else:
            packaging.append((key, resolved))
    return build_paths, packaging


def ancestor_configs(manifest_dirs: Iterable[PurePosixPath]) -> list[str]:
    seen: list[str] = []
    for d in manifest_dirs:
        cur = d
        while True:
            for name in ANCESTOR_CONFIG_FILES:
                p = normalize(cur, name)
                if p is not None and p not in seen:
                    seen.append(p)
            if str(cur) in (".", ""):
                break
            cur = cur.parent
    return seen


def _is_internal_build_file(rel: str) -> bool:
    name = PurePosixPath(rel).name
    return name in INTERNAL_BUILD_NAMES or rel.endswith((".rs", "/.cargo/config.toml", "/.cargo/config"))


# --------------------------------------------------------------------------- gate


def collect_external_inputs(
    tracked: TrackedTree,
    read_text,
    rust_root: str = RUST_ROOT,
) -> Report:
    """推导 Rust 构建/测试读取的受跟踪文件：``inputs``（rust/ 外）与 ``internal_inputs``（rust/ 内）。"""
    report = Report()
    manifests = {f for f in tracked.files if is_under(f, rust_root) and f.endswith("Cargo.toml")}
    seen: set[str] = set()

    def add(candidate: str, origin: str, referrer: str | None = None) -> None:
        if referrer is not None and is_under(referrer, candidate) and candidate != referrer:
            return  # 引用文件的祖先目录（如 ``"../.."``）是路径拼接基准，不是输入
        for f in tracked.resolve(candidate):
            if f in seen:
                continue
            seen.add(f)
            target = report.internal_inputs if is_under(f, rust_root) else report.inputs
            target.append(ExternalInput(f, origin))

    for rel in tracked.files:
        if is_under(rel, rust_root) and _is_internal_build_file(rel):
            add(rel, "rust build file")

    for rel in tracked.files:
        if not is_under(rel, rust_root) or not rel.endswith(".rs"):
            continue
        text = read_text(rel)
        mdir = manifest_dir_for(rel, manifests)
        for lineno, line in enumerate(text.splitlines(), 1):
            if '"' not in line or ("/" not in line and "include_" not in line and "path" not in line):
                continue
            for cand in scan_rust_literals(rel, line, mdir):
                add(cand, f"{rel}:{lineno}", referrer=rel)

    manifest_dirs = []
    for rel in sorted(manifests):
        manifest_dirs.append(PurePosixPath(rel).parent)
        build_paths, packaging = scan_manifest(rel, read_text(rel))
        for cand in build_paths:
            add(cand, rel, referrer=rel)
        for key, cand in packaging:
            if not is_under(cand, rust_root):
                report.packaging_only.append((key, cand))

    for cand in ancestor_configs(manifest_dirs):
        add(cand, "cargo/rustup ancestor config")
    return report


def uncovered_inputs(inputs: Iterable[ExternalInput], path_filter: PathFilter) -> list[Uncovered]:
    out = []
    for i in inputs:
        missing = path_filter.missing_statuses(i.path)
        if missing:
            out.append(Uncovered(i.path, i.origin, missing))
    return out


def collect_repo_inputs(repo: Path, tracked_files: list[str] | None = None) -> Report:
    tracked = TrackedTree(tracked_files if tracked_files is not None else git_tracked_files(repo))
    return collect_external_inputs(
        tracked, lambda rel: (repo / rel).read_text(encoding="utf-8", errors="replace")
    )


def verify(repo: Path, workflow: str, filter_name: str, tracked_files: list[str] | None = None) -> Report:
    # 先编译过滤，配置错误不必扫描源码。
    path_filter = load_path_filter((repo / workflow).read_text(encoding="utf-8"), filter_name, repo)
    report = collect_repo_inputs(repo, tracked_files)
    report.uncovered = uncovered_inputs(report.internal_inputs + report.inputs, path_filter)
    return report


def _fmt_statuses(statuses: tuple[str, ...]) -> str:
    return "all changes" if statuses == CHANGE_STATUSES else "status " + "|".join(statuses)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", type=Path, default=REPO_ROOT)
    ap.add_argument("--workflow", default=DEFAULT_WORKFLOW)
    ap.add_argument("--filter", default=DEFAULT_FILTER)
    ap.add_argument("--verbose", action="store_true")
    args = ap.parse_args(argv)
    try:
        report = verify(args.repo.resolve(), args.workflow, args.filter)
    except (FilterError, OSError, UnicodeDecodeError, subprocess.CalledProcessError, tomllib.TOMLDecodeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2
    if args.verbose:
        for item in report.inputs:
            print(f"input  {item.path}  <- {item.origin}")
        for key, path in report.packaging_only:
            print(f"packaging-only  {key} = {path}")
    if report.uncovered:
        print(
            f"ERROR: {len(report.uncovered)} Rust input(s) not covered by "
            f"the '{args.filter}' path filter in {args.workflow}:",
            file=sys.stderr,
        )
        for item in report.uncovered:
            print(f"  {item.path}  <- {item.origin}  (misses {_fmt_statuses(item.statuses)})", file=sys.stderr)
        return 1
    print(
        f"OK: {len(report.inputs)} external and {len(report.internal_inputs)} internal Rust input file(s) "
        f"covered by the '{args.filter}' path filter for every change status; "
        f"{len(report.packaging_only)} packaging-only reference(s) ignored."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
