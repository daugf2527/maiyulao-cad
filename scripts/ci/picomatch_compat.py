#!/usr/bin/env python3
"""picomatch 2.3.1 匹配语义的 Python 移植（POSIX，选项固定为 ``{dot: true}``）。

``dorny/paths-filter@v4`` 以 ``picomatch(pattern, {dot: true}, true)`` 编译过滤 glob（其
``package-lock.json`` 锁定 picomatch 2.3.1）。门禁要判断“某个受跟踪文件会不会被过滤命中”，
就必须按同一引擎求值，否则 ``!``/``{}``/``[]``/``()``/扩展 glob、开头的 ``/`` 或 ``./`` 等
合法写法要么被误判、要么只能拒绝。本模块逐分支移植 picomatch 2.3.1 的
``lib/parse.js``（``parse`` 与 ``parse.fastpaths``）、``picomatch.makeRe``/``compileRe``/
``test`` 与 ``utils``，只保留 ``dot: true``、非 Windows 下可达的分支；输出的是与 picomatch
逐字相同的 JS 正则源码，再由 :func:`js_regex_to_python` 做语义等价的方言转换。

等价性由 ``tests/fixtures/ci_path_filters/picomatch_2.3.1_oracle.json``（真 picomatch 2.3.1
生成的模式 × 路径判定表）在 CI 中锁定；本机装有 picomatch 2.3.x 时测试还会做实时差分。
只依赖标准库。
"""
from __future__ import annotations

import re
import warnings
from dataclasses import dataclass, field

MAX_LENGTH = 1024 * 64

# ---------------------------------------------------------------- constants.js

DOT_LITERAL = "\\."
PLUS_LITERAL = "\\+"
SLASH_LITERAL = "\\/"
ONE_CHAR = "(?=.)"
QMARK = "[^/]"
END_ANCHOR = f"(?:{SLASH_LITERAL}|$)"
START_ANCHOR = f"(?:^|{SLASH_LITERAL})"
DOTS_SLASH = f"{DOT_LITERAL}{{1,2}}{END_ANCHOR}"
NO_DOT = f"(?!{DOT_LITERAL})"
NO_DOTS = f"(?!{START_ANCHOR}{DOTS_SLASH})"
NO_DOT_SLASH = f"(?!{DOT_LITERAL}{{0,1}}{END_ANCHOR})"
NO_DOTS_SLASH = f"(?!{DOTS_SLASH})"
STAR = f"{QMARK}*?"

POSIX_REGEX_SOURCE = {
    "alnum": "a-zA-Z0-9",
    "alpha": "a-zA-Z",
    "ascii": "\\x00-\\x7F",
    "blank": " \\t",
    "cntrl": "\\x00-\\x1F\\x7F",
    "digit": "0-9",
    "graph": "\\x21-\\x7E",
    "lower": "a-z",
    "print": "\\x20-\\x7E ",
    "punct": "\\-!\"#$%&'()\\*+,./:;<=>?@[\\]^_`{|}~",
    "space": " \\t\\r\\n\\v\\f",
    "upper": "A-Z",
    "word": "A-Za-z0-9_",
    "xdigit": "A-Fa-f0-9",
}

REGEX_NON_SPECIAL_CHARS = re.compile(r"^[^@!\[\].,$*+?^{}()|\\/]+")
REGEX_SPECIAL_CHARS = re.compile(r"[-*+?.^${}(|)\[\]]")
REGEX_SPECIAL_CHARS_GLOBAL = re.compile(r"([-*+?.^${}(|)\[\]])")
REGEX_SPECIAL_CHARS_BACKREF = re.compile(r"(\\?)((\W)(\3*))", re.ASCII)

REPLACEMENTS = {"***": "*", "**/**": "**", "**/**/**": "**"}

EXTGLOB_CHARS = {
    "!": {"type": "negate", "open": "(?:(?!(?:", "close": f")){STAR})"},
    "?": {"type": "qmark", "open": "(?:", "close": ")?"},
    "+": {"type": "plus", "open": "(?:", "close": ")+"},
    "*": {"type": "star", "open": "(?:", "close": ")*"},
    "@": {"type": "at", "open": "(?:", "close": ")"},
}

# 选项固定为 {dot: true}：nodot 为空串，qmarkNoDot 即 QMARK，star 即 STAR。
GLOBSTAR = f"(?:(?:(?!{START_ANCHOR}{DOTS_SLASH}).)*?)"


