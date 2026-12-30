"""PR #982 / Issue #981: README demo video embed and local media references.

GitHub only turns a ``user-attachments`` asset URL into an inline video player when
the URL is a paragraph of its own. Every other place README.md ships to (PyPI
``long_description``, crates.io, npm, the release zip) renders it as bare text, so
each embed must be followed by a caption that says what the video shows and links
to it. Both READMEs must embed the same recording, and every local image they
reference must exist on disk.

The checks below read the README the way a CommonMark 0.31.2 renderer does, so that a
caption counts as linked whichever way the link is spelled: an inline link
``[Watch](url)``, a reference link (full ``[Watch][v]``, collapsed ``[Watch][]`` or
shortcut ``[Watch]``, resolved against the document's link reference definitions), an
autolink ``<url>``, or a raw HTML ``<a href="url">``. Anything a renderer would *not*
turn into a link stays out: link syntax inside code spans, fenced or indented code,
HTML comments, or an HTML block (whose markdown is never parsed).

Scope of the model, stated so nobody mistakes it for a full renderer: block quotes and
list items are read as paragraph text (links inside them are still found, link reference
definitions inside them are not), and GFM's extended autolinks (a bare ``https://`` in
prose) do not count as a fallback link, because they are a renderer extension and stay
plain text in CommonMark and in an offline copy.
"""
from __future__ import annotations

import html
import re
from dataclasses import dataclass, field
from html.entities import html5 as _HTML5_ENTITIES
from pathlib import Path
from urllib.parse import urlsplit

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
READMES = ("README.md", "README_ZH.md")

_ASSET_URL_RE = re.compile(
    r"https://github\.com/user-attachments/assets/"
    r"(?P<id>[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})"
)

# ----------------------------------------------------------------------------- shared lexemes

_ASCII_PUNCT = frozenset("!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~")
_TITLE_CLOSE = {'"': '"', "'": "'", "(": ")"}
_LINE_END_RE = re.compile(r"\r\n|\r|\n")  # CommonMark line endings (not str.splitlines' extra ones)
# A link label may hold at most 999 characters between its brackets (CommonMark 6.3).
_MAX_LABEL_CHARS = 999
_ESCAPE_OR_ENTITY_RE = re.compile(
    r"\\(?P<esc>[!-/:-@\[-`{-~])"
    r"|&(?:#(?P<dec>[0-9]{1,7})|#[xX](?P<hex>[0-9a-fA-F]{1,6})|(?P<name>[A-Za-z][A-Za-z0-9]{1,31}));"
)

# Raw HTML (CommonMark 6.6). Attribute values may be unquoted, single- or double-quoted.
_ATTR_SRC = r"""[ \t\n]+[A-Za-z_:][A-Za-z0-9_.:-]*(?:[ \t\n]*=[ \t\n]*(?:[^ \t\n"'=<>`]+|'[^']*'|"[^"]*"))?"""
_OPEN_TAG_SRC = rf"<(?P<open>[A-Za-z][A-Za-z0-9-]*)(?P<attrs>(?:{_ATTR_SRC})*)[ \t\n]*/?>"
_CLOSE_TAG_SRC = r"</(?P<close>[A-Za-z][A-Za-z0-9-]*)[ \t\n]*>"
_RAW_HTML_RE = re.compile(
    rf"{_OPEN_TAG_SRC}|{_CLOSE_TAG_SRC}"
    r"|<!-->|<!--->|<!--[\s\S]*?-->"  # comment
    r"|<\?[\s\S]*?\?>"  # processing instruction
    r"|<![A-Za-z][^>]*>"  # declaration
    r"|<!\[CDATA\[[\s\S]*?\]\]>"
)
_ATTR_RE = re.compile(
    r"""[ \t\n]+(?P<name>[A-Za-z_:][A-Za-z0-9_.:-]*)"""
    r"""(?:[ \t\n]*=[ \t\n]*(?P<value>[^ \t\n"'=<>`]+|'[^']*'|"[^"]*"))?"""
)
# Autolinks (CommonMark 6.5): an absolute URI or an e-mail address in angle brackets.
_URI_AUTOLINK_RE = re.compile(r"<(?P<uri>[A-Za-z][A-Za-z0-9+.\-]{1,31}:[^\x00-\x20\x7f<>]*)>")
_EMAIL_AUTOLINK_RE = re.compile(
    r"<(?P<email>[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?"
    r"(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*)>"
)