class PicomatchError(ValueError):
    """picomatch 本身会抛错的输入（空模式、超长模式）。"""


# -------------------------------------------------------------------- utils.js


def has_regex_chars(s: str) -> bool:
    return REGEX_SPECIAL_CHARS.search(s) is not None


def escape_regex(s: str) -> str:
    return REGEX_SPECIAL_CHARS_GLOBAL.sub(r"\\\1", s)


def escape_last(text: str, char: str, last_idx: int | None = None) -> str:
    idx = text.rfind(char) if last_idx is None else text.rfind(char, 0, last_idx + 1)
    if idx == -1:
        return text
    if idx > 0 and text[idx - 1] == "\\":
        return escape_last(text, char, idx - 1)
    return f"{text[:idx]}\\{text[idx:]}"


def _js_index(s: str, i: int) -> str:
    """JS ``str[i]``：越界返回 ``undefined``，这里用空串表示（调用处只做等值比较）。"""
    return s[i] if 0 <= i < len(s) else ""


# -------------------------------------------------------------------- parse.js


def _expand_range(args: list[str]) -> str:
    args.sort()  # JS Array.prototype.sort 默认按 UTF-16 码元字典序，与 str 排序一致（BMP 内）
    value = f"[{'-'.join(args)}]"
    if js_regex_to_python(value) is None:
        return "..".join(escape_regex(v) for v in args)
    return value


@dataclass(eq=False)
class _Tok:
    type: str
    value: str = ""
    output: str | None = None
    prev: _Tok | None = None
    star: bool = False
    posix: bool = False
    extglob: bool = False
    comma: bool = False
    dots: bool = False
    output_index: int = 0
    tokens_index: int = 0
    # extglob 栈元素
    open: str = ""
    close: str = ""
    inner: str = ""
    parens: int = 0
    conditions: int = 1


@dataclass
class ParseState:
    input: str
    output: str = ""
    negated: bool = False
    tokens: list = field(default_factory=list)