# Block starts (CommonMark 4.x).
_FENCE_RE = re.compile(r"^(?P<indent> {0,3})(?P<fence>`{3,}|~{3,})(?P<info>.*)$")
_ATX_RE = re.compile(r"^ {0,3}#{1,6}(?:[ \t]|$)")
_SETEXT_RE = re.compile(r"^ {0,3}(?:=+|-+)[ \t]*$")
_THEMATIC_RE = re.compile(r"^ {0,3}(?:(?:-[ \t]*){3,}|(?:_[ \t]*){3,}|(?:\*[ \t]*){3,})$")
_HTML_BLOCK_1_RE = re.compile(r"^ {0,3}<(?:pre|script|style|textarea)(?:[ \t>]|$)", re.IGNORECASE)
_HTML_BLOCK_1_END_RE = re.compile(r"</(?:pre|script|style|textarea)>", re.IGNORECASE)
_HTML_BLOCK_6_RE = re.compile(
    r"^ {0,3}</?(?:address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd"
    r"|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset"
    r"|h1|h2|h3|h4|h5|h6|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|nav|noframes"
    r"|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul)"
    r"(?:[ \t]|/?>|$)",
    re.IGNORECASE,
)
_HTML_BLOCK_7_RE = re.compile(rf"^ {{0,3}}(?:{_OPEN_TAG_SRC}|{_CLOSE_TAG_SRC})[ \t]*$")
# (start, end condition) for HTML block types 2-5; type 1, 6 and 7 are handled explicitly.
_HTML_BLOCK_2_TO_5 = (
    (re.compile(r"^ {0,3}<!--"), "-->"),
    (re.compile(r"^ {0,3}<\?"), "?>"),
    (re.compile(r"^ {0,3}<![A-Za-z]"), ">"),
    (re.compile(r"^ {0,3}<!\[CDATA\["), "]]>"),
)


def _unescape(raw: str) -> str:
    """Resolve backslash escapes and entity/numeric character references (CommonMark 2.4, 2.5)."""

    def repl(m: re.Match[str]) -> str:
        if m.group("esc") is not None:
            return m.group("esc")
        if m.group("name") is not None:
            # Only a complete HTML5 entity name counts; HTML's legacy prefix matching does not apply.
            return _HTML5_ENTITIES.get(m.group("name") + ";", m.group(0))
        code = int(m.group("dec"), 10) if m.group("dec") is not None else int(m.group("hex"), 16)
        if code == 0 or code > 0x10FFFF or 0xD800 <= code <= 0xDFFF:
            return "\ufffd"
        return chr(code)

    return _ESCAPE_OR_ENTITY_RE.sub(repl, raw)


def _normalize_label(raw: str) -> str:
    """Link label matching key: trim, collapse internal whitespace, Unicode case fold (CommonMark 4.7)."""
    return " ".join(re.split(r"[ \t\n]+", raw.strip(" \t\n"))).casefold()


def _skip_ws(s: str, i: int) -> int:
    """Skip spaces, tabs and at most one line ending (CommonMark "optional whitespace" in a link tail)."""
    seen_newline = False
    while i < len(s) and s[i] in " \t\n":
        if s[i] == "\n":
            if seen_newline:
                break
            seen_newline = True
        i += 1
    return i


def _is_escape(s: str, j: int) -> bool:
    return s[j] == "\\" and j + 1 < len(s) and s[j + 1] in _ASCII_PUNCT


def _parse_destination(s: str, i: int) -> tuple[str, int, bool] | None:
    """Parse a link destination at ``s[i]``: ``(unescaped, end index, was_angle_bracketed)``.

    ``<...>`` may be empty but holds no line ending and no unescaped ``<``/``>``; the bare form
    is a run of non-space, non-control characters whose unescaped parentheses balance.
    """
    if i < len(s) and s[i] == "<":
        j = i + 1
        while j < len(s) and s[j] not in "<>\n":
            j += 2 if _is_escape(s, j) else 1
        if j >= len(s) or s[j] != ">":
            return None
        return _unescape(s[i + 1 : j]), j + 1, True
    j, depth = i, 0
    while j < len(s):
        c = s[j]
        if _is_escape(s, j):
            j += 2
            continue
        if c in " \t\n" or ord(c) < 0x20 or ord(c) == 0x7F:
            break
        if c == "(":
            depth += 1
        elif c == ")":
            if depth == 0:
                break
            depth -= 1
        j += 1
    if depth:
        return None
    return _unescape(s[i:j]), j, False


def _parse_title(s: str, i: int) -> int | None:
    """Index just past a link title starting at ``s[i]`` (``"..."``, ``'...'`` or ``(...)``), or ``None``."""
    if i >= len(s) or s[i] not in _TITLE_CLOSE:
        return None
    opener, close, j = s[i], _TITLE_CLOSE[s[i]], i + 1
    while j < len(s):
        if _is_escape(s, j):
            j += 2
            continue
        c = s[j]
        if c == close:
            return j + 1
        if opener == "(" and c == "(":
            return None  # an unescaped "(" is not allowed inside a (...) title
        if c == "\n" and not s[j + 1 :].split("\n", 1)[0].strip(" \t"):
            return None  # a title cannot contain a blank line
        j += 1
    return None


def _parse_link_tail(s: str, i: int) -> tuple[str, int] | None:
    """Parse an inline link tail ``(destination "title")`` starting at ``s[i] == "("`` (CommonMark 6.3).

    Returns the unescaped destination and the index just past ``)``, or ``None``.
    """
    assert s[i] == "("
    i = _skip_ws(s, i + 1)
    parsed = _parse_destination(s, i)
    if parsed is None:
        return None
    dest, j, _ = parsed
    k = _skip_ws(s, j)
    if k > j:  # a title must be separated from the destination by whitespace
        title_end = _parse_title(s, k)
        if title_end is not None:
            k = _skip_ws(s, title_end)
    if k < len(s) and s[k] == ")":
        return dest, k + 1
    return None


def _parse_link_label(s: str, i: int) -> tuple[str, int] | None:
    """Raw text of a link label ``[...]`` at ``s[i]`` and the index past ``]`` (no unescaped brackets)."""
    assert s[i] == "["
    j = i + 1
    while j < len(s):
        if _is_escape(s, j):
            j += 2
            continue
        if s[j] == "[":
            return None
        if s[j] == "]":
            raw = s[i + 1 : j]
            return (raw, j + 1) if len(raw) <= _MAX_LABEL_CHARS else None
        j += 1
    return None


def _is_valid_label(raw: str) -> bool:
    label = _parse_link_label(f"[{raw}]", 0)
    return label is not None and label[1] == len(raw) + 2 and bool(raw.strip(" \t\n"))


def _same_url(a: str, b: str) -> bool:
    """URL equality with the case-insensitive parts (scheme and host, RFC 3986 6.2.2.1) folded."""
    pa, pb = urlsplit(a), urlsplit(b)
    return (pa.scheme.lower(), pa.netloc.lower(), pa.path, pa.query, pa.fragment) == (
        pb.scheme.lower(),
        pb.netloc.lower(),
        pb.path,
        pb.query,
        pb.fragment,
    )


# ----------------------------------------------------------------------------- inline links


@dataclass(frozen=True)
class Link:
    """One link or image a CommonMark renderer would emit."""

    kind: str  # "inline" | "reference" | "autolink" | "html"
    is_image: bool
    text: str  # link text (markdown source), or the visible text of an HTML anchor
    dest: str  # resolved destination; for HTML ``srcset`` the raw candidate list
    attr: str = ""  # HTML attribute the destination came from ("href", "src", "srcset")


@dataclass
class _Opener:
    pos: int
    image: bool
    active: bool = True

    @property
    def text_start(self) -> int:
        return self.pos + (2 if self.image else 1)


def _html_tag_links(s: str, m: re.Match[str]) -> list[Link]:
    """Links and images carried by one raw HTML open tag (``<a href>``, ``<img src>``, ``<source srcset>``)."""
    name = (m.group("open") or "").lower()
    if not name:
        return []
    attrs: dict[str, str] = {}
    for a in _ATTR_RE.finditer(m.group("attrs") or ""):
        value = a.group("value") or ""
        if value[:1] in ("'", '"'):
            value = value[1:-1]
        attrs.setdefault(a.group("name").lower(), html.unescape(value))
    if name == "a" and "href" in attrs:
        close = re.compile(r"</a[ \t\n]*>", re.IGNORECASE).search(s, m.end())
        if close is None:
            return []  # an anchor with no end tag: renderers and sanitizers disagree, so it does not count
        visible = html.unescape(_RAW_HTML_RE.sub("", s[m.end() : close.start()])).strip()
        return [Link("html", False, visible, attrs["href"], "href")]
    if name in ("img", "source"):
        return [Link("html", True, attrs.get("alt", ""), attrs[k], k) for k in ("src", "srcset") if k in attrs]
    return []


def inline_links(s: str, definitions: dict[str, str] | None = None, *, html_only: bool = False) -> list[Link]:
    """Every link and image in the inline content ``s`` (one paragraph or heading), in close order.

    A single left-to-right pass in the order CommonMark 6 gives the inline constructs: backslash
    escapes, then code spans, autolinks and raw HTML (whichever starts first wins), then link and
    image brackets resolved on a bracket stack (inline tail, then full/collapsed/shortcut reference).
    With ``html_only`` the text is the content of an HTML block, where only HTML tags mean anything.
    """
    defs = definitions or {}
    out: list[Link] = []
    openers: list[_Opener] = []
    i, n = 0, len(s)
    while i < n:
        c = s[i]
        if c == "<":
            if not html_only and (m := _URI_AUTOLINK_RE.match(s, i)):
                out.append(Link("autolink", False, m.group("uri"), m.group("uri")))
                i = m.end()
                continue
            if not html_only and (m := _EMAIL_AUTOLINK_RE.match(s, i)):
                out.append(Link("autolink", False, m.group("email"), "mailto:" + m.group("email")))
                i = m.end()
                continue
            if m := _RAW_HTML_RE.match(s, i):
                out.extend(_html_tag_links(s, m))
                i = m.end()
                continue
            i += 1
            continue
        if html_only:
            i += 1
            continue
        if _is_escape(s, i):
            i += 2
            continue
        if c == "`":
            run = len(re.match(r"`+", s[i:]).group(0))
            closer = re.compile(rf"(?<!`)`{{{run}}}(?!`)").search(s, i + run)
            i = closer.end() if closer else i + run  # an unmatched run is literal backticks
            continue
        if c == "!" and i + 1 < n and s[i + 1] == "[":
            openers.append(_Opener(i, image=True))
            i += 2
            continue
        if c == "[":
            openers.append(_Opener(i, image=False))
            i += 1
            continue
        if c == "]" and openers:
            op = openers.pop()
            if not op.active:
                i += 1
                continue
            text = s[op.text_start : i]
            resolved = _resolve_close_bracket(s, i, text, defs)
            if resolved is None:
                i += 1
                continue
            kind, dest, end = resolved
            out.append(Link(kind, op.image, text, dest))
            if not op.image:
                for earlier in openers:  # links may not contain other links
                    if not earlier.image:
                        earlier.active = False
            i = end
            continue
        i += 1
    return out