def parse(pattern: str, fastpaths: bool = True) -> ParseState:  # 逐分支对应 parse.js
    pattern = REPLACEMENTS.get(pattern, pattern)
    if len(pattern) > MAX_LENGTH:
        raise PicomatchError(f"Input length: {len(pattern)}, exceeds maximum allowed length: {MAX_LENGTH}")

    bos = _Tok(type="bos", value="", output="")
    tokens: list[_Tok] = [bos]
    st = {
        "index": -1,
        "start": 0,
        "consumed": "",
        "output": "",
        "backtrack": False,
        "negated": False,
        "brackets": 0,
        "braces": 0,
        "parens": 0,
        "quotes": 0,
        "globstar": False,
    }

    inp = pattern.removeprefix("./")
    n = len(inp)

    extglobs: list[_Tok] = []
    braces: list[_Tok] = []
    stack: list[str] = []
    prev = bos

    def eos() -> bool:
        return st["index"] == n - 1

    def peek(k: int = 1) -> str:
        return _js_index(inp, st["index"] + k)

    def advance() -> str:
        st["index"] += 1
        return _js_index(inp, st["index"])

    def remaining() -> str:
        return inp[st["index"] + 1 :]

    def consume(value: str = "", num: int = 0) -> None:
        st["consumed"] += value
        st["index"] += num

    def append(tok: _Tok) -> None:
        st["output"] += tok.output if tok.output is not None else tok.value
        consume(tok.value)

    def negate() -> bool:
        count = 1
        while peek() == "!" and (peek(2) != "(" or peek(3) == "?"):
            advance()
            st["start"] += 1
            count += 1
        if count % 2 == 0:
            return False
        st["negated"] = True
        st["start"] += 1
        return True

    def increment(kind: str) -> None:
        st[kind] += 1
        stack.append(kind)

    def decrement(kind: str) -> None:
        st[kind] -= 1
        if stack:
            stack.pop()

    def push(tok: _Tok) -> None:
        nonlocal prev
        if prev.type == "globstar":
            is_brace = st["braces"] > 0 and tok.type in ("comma", "brace")
            is_extglob = tok.extglob or (bool(extglobs) and tok.type in ("pipe", "paren"))
            if tok.type not in ("slash", "paren") and not is_brace and not is_extglob:
                st["output"] = st["output"][: len(st["output"]) - len(prev.output or "")]
                prev.type = "star"
                prev.value = "*"
                prev.output = STAR
                st["output"] += prev.output
        if extglobs and tok.type != "paren":
            extglobs[-1].inner += tok.value
        if tok.value or tok.output:
            append(tok)
        if prev is not None and prev.type == "text" and tok.type == "text":
            prev.value += tok.value
            prev.output = (prev.output or "") + tok.value
            return
        tok.prev = prev
        tokens.append(tok)
        prev = tok

    def extglob_open(kind: str, value: str) -> None:
        spec = EXTGLOB_CHARS[value]
        token = _Tok(type=spec["type"], open=spec["open"], close=spec["close"], conditions=1, inner="")
        token.prev = prev
        token.parens = st["parens"]
        token.output = st["output"]
        output = token.open
        increment("parens")
        push(_Tok(type=kind, value=value, output="" if st["output"] else ONE_CHAR))
        push(_Tok(type="paren", extglob=True, value=advance(), output=output))
        extglobs.append(token)

    def extglob_close(token: _Tok) -> None:
        output = token.close
        if token.type == "negate":
            extglob_star = STAR
            if token.inner and len(token.inner) > 1 and "/" in token.inner:
                extglob_star = GLOBSTAR
            if extglob_star != STAR or eos() or re.fullmatch(r"\)+", remaining()):
                output = token.close = f")$)){extglob_star}"
            rest = remaining()
            if "*" in token.inner and rest and re.fullmatch(r"\.[^\\/.]+", rest):
                expression = parse(rest, fastpaths=False).output
                output = token.close = f"){expression}){extglob_star})"
        push(_Tok(type="paren", extglob=True, value=value, output=output))
        decrement("parens")

    # ------------------------------------------------------------- fast paths
    if fastpaths and not re.search(r'(^[*!]|[/()\[\]{}"])', inp):
        backslashes = False

        def repl(m: re.Match) -> str:
            nonlocal backslashes
            esc, chars, first, rest = m.group(1), m.group(2), m.group(3), m.group(4)
            index = m.start()
            if first == "\\":
                backslashes = True
                return m.group(0)
            if first == "?":
                if esc:
                    return esc + first + (QMARK * len(rest) if rest else "")
                if index == 0:
                    return QMARK + (QMARK * len(rest) if rest else "")
                return QMARK * len(chars)
            if first == ".":
                return DOT_LITERAL * len(chars)
            if first == "*":
                if esc:
                    return esc + first + (STAR if rest else "")
                return STAR
            return m.group(0) if esc else f"\\{m.group(0)}"

        output = REGEX_SPECIAL_CHARS_BACKREF.sub(repl, inp)
        if backslashes:
            output = re.sub(r"\\+", lambda m: "\\\\" if len(m.group(0)) % 2 == 0 else "\\", output)
        # parse.js 的快速路径返回的是已经 wrapOutput 过的源码，makeRe 会再包一层。
        return ParseState(input=pattern, output=f"^(?:{output})$", negated=False)

    # --------------------------------------------------------------- tokenize
    while not eos():
        value = advance()

        if value == "\u0000":
            continue

        # Escaped characters
        if value == "\\":
            nxt = peek()
            if nxt == "/":
                continue
            if nxt in (".", ";"):
                continue
            if not nxt:
                value += "\\"
                push(_Tok(type="text", value=value))
                continue
            match = re.match(r"\\+", remaining())
            slashes = 0
            if match and len(match.group(0)) > 2:
                slashes = len(match.group(0))
                st["index"] += slashes
                if slashes % 2 != 0:
                    value += "\\"
            value += advance()
            if st["brackets"] == 0:
                push(_Tok(type="text", value=value))
                continue

        # Inside a regex character class
        if st["brackets"] > 0 and (value != "]" or prev.value == "[" or prev.value == "[^"):
            if value == ":":
                inner = prev.value[1:]
                if "[" in inner:
                    prev.posix = True
                    if ":" in inner:
                        idx = prev.value.rfind("[")
                        pre = prev.value[:idx]
                        rest = prev.value[idx + 2 :]
                        posix = POSIX_REGEX_SOURCE.get(rest)
                        if posix:
                            prev.value = pre + posix
                            st["backtrack"] = True
                            advance()
                            if not bos.output and tokens.index(prev) == 1:
                                bos.output = ONE_CHAR
                            continue
            if (value == "[" and peek() != ":") or (value == "-" and peek() == "]"):
                value = f"\\{value}"
            if value == "]" and (prev.value == "[" or prev.value == "[^"):
                value = f"\\{value}"
            prev.value += value
            append(_Tok(type="", value=value))
            continue

        # Inside a quoted string
        if st["quotes"] == 1 and value != '"':
            value = escape_regex(value)
            prev.value += value
            append(_Tok(type="", value=value))
            continue

        # Double quotes
        if value == '"':
            st["quotes"] = 0 if st["quotes"] == 1 else 1
            continue

        # Parentheses
        if value == "(":
            increment("parens")
            push(_Tok(type="paren", value=value))
            continue

        if value == ")":
            extglob = extglobs[-1] if extglobs else None
            if extglob is not None and st["parens"] == extglob.parens + 1:
                extglob_close(extglobs.pop())
                continue
            push(_Tok(type="paren", value=value, output=")" if st["parens"] else "\\)"))
            decrement("parens")
            continue

        # Square brackets
        if value == "[":
            if "]" not in remaining():
                value = f"\\{value}"
            else:
                increment("brackets")
            push(_Tok(type="bracket", value=value))
            continue

        if value == "]":
            if prev is not None and prev.type == "bracket" and len(prev.value) == 1:
                push(_Tok(type="text", value=value, output=f"\\{value}"))
                continue
            if st["brackets"] == 0:
                push(_Tok(type="text", value=value, output=f"\\{value}"))
                continue
            decrement("brackets")
            prev_value = prev.value[1:]
            if not prev.posix and prev_value[:1] == "^" and "/" not in prev_value:
                value = f"/{value}"
            prev.value += value
            append(_Tok(type="", value=value))
            if has_regex_chars(prev_value):
                continue
            escaped = escape_regex(prev.value)
            st["output"] = st["output"][: len(st["output"]) - len(prev.value)]
            prev.value = f"(?:{escaped}|{prev.value})"
            st["output"] += prev.value
            continue

        # Braces
        if value == "{":
            increment("braces")
            open_tok = _Tok(
                type="brace",
                value=value,
                output="(",
                output_index=len(st["output"]),
                tokens_index=len(tokens),
            )
            braces.append(open_tok)
            push(open_tok)
            continue

        if value == "}":
            brace = braces[-1] if braces else None
            if brace is None:
                push(_Tok(type="text", value=value, output=value))
                continue
            output = ")"
            if brace.dots:
                arr = list(tokens)
                rng: list[str] = []
                for i in range(len(arr) - 1, -1, -1):
                    tokens.pop()
                    if arr[i].type == "brace":
                        break
                    if arr[i].type != "dots":
                        rng.insert(0, arr[i].value)
                output = _expand_range(rng)
                st["backtrack"] = True
            if not brace.comma and not brace.dots:
                out = st["output"][: brace.output_index]
                toks = tokens[brace.tokens_index :]
                brace.value = brace.output = "\\{"
                value = output = "\\}"
                st["output"] = out
                for t in toks:
                    st["output"] += t.output or t.value
            push(_Tok(type="brace", value=value, output=output))
            decrement("braces")
            braces.pop()
            continue

        # Pipes
        if value == "|":
            if extglobs:
                extglobs[-1].conditions += 1
            push(_Tok(type="text", value=value))
            continue

        # Commas
        if value == ",":
            output = value
            brace = braces[-1] if braces else None
            if brace is not None and stack and stack[-1] == "braces":
                brace.comma = True
                output = "|"
            push(_Tok(type="comma", value=value, output=output))
            continue

        # Slashes
        if value == "/":
            if prev.type == "dot" and st["index"] == st["start"] + 1:
                st["start"] = st["index"] + 1
                st["consumed"] = ""
                st["output"] = ""
                tokens.pop()
                prev = bos
                continue
            push(_Tok(type="slash", value=value, output=SLASH_LITERAL))
            continue

        # Dots
        if value == ".":
            if st["braces"] > 0 and prev.type == "dot":
                if prev.value == ".":
                    prev.output = DOT_LITERAL
                brace = braces[-1]
                prev.type = "dots"
                prev.output = (prev.output or "") + value
                prev.value += value
                brace.dots = True
                continue
            if (st["braces"] + st["parens"]) == 0 and prev.type not in ("bos", "slash"):
                push(_Tok(type="text", value=value, output=DOT_LITERAL))
                continue
            push(_Tok(type="dot", value=value, output=DOT_LITERAL))
            continue

        # Question marks
        if value == "?":
            is_group = prev is not None and prev.value == "("
            if not is_group and peek() == "(" and peek(2) != "?":
                extglob_open("qmark", value)
                continue
            if prev is not None and prev.type == "paren":
                nxt = peek()
                output = value
                if (prev.value == "(" and not re.search(r"[!=<:]", nxt)) or (
                    nxt == "<" and not re.match(r"<([!=]|\w+>)", remaining())
                ):
                    output = f"\\{value}"
                push(_Tok(type="text", value=value, output=output))
                continue
            push(_Tok(type="qmark", value=value, output=QMARK))
            continue

        # Exclamation
        if value == "!":
            if peek() == "(" and (peek(2) != "?" or not re.search(r"[!=<:]", peek(3))):
                extglob_open("negate", value)
                continue
            if st["index"] == 0:
                negate()
                continue

        # Plus
        if value == "+":
            if peek() == "(" and peek(2) != "?":
                extglob_open("plus", value)
                continue
            if prev is not None and prev.value == "(":
                push(_Tok(type="plus", value=value, output=PLUS_LITERAL))
                continue
            if (prev is not None and prev.type in ("bracket", "paren", "brace")) or st["parens"] > 0:
                push(_Tok(type="plus", value=value))
                continue
            push(_Tok(type="plus", value=PLUS_LITERAL))
            continue

        # At
        if value == "@":
            if peek() == "(" and peek(2) != "?":
                push(_Tok(type="at", extglob=True, value=value, output=""))
                continue
            push(_Tok(type="text", value=value))
            continue

        # Plain text
        if value != "*":
            if value in ("$", "^"):
                value = f"\\{value}"
            match = REGEX_NON_SPECIAL_CHARS.match(remaining())
            if match:
                value += match.group(0)
                st["index"] += len(match.group(0))
            push(_Tok(type="text", value=value))
            continue

        # Stars
        if prev is not None and (prev.type == "globstar" or prev.star):
            prev.type = "star"
            prev.star = True
            prev.value += value
            prev.output = STAR
            st["backtrack"] = True
            st["globstar"] = True
            consume(value)
            continue

        rest = remaining()
        if re.match(r"\([^?]", rest):
            extglob_open("star", value)
            continue

        if prev.type == "star":
            prior = prev.prev
            before = prior.prev if prior is not None else None
            is_start = prior.type in ("slash", "bos")
            after_star = before is not None and before.type in ("star", "globstar")
            is_brace = st["braces"] > 0 and prior.type in ("comma", "brace")
            is_extglob = bool(extglobs) and prior.type in ("pipe", "paren")
            if not is_start and prior.type != "paren" and not is_brace and not is_extglob:
                push(_Tok(type="star", value=value, output=""))
                continue

            while rest[:3] == "/**":
                after = _js_index(inp, st["index"] + 4)
                if after and after != "/":
                    break
                rest = rest[3:]
                consume("/**", 3)

            if prior.type == "bos" and eos():
                prev.type = "globstar"
                prev.value += value
                prev.output = GLOBSTAR
                st["output"] = prev.output
                st["globstar"] = True
                consume(value)
                continue

            if prior.type == "slash" and prior.prev.type != "bos" and not after_star and eos():
                st["output"] = st["output"][: len(st["output"]) - len((prior.output or "") + (prev.output or ""))]
                prior.output = f"(?:{prior.output}"
                prev.type = "globstar"
                prev.output = GLOBSTAR + "|$)"
                prev.value += value
                st["globstar"] = True
                st["output"] += prior.output + prev.output
                consume(value)
                continue

            if prior.type == "slash" and prior.prev.type != "bos" and rest[:1] == "/":
                end = "|$" if len(rest) > 1 else ""
                st["output"] = st["output"][: len(st["output"]) - len((prior.output or "") + (prev.output or ""))]
                prior.output = f"(?:{prior.output}"
                prev.type = "globstar"
                prev.output = f"{GLOBSTAR}{SLASH_LITERAL}|{SLASH_LITERAL}{end})"
                prev.value += value
                st["output"] += prior.output + prev.output
                st["globstar"] = True
                consume(value + advance())
                push(_Tok(type="slash", value="/", output=""))
                continue

            if prior.type == "bos" and rest[:1] == "/":
                prev.type = "globstar"
                prev.value += value
                prev.output = f"(?:^|{SLASH_LITERAL}|{GLOBSTAR}{SLASH_LITERAL})"
                st["output"] = prev.output
                st["globstar"] = True
                consume(value + advance())
                push(_Tok(type="slash", value="/", output=""))
                continue

            st["output"] = st["output"][: len(st["output"]) - len(prev.output or "")]
            prev.type = "globstar"
            prev.output = GLOBSTAR
            prev.value += value
            st["output"] += prev.output
            st["globstar"] = True
            consume(value)
            continue

        token = _Tok(type="star", value=value, output=STAR)
        if st["index"] == st["start"] or prev.type in ("slash", "dot"):
            if prev.type == "dot":
                st["output"] += NO_DOT_SLASH
                prev.output = (prev.output or "") + NO_DOT_SLASH
            else:
                st["output"] += NO_DOTS_SLASH
                prev.output = (prev.output or "") + NO_DOTS_SLASH
            if peek() != "*":
                st["output"] += ONE_CHAR
                prev.output = (prev.output or "") + ONE_CHAR
        push(token)

    while st["brackets"] > 0:
        st["output"] = escape_last(st["output"], "[")
        decrement("brackets")
    while st["parens"] > 0:
        st["output"] = escape_last(st["output"], "(")
        decrement("parens")
    while st["braces"] > 0:
        st["output"] = escape_last(st["output"], "{")
        decrement("braces")

    if prev.type in ("star", "bracket"):
        push(_Tok(type="maybe_slash", value="", output=f"{SLASH_LITERAL}?"))

    if st["backtrack"]:
        st["output"] = "".join(t.output if t.output is not None else t.value for t in tokens)

    return ParseState(input=pattern, output=st["output"], negated=st["negated"], tokens=tokens)