def _resolve_close_bracket(s: str, i: int, text: str, defs: dict[str, str]) -> tuple[str, str, int] | None:
    """Try to turn ``[text]`` closed at ``s[i] == "]"`` into a link: ``(kind, destination, end)``."""
    after = i + 1
    if after < len(s) and s[after] == "(":
        tail = _parse_link_tail(s, after)
        if tail is not None:
            return "inline", tail[0], tail[1]
    label = _parse_link_label(s, after) if after < len(s) and s[after] == "[" else None
    if label is not None and label[0].strip(" \t\n"):
        key, end = label  # full reference: [text][label]; no shortcut fallback when undefined
    elif label is not None and label[0] == "":
        key, end = text, label[1]  # collapsed reference: [text][]
    else:
        key, end = text, after  # shortcut reference: [text]
    if not _is_valid_label(key):
        return None
    dest = defs.get(_normalize_label(key))
    return None if dest is None else ("reference", dest, end)


# ----------------------------------------------------------------------------- blocks


@dataclass(frozen=True)
class Block:
    kind: str  # "paragraph" | "heading" | "code" | "html" | "definition" | "rule"
    start: int  # first line (0-based)
    end: int  # one past the last line
    content: str = ""  # inline content for paragraphs/headings, raw text for HTML blocks


@dataclass
class Document:
    lines: list[str]
    blocks: list[Block] = field(default_factory=list)
    definitions: dict[str, str] = field(default_factory=dict)  # normalized label -> destination


def _indent(line: str) -> int:
    col = 0
    for ch in line:
        if ch == " ":
            col += 1
        elif ch == "\t":
            col += 4 - col % 4
        else:
            break
    return col


def _eol(s: str, p: int) -> int | None:
    """Index after the line ending if only spaces/tabs remain on the line at ``p``, else ``None``."""
    while p < len(s) and s[p] in " \t":
        p += 1
    if p == len(s):
        return p
    return p + 1 if s[p] == "\n" else None


def _parse_definition(chunk: str) -> tuple[str, str, int] | None:
    """A link reference definition at the start of ``chunk``: ``(raw label, destination, chars used)``."""
    m = re.match(r" {0,3}\[", chunk)
    if not m:
        return None
    label = _parse_link_label(chunk, m.end() - 1)
    if label is None or not label[0].strip(" \t\n") or label[1] >= len(chunk) or chunk[label[1]] != ":":
        return None
    j = _skip_ws(chunk, label[1] + 1)
    parsed = _parse_destination(chunk, j)
    if parsed is None:
        return None
    dest, j2, angled = parsed
    if not angled and j2 == j:
        return None  # a bare destination cannot be empty
    k = _skip_ws(chunk, j2)
    if k > j2 and (title_end := _parse_title(chunk, k)) is not None and (e := _eol(chunk, title_end)) is not None:
        return label[0], dest, e
    e = _eol(chunk, j2)  # no (valid) title: the destination must end its line
    return None if e is None else (label[0], dest, e)


def _html_block_end(lines: list[str], i: int, para_open: bool) -> int | None:
    """One past the last line of an HTML block starting at ``lines[i]``, or ``None`` if none starts."""
    line = lines[i]

    def until_contains(pattern: re.Pattern[str] | str) -> int:
        for j in range(i, len(lines)):
            hit = pattern.search(lines[j]) if isinstance(pattern, re.Pattern) else pattern in lines[j]
            if hit:
                return j + 1
        return len(lines)

    def until_blank() -> int:
        j = i
        while j < len(lines) and lines[j].strip(" \t"):
            j += 1
        return j

    if _HTML_BLOCK_1_RE.match(line):
        return until_contains(_HTML_BLOCK_1_END_RE)
    for start, end in _HTML_BLOCK_2_TO_5:
        if start.match(line):
            return until_contains(end)  # the end condition may already hold on the start line
    if _HTML_BLOCK_6_RE.match(line):
        return until_blank()
    if not para_open and _HTML_BLOCK_7_RE.match(line) and not _HTML_BLOCK_1_RE.match(line):
        return until_blank()  # type 7 cannot interrupt a paragraph
    return None


def parse_document(text: str) -> Document:
    """Split ``text`` into CommonMark leaf blocks and collect its link reference definitions."""
    doc = Document(lines=_LINE_END_RE.split(text))
    lines, n = doc.lines, len(doc.lines)
    para: list[int] = []  # line indices of the open paragraph

    def close_paragraph(kind: str = "paragraph", extra: int = 0) -> None:
        if para:
            content = "\n".join(lines[j].lstrip(" \t") for j in para)
            doc.blocks.append(Block(kind, para[0], para[-1] + 1 + extra, content))
            para.clear()

    i = 0
    while i < n:
        line = lines[i]
        if not line.strip(" \t"):
            close_paragraph()
            i += 1
            continue
        if not para and _indent(line) >= 4:
            j = i
            while j < n and (not lines[j].strip(" \t") or _indent(lines[j]) >= 4):
                j += 1
            while not lines[j - 1].strip(" \t"):
                j -= 1
            doc.blocks.append(Block("code", i, j))
            i = j
            continue
        fence = _FENCE_RE.match(line)
        if fence and not (fence.group("fence")[0] == "`" and "`" in fence.group("info")):
            close_paragraph()
            mark = fence.group("fence")
            j = i + 1
            closer = re.compile(rf"^ {{0,3}}{re.escape(mark[0])}{{{len(mark)},}}[ \t]*$")
            while j < n and not closer.match(lines[j]):
                j += 1
            doc.blocks.append(Block("code", i, min(j + 1, n)))
            i = j + 1
            continue
        html_end = _html_block_end(lines, i, bool(para))
        if html_end is not None:
            close_paragraph()
            doc.blocks.append(Block("html", i, html_end, "\n".join(lines[i:html_end])))
            i = html_end
            continue
        if para and _SETEXT_RE.match(line):
            close_paragraph("heading", extra=1)
            i += 1
            continue
        if _THEMATIC_RE.match(line):
            close_paragraph()
            doc.blocks.append(Block("rule", i, i + 1))
            i += 1
            continue
        if _ATX_RE.match(line):
            close_paragraph()
            doc.blocks.append(Block("heading", i, i + 1, line.strip(" \t")))
            i += 1
            continue
        if not para:
            # Link reference definitions may only open a paragraph, and never span a blank line.
            j = i
            while j < n and lines[j].strip(" \t"):
                j += 1
            chunk = "\n".join(lines[i:j])
            consumed = 0
            while (definition := _parse_definition(chunk[consumed:])) is not None:
                raw, dest, used = definition
                doc.definitions.setdefault(_normalize_label(raw), dest)  # the first definition wins
                consumed += used
            if consumed:
                used_lines = chunk[:consumed].count("\n") + (0 if chunk[:consumed].endswith("\n") else 1)
                doc.blocks.append(Block("definition", i, i + used_lines))
                i += used_lines
                continue
        para.append(i)
        i += 1
    close_paragraph()
    return doc


# ----------------------------------------------------------------------------- README checks


def github_video_embeds(text: str) -> list[tuple[int, str]]:
    """(0-based line index, asset id) of every asset URL GitHub renders as a video player."""
    embeds: list[tuple[int, str]] = []
    for block in parse_document(text).blocks:
        if block.kind == "paragraph" and block.end - block.start == 1:
            if m := _ASSET_URL_RE.fullmatch(block.content.strip(" \t")):
                embeds.append((block.start, m.group("id")))
    return embeds


def caption_block(text: str, line_index: int) -> tuple[Block | None, dict[str, str]]:
    """The first visible block after ``line_index`` (definitions render nothing) and the definitions."""
    doc = parse_document(text)
    for block in doc.blocks:
        if block.start > line_index and block.kind != "definition":
            return block, doc.definitions
    return None, doc.definitions


def caption_after(text: str, line_index: int) -> str:
    """Source of the first visible block after ``line_index`` (empty when there is none)."""
    block, _ = caption_block(text, line_index)
    return block.content if block is not None else ""


def has_fallback_link(
    caption: str, asset_id: str, definitions: dict[str, str] | None = None, *, html_block: bool = False
) -> bool:
    """A link (not an image) with visible text whose target is the asset URL, so non-GitHub renderers can still reach it."""
    url = f"https://github.com/user-attachments/assets/{asset_id}"
    if caption.startswith(url):
        return False  # a second bare URL is another embed, not a caption
    return any(
        not link.is_image and link.text.strip() and _same_url(link.dest, url)
        for link in inline_links(caption, definitions, html_only=html_block)
    )


def video_has_fallback(text: str, line_index: int, asset_id: str) -> bool:
    """Whether the block right after the embed at ``line_index`` links back to the video."""
    block, definitions = caption_block(text, line_index)
    if block is None or block.kind not in ("paragraph", "heading", "html"):
        return False  # nothing, or code: code never renders a link
    return has_fallback_link(block.content, asset_id, definitions, html_block=block.kind == "html")


def local_media_refs(text: str) -> list[str]:
    """Relative paths of images referenced by markdown or HTML, outside code, in document order."""
    doc = parse_document(text)
    refs: list[str] = []
    for block in doc.blocks:
        if block.kind not in ("paragraph", "heading", "html"):
            continue
        for link in inline_links(block.content, doc.definitions, html_only=block.kind == "html"):
            if not link.is_image:
                continue
            # Only HTML ``srcset`` is a comma list of "url descriptor"; any other destination is one path.
            if link.attr == "srcset":
                candidates = [c.strip().split(" ")[0] for c in link.dest.split(",")]
            else:
                candidates = [link.dest.strip()]
            for path in candidates:
                if not path or re.match(r"^[a-z][a-z0-9+.-]*:", path, re.IGNORECASE) or path.startswith("#"):
                    continue
                refs.append(path.split("#")[0].split("?")[0])
    return refs