def parse_fastpaths(pattern: str) -> str | None:
    """``parse.fastpaths``（``dot: true``）。"""
    if len(pattern) > MAX_LENGTH:
        raise PicomatchError(f"Input length: {len(pattern)}, exceeds maximum allowed length: {MAX_LENGTH}")
    pattern = REPLACEMENTS.get(pattern, pattern)
    nodot = NO_DOTS
    slash_dot = NO_DOTS_SLASH

    def create(s: str) -> str | None:
        if s == "*":
            return f"{nodot}{ONE_CHAR}{STAR}"
        if s == ".*":
            return f"{DOT_LITERAL}{ONE_CHAR}{STAR}"
        if s == "*.*":
            return f"{nodot}{STAR}{DOT_LITERAL}{ONE_CHAR}{STAR}"
        if s == "*/*":
            return f"{nodot}{STAR}{SLASH_LITERAL}{ONE_CHAR}{slash_dot}{STAR}"
        if s == "**":
            return nodot + GLOBSTAR
        if s == "**/*":
            return f"(?:{nodot}{GLOBSTAR}{SLASH_LITERAL})?{slash_dot}{ONE_CHAR}{STAR}"
        if s == "**/*.*":
            return f"(?:{nodot}{GLOBSTAR}{SLASH_LITERAL})?{slash_dot}{STAR}{DOT_LITERAL}{ONE_CHAR}{STAR}"
        if s == "**/.*":
            return f"(?:{nodot}{GLOBSTAR}{SLASH_LITERAL})?{DOT_LITERAL}{ONE_CHAR}{STAR}"
        m = re.fullmatch(r"(.*?)\.([A-Za-z0-9_]+)", s, re.DOTALL)
        if not m:
            return None
        source = create(m.group(1))
        if not source:
            return None
        return source + DOT_LITERAL + m.group(2)

    output = pattern.removeprefix("./")
    source = create(output)
    if source:
        source += f"{SLASH_LITERAL}?"
    return source