# --------------------------------------------------------------------------- parser unit cases

UUID = "04b0af93-0294-40e9-92b3-a1fdfdd9d2da"
URL = f"https://github.com/user-attachments/assets/{UUID}"
OTHER_URL = f"https://github.com/user-attachments/assets/{'0' * 8}-0000-0000-0000-{'0' * 12}"


@pytest.mark.parametrize(
    "doc, expected",
    [
        (f"# T\n\n{URL}\n\ntext\n", [(2, UUID)]),
        (f"{URL}", [(0, UUID)]),  # whole document, no surrounding lines
        (f"\n{URL}   \n", [(1, UUID)]),  # trailing whitespace still embeds
        (f"# T\n{URL}\n\ntext\n", [(1, UUID)]),  # a heading ends its block: the URL is its own paragraph
        (f"[v]: {URL}\n{URL}\n", [(1, UUID)]),  # a definition renders nothing, the URL opens a paragraph
        (f"\r\n{URL}\r\n\r\n", [(1, UUID)]),  # CRLF line endings
        (f"See {URL} for the demo.\n", []),  # inline in a sentence: plain link
        (f"[demo]({URL})\n", []),  # markdown link: plain link
        (f"intro\n{URL}\n", []),  # glued to the previous paragraph
        (f"{URL}\n[v]: {URL}\n", []),  # a definition cannot interrupt a paragraph: two-line paragraph
        (f"{URL}\n---\n", []),  # setext heading, not a paragraph
        (f"\n    {URL}\n", []),  # indented code block
        (f"\n\t{URL}\n", []),  # tab-indented code block
        (f"```\n{URL}\n```\n", []),  # fenced code
        (f"~~~md\n\n{URL}\n\n~~~\n", []),  # tilde fence
        (f"````\n```\n{URL}\n````\n", []),  # a shorter fence does not close a longer one
        (f"<div>\n{URL}\n</div>\n", []),  # HTML block: no markdown inside
        (f"<!--\n\n{URL}\n\n-->\n", []),  # HTML comment block spans blank lines
        (f"\n{URL}/extra\n", []),  # not exactly the asset URL
        (f"\n{URL.upper()}\n", []),  # GitHub asset ids are lowercase
        ("\nhttps://github.com/user-attachments/assets/not-a-uuid\n", []),
        (f"\n{URL}\n\n{URL}\n", [(1, UUID), (3, UUID)]),
    ],
)
def test_github_video_embed_detection(doc: str, expected: list[tuple[int, str]]) -> None:
    assert github_video_embeds(doc) == expected


@pytest.mark.parametrize(
    "caption, ok",
    [
        (f"**55 s demo**: open a DWG. [Watch the video]({URL}).", True),
        ("**55 s demo**: open a DWG.", False),  # no fallback link
        (f"{URL}", False),  # a second bare URL is not a caption
        (f"See {URL} here.", False),  # GFM extended autolink: plain text in CommonMark / offline
        (f"[Watch]({OTHER_URL})", False),
        (f"[Watch]({URL}/x)", False),
        # CommonMark link titles and angle-bracket destinations are still the same link.
        (f'[看]({URL} "t")', True),
        (f"[看]({URL} 't')", True),
        (f"[看]({URL} (t))", True),
        (f'[看]({URL}\t"含 \\"引号\\" 的标题")', True),
        (f"[看](<{URL}>)", True),
        (f'[看](<{URL}> "t")', True),
        (f'[看]( {URL}  "t"  )', True),
        (f'[看](\n{URL}\n"t"\n)', True),  # one line ending allowed around destination and title
        (f"[看 [视频]]({URL})", True),  # nested brackets in the link text
        (f"开头 [demo]({URL}) 结尾", True),
        (f"[Watch `x`]({URL})", True),  # a code span inside link text
        (f"[Watch]({URL.replace('user-attachments', 'user&#45;attachments')})", True),  # numeric entity
        (f"[Watch]({URL.replace('https://github.com', 'HTTPS://GitHub.COM')})", True),  # scheme/host are case-insensitive
        # Autolinks.
        (f"<{URL}>", True),
        (f"Watch: <{URL}>.", True),
        (f"[看](<{URL}> x)", True),  # the inline link is invalid, but the ``<url>`` inside is an autolink
        (f"<{URL} >", False),  # spaces are not allowed in an autolink
        (f"\\<{URL}>", False),  # escaped "<": literal text
        (f"`<{URL}>`", False),  # inside a code span
        (f"<{OTHER_URL}>", False),
        # Raw HTML anchors.
        (f'<a href="{URL}">Watch</a>', True),
        (f"<a href='{URL}'>Watch</a>", True),
        (f"<a href={URL}>Watch</a>", True),  # unquoted attribute value
        (f'<A HREF="{URL}" target="_blank">Watch <b>it</b></A>', True),
        (f'<a href="{URL.replace("-", "&#45;")}">Watch</a>', True),  # entity in the attribute value
        (f'<a href="{URL}"></a>', False),  # nothing to click
        (f'<a href="{URL}"><img src="x.png"></a>', False),  # image-only: broken off GitHub, no text
        (f'<a href="{URL}">Watch', False),  # no end tag
        (f'<a name="{URL}">Watch</a>', False),  # not an href
        (f'<a data-href="{URL}">Watch</a>', False),
        (f'<a href="{OTHER_URL}">Watch</a>', False),
        (f'`<a href="{URL}">Watch</a>`', False),  # inside a code span
        (f"<!-- [Watch]({URL}) -->", False),  # inside an HTML comment
        # Code spans hide link syntax.
        (f"`[Watch]({URL})`", False),
        (f"`` [Watch]({URL}) ``", False),
        (f"`x [Watch]({URL})", True),  # an unmatched backtick is literal: the link survives
        (f"``x` [Watch]({URL})", True),  # backtick runs of different length do not match
        # Not links to the asset, or not links at all.
        (f"![看]({URL})", False),  # an image is not a fallback link (broken image off GitHub)
        (f'![看]({URL} "t")', False),
        (f"[]({URL})", False),  # empty link text: nothing to click
        (f"\\[看]({URL})", False),  # escaped bracket: literal text
        (f'[看]({URL}"t")', False),  # title must be separated by whitespace
        (f'[看]({URL} "t)', False),  # unterminated title
        (f"[看]({URL} 't\")", False),  # mismatched title quotes
        (f"[看]({URL} (t(x)))", False),  # unescaped "(" inside a (...) title
        (f"[看](<{URL})", False),  # unclosed angle bracket
        (f'[看]({URL} "t" "u")', False),  # two titles
        (f'[看](https://example.com "{URL}")', False),  # URL only in the title
        (f"[a [b]({OTHER_URL}) c]({URL})", False),  # links cannot nest: the inner link wins
    ],
)
def test_fallback_link_detection(caption: str, ok: bool) -> None:
    assert has_fallback_link(caption, UUID) is ok


def test_autolink_rescue_is_not_an_inline_link() -> None:
    # Guards the parser itself: the inline form with trailing garbage is rejected, only the autolink remains.
    assert [(link.kind, link.dest) for link in inline_links(f"[看](<{URL}> x)")] == [("autolink", URL)]


def _doc(caption: str, *tail: str) -> str:
    return "\n\n".join(["## Demo", URL, caption, *tail]) + "\n"


@pytest.mark.parametrize(
    "doc, ok",
    [
        # Reference links resolve against definitions anywhere in the document.
        (_doc("[Watch the video][v].", f"[v]: {URL}"), True),
        (f"[v]: {URL}\n\n" + _doc("[Watch][v]"), True),  # definition before the embed
        (_doc("[Watch][]", f"[watch]: {URL}"), True),  # collapsed
        (_doc("Video not playing? [Watch].", f"[Watch]: {URL}"), True),  # shortcut
        (_doc("[Watch][V]", f"[v]: {URL}"), True),  # labels are case-insensitive
        (_doc("[Watch][my   video]", f"[My\tVideo]: {URL}"), True),  # internal whitespace collapses
        (_doc("[看][ẞ]", f"[ss]: {URL}"), True),  # Unicode case folding (ẞ folds to "ss")
        (_doc("[Watch][v]", f'[v]: {URL} "The demo"'), True),
        (_doc("[Watch][v]", f"[v]: <{URL}> 'The demo'"), True),
        (_doc("[Watch][v]", f"[v]:\n{URL}\n\"The demo\""), True),  # destination and title on their own lines
        (_doc("[Watch][v]", f"   [v]: {URL}"), True),  # up to three spaces of indent
        (_doc("[Watch][v]", f"[x]: {OTHER_URL}\n[v]: {URL}"), True),  # consecutive definitions
        (_doc("[Watch][v]", f"[v]: {URL}", f"[v]: {OTHER_URL}"), True),  # the first definition wins
        (_doc("[Watch][v]", f"[v]: {OTHER_URL}", f"[v]: {URL}"), False),
        (_doc("[Watch][" + "v" * 999 + "]", f"[{'v' * 999}]: {URL}"), True),  # longest legal label
        (_doc("[Watch][" + "v" * 1000 + "]", f"[{'v' * 1000}]: {URL}"), False),  # one past the limit
        (_doc("[Watch][v]"), False),  # undefined label
        (_doc("[Watch][nope]", f"[Watch]: {URL}"), False),  # full reference does not fall back to shortcut
        (_doc("![Watch][v]", f"[v]: {URL}"), False),  # reference image
        (_doc("[Watch][v]", f"```\n[v]: {URL}\n```"), False),  # definition inside code
        (_doc("[Watch][v]", f"    [v]: {URL}"), False),  # four spaces: indented code
        (_doc("[Watch][v]", f"text\n[v]: {URL}"), False),  # cannot interrupt a paragraph
        (_doc("[Watch][v]", f"[v]: {URL} trailing"), False),  # junk after the destination
        (_doc("[Watch][v]", "[v]:"), False),  # no destination
        (_doc("`[Watch][v]`", f"[v]: {URL}"), False),  # inside a code span
        # The caption is the first block that renders: definitions are skipped, code is not a caption.
        ("\n\n".join([URL, f"[v]: {URL}", "[Watch][v]"]) + "\n", True),
        (_doc(f"<p>Not playing? <a href=\"{URL}\">Watch</a></p>"), True),  # HTML block anchor
        (_doc(f"<div>\n[Watch]({URL})\n</div>"), False),  # markdown inside an HTML block is not parsed
        (_doc(f"```\n[Watch]({URL})\n```"), False),
        (_doc(f"    [Watch]({URL})"), False),
        ("\n\n".join([URL, "---", f"[Watch]({URL})"]) + "\n", False),  # the next block is a rule, not a caption
        (f"## Demo\n\n{URL}\n", False),  # nothing after the embed
    ],
)
def test_document_fallback_link(doc: str, ok: bool) -> None:
    embeds = github_video_embeds(doc)
    assert embeds, doc
    line_index, asset_id = embeds[0]
    assert video_has_fallback(doc, line_index, asset_id) is ok