def make_re_source(pattern: str) -> tuple[str, bool]:
    """``picomatch.makeRe(pattern, {dot: true})`` 的 JS 正则源码与 ``state.negated``。"""
    if not pattern or not isinstance(pattern, str):
        raise PicomatchError("Expected a non-empty string")
    output: str | None = None
    negated = False
    if pattern[0] in (".", "*"):
        output = parse_fastpaths(pattern)
    if not output:
        state = parse(pattern)
        output, negated = state.output, state.negated
    source = f"^(?:{output})$"
    if negated:
        source = f"^(?!{source}).*$"
    return source, negated


# ----------------------------------------------------- JS → Python 正则方言转换

# JS（非 unicode 模式）里这些转义有专门含义，且 Python ``re`` 语义相同。
_SHARED_ESCAPES = set("bnrtfv0")
# JS ``\s`` 的成员（ECMAScript WhiteSpace + LineTerminator），Python 的 ``\s`` 范围不同。
_JS_SPACE = "\\t\\n\\x0b\\x0c\\r \\xa0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000\\ufeff"
# JS ``.``（无 ``s`` 标志）不匹配的行终止符。
_JS_DOT = "[^\\n\\r\\u2028\\u2029]"


def _reject_class_escape(source: str, esc: str) -> str:
    raise PicomatchError(f"\\{esc} inside a character class is not supported: {source!r}")