@pytest.mark.parametrize(
    "raw, expected",
    [
        ("a\\*b", "a*b"),
        ("a\\qb", "a\\qb"),  # only ASCII punctuation is escapable
        ("&amp;&#35;&#x41;&copy;", "&#A©"),
        ("&notanentity;", "&notanentity;"),  # no HTML legacy prefix matching (&not...)
        ("&#0;&#x110000;&#xD800;", "\ufffd\ufffd\ufffd"),
        ("\\&amp;", "&amp;"),  # an escaped "&" starts no entity
    ],
)
def test_unescape_follows_commonmark(raw: str, expected: str) -> None:
    assert _unescape(raw) == expected


def test_local_media_ref_extraction() -> None:
    doc = (
        "![a](./docs/a.gif)\n"
        '![b](docs/b.png "title")\n'
        "![b2](docs/b2.png 'title')\n"
        "![b3](docs/b3.png (title))\n"
        "![b4](<docs/with space.png>)\n"
        "![b5](docs/e(1).png)\n"
        "[![b6](docs/badge.svg)](https://example.com)\n"
        "![b7][logo] and ![b8][]\n"
        "\\![not](docs/escaped.png)\n"
        "`![not](docs/in_span.png)`\n"
        "![c](https://example.com/c.png)\n"
        '<img src="./web/logo.svg" width="1">\n'
        '<source srcset="https://x/y.png">\n'
        '<!-- <img src="docs/commented.png"> -->\n'
        "\n"
        "[logo]: docs/logo.png\n"
        "[b8]: <docs/b8 ref.png>\n"
        "\n"
        '<p align="center"><img src="docs/block.png" alt=""><source srcset="docs/s1.png 1x, docs/s2.png 2x"></p>\n'
        "\n"
        "```\n![d](./docs/in_code.gif)\n```\n"
        "\n"
        "    ![e](./docs/indented.gif)\n"
    )
    assert local_media_refs(doc) == [
        "./docs/a.gif",
        "docs/b.png",
        "docs/b2.png",
        "docs/b3.png",
        "docs/with space.png",
        "docs/e(1).png",
        "docs/badge.svg",
        "docs/logo.png",
        "docs/b8 ref.png",
        "./web/logo.svg",
        "docs/block.png",
        "docs/s1.png",
        "docs/s2.png",
    ]


# --------------------------------------------------------------------------- repository gates


def _read(name: str) -> str:
    return (REPO_ROOT / name).read_text(encoding="utf-8")


@pytest.mark.parametrize("readme", READMES)
def test_readme_demo_video_embeds_and_degrades(readme: str) -> None:
    text = _read(readme)
    embeds = github_video_embeds(text)
    assert len(embeds) == 1, f"{readme}: expected exactly one standalone demo video, got {embeds}"
    line_index, asset_id = embeds[0]
    assert video_has_fallback(text, line_index, asset_id), (
        f"{readme}: the demo video needs a caption with a link to the video for PyPI/npm/crates.io/offline readers"
    )
    # Every other mention of an asset URL must be the same recording.
    assert set(_ASSET_URL_RE.findall(text)) == {asset_id}


def test_readmes_embed_the_same_demo_video() -> None:
    ids = {name: [aid for _, aid in github_video_embeds(_read(name))] for name in READMES}
    assert ids["README.md"] == ids["README_ZH.md"], ids


@pytest.mark.parametrize("readme", READMES)
def test_readme_local_media_exists(readme: str) -> None:
    missing = [ref for ref in local_media_refs(_read(readme)) if not (REPO_ROOT / ref).is_file()]
    assert not missing, f"{readme} references missing local media: {missing}"