_NEVER = re.compile(r"(?!)")


def js_regex_to_python(source: str) -> re.Pattern[str] | None:
    """把 picomatch 生成的 JS 正则源码转成语义等价的 Python 正则；JS 也无法编译时返回 ``None``。

    处理的方言差异：

    * JS 的 ``$``（无 ``m`` 标志）只匹配输入末尾，Python 的 ``$`` 还匹配末尾换行之前，
      统一改写为 ``\\Z``；
    * JS 非 unicode 模式下未定义的字母转义（如 ``\\q``）是恒等转义，Python 会报错，改为字面量；
    * ``\\xHH``/``\\uHHHH`` 两边相同，原样保留；``\\cX`` 改写为对应控制字符。

    JS 能编译而 Python 不能的构造（如变长后顾）抛 :class:`PicomatchError`，避免静默误判。
    """
    out: list[str] = []
    i = 0
    in_class = False
    js_invalid = False
    n = len(source)
    while i < n:
        ch = source[i]
        if ch == "\\":
            if i + 1 >= n:
                js_invalid = True  # JS: \ at end of pattern
                break
            nxt = source[i + 1]
            if nxt.isascii() and nxt.isalpha():
                if nxt in "sS":
                    if in_class:
                        if nxt == "S":
                            raise PicomatchError(f"\\S inside a character class is not supported: {source!r}")
                        out.append(_JS_SPACE)
                    else:
                        out.append(f"[{'^' if nxt == 'S' else ''}{_JS_SPACE}]")
                    i += 2
                    continue
                if nxt in ("d", "D", "w", "W") and in_class:
                    out.append({"d": "0-9", "w": "A-Za-z0-9_"}.get(nxt) or _reject_class_escape(source, nxt))
                    i += 2
                    continue
                if nxt in "dDwW":
                    out.append({"d": "[0-9]", "D": "[^0-9]", "w": "[A-Za-z0-9_]", "W": "[^A-Za-z0-9_]"}[nxt])
                    i += 2
                    continue
                if nxt in ("b", "B") and not in_class:
                    out.append("\\" + nxt)  # 词边界：配合 re.ASCII 与 JS 一致
                    i += 2
                    continue
                if nxt in _SHARED_ESCAPES:
                    out.append("\\" + nxt)
                    i += 2
                    continue
                if nxt == "x" and re.fullmatch(r"[0-9A-Fa-f]{2}", source[i + 2 : i + 4]):
                    out.append(source[i : i + 4])
                    i += 4
                    continue
                if nxt == "u" and re.fullmatch(r"[0-9A-Fa-f]{4}", source[i + 2 : i + 6]):
                    out.append(source[i : i + 6])
                    i += 6
                    continue
                if nxt == "c" and i + 2 < n and source[i + 2].isascii() and source[i + 2].isalpha():
                    out.append(re.escape(chr(ord(source[i + 2]) % 32)))
                    i += 3
                    continue
                if nxt == "c":
                    out.append("\\\\c")  # Annex B：无控制字母的 \c 匹配字面量反斜杠加 c
                    i += 2
                    continue
                out.append(re.escape(nxt))  # 恒等转义
                i += 2
                continue
            if nxt.isdigit() and nxt != "0":
                # 反向引用：picomatch 只会在用户自己写 ``\1`` 时产生；两边语义可能不同，拒绝。
                raise PicomatchError(f"backreference in glob regex is not supported: {source!r}")
            out.append("\\" + nxt)
            i += 2
            continue
        if in_class:
            if ch == "]":
                in_class = False
            elif ch == "[":
                out.append("\\[")  # JS 字符类里的 [ 是字面量
                i += 1
                continue
            out.append(ch)
            i += 1
            continue
        if ch == "[":
            in_class = True
            out.append(ch)
            i += 1
            if i < n and source[i] == "^":
                out.append("^")
                i += 1
            if i < n and source[i] == "]":
                # JS：``[]`` 是空类（永不匹配），``[^]`` 匹配任意字符
                negated_class = out[-1] == "^"
                out.pop()
                if negated_class:
                    out.pop()
                    out.append("[\\s\\S]")
                else:
                    out.append("(?!)")
                in_class = False
                i += 1
            continue
        if ch == "$":
            out.append("\\Z")
            i += 1
            continue
        if ch == ".":
            out.append(_JS_DOT)
            i += 1
            continue
        out.append(ch)
        i += 1
    if js_invalid or in_class:
        return None
    py = "".join(out)
    if _POSSESSIVE.search(source) and not _js_accepts(source):
        return None  # Python 3.11+ 支持占有量词/原子组，JS 不支持：JS 下编译失败
    try:
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            return re.compile(py, re.ASCII)
    except re.error as exc:
        if _js_accepts(source):
            raise PicomatchError(f"glob compiles to a JS regex Python cannot evaluate: {source!r} ({exc})") from exc
        return None


def _js_accepts(source: str) -> bool:
    """判断 Python 编译失败的源码在 JS（非 unicode 模式）下是否同样非法。

    picomatch 生成的源码里 JS 会拒绝的只有三类：括号不配对、量词前没有可重复的目标、
    字符类里起点大于终点的区间。三类都不命中却 Python 失败，说明是方言差异，返回 ``True``。
    """
    depth = 0
    i = 0
    n = len(source)
    prev_atom = False  # 前一个记号能否被量词修饰
    while i < n:
        c = source[i]
        if c == "\\":
            i += 2
            prev_atom = True
            continue
        if c == "[":
            j = i + 1
            if j < n and source[j] == "^":
                j += 1
            items: list[str] = []
            while j < n and source[j] != "]":
                if source[j] == "\\" and j + 1 < n:
                    items.append(source[j : j + 2])
                    j += 2
                else:
                    items.append(source[j])
                    j += 1
            for k in range(1, len(items) - 1):
                lo, hi = items[k - 1], items[k + 1]
                if items[k] == "-" and len(lo) == 1 and len(hi) == 1 and lo > hi:
                    return False
            i = j + 1
            prev_atom = True
            continue
        if c == "(":
            depth += 1
            prev_atom = False
            i += 1
            if source.startswith("?:", i) or source.startswith("?=", i) or source.startswith("?!", i):
                i += 2
            continue
        if c == ")":
            depth -= 1
            if depth < 0:
                return False
            prev_atom = True
        elif c == "|":
            prev_atom = False
        elif c in "*+?":
            if not prev_atom:
                return False
            prev_atom = False
            if i + 1 < n and source[i + 1] == "?":
                i += 1
        else:
            prev_atom = c != "^"
        i += 1
    return depth == 0


_POSSESSIVE = re.compile(r"(?<!\\)(?:[*+?]|\})\+|\(\?>")


# ------------------------------------------------------------ picomatch(...)


@dataclass(frozen=True)
class Matcher:
    """``picomatch(pattern, {dot: true}, true)`` 返回的匹配函数。"""

    glob: str
    regex: re.Pattern[str]
    negated: bool

    def __call__(self, path: str) -> bool:
        if path == "":
            return False
        if path == self.glob:  # picomatch.test：输入与模式字面量相等时直接命中
            return True
        return self.regex.search(path) is not None


def compile_glob(pattern: str) -> Matcher:
    source, negated = make_re_source(pattern)
    regex = js_regex_to_python(source)
    return Matcher(pattern, regex if regex is not None else _NEVER, negated)
