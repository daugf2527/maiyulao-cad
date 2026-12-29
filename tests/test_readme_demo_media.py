"""PR #982 / Issue #981: README demo video embed and local media references.

GitHub only turns a ``user-attachments`` asset URL into an inline video player when
the URL is a paragraph of its own. Every other place README.md ships to (PyPI
``long_description``, crates.io, npm, the release zip) renders it as bare text, so
each embed must be followed by a caption that says what the video shows and links
to it. Both READMEs must embed the same recording, and every local image they
reference must exist on disk.
"""
from __future__ import annotations

import re
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
READMES = ("README.md", "README_ZH.md")

_ASSET_URL_RE = re.compile(
    r"https://github\.com/user-attachments/assets/"
    r"(?P<id>[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})"
)
_FENCE_RE = re.compile(r"^ {0,3}(`{3,}|~{3,})")
# Opening of an inline link or image: optional ``!``, then link text with backslash escapes and
# at most one level of nested brackets. The ``(...)`` tail is parsed by ``_parse_link_tail``.
_LINK_OPEN_RE = re.compile(r"(?<!\\)(?P<bang>!?)\[(?P<label>(?:[^\[\]\\]|\\.|\[(?:[^\[\]\\]|\\.)*\])*)\]\(")
_ASCII_PUNCT = set("!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~")
_TITLE_CLOSE = {'"': '"', "'": "'", "(": ")"}
_HTML_IMG_RE = re.compile(r"<(?:img|source)\b[^>]*?\b(?:src|srcset)=\"([^\"]+)\"", re.IGNORECASE)


def _strip_fenced_code(text: str) -> list[str]:
    """Return the lines of ``text`` with fenced code blocks blanked out (line count kept)."""
    out: list[str] = []
    fence: str | None = None
    for line in text.splitlines():
        m = _FENCE_RE.match(line)
        if fence is None and m:
            fence = m.group(1)[0] * len(m.group(1))
            out.append("")
            continue
        if fence is not None:
            if line.strip().startswith(fence) and line.strip().strip(fence[0]) == "":
                fence = None
            out.append("")
            continue
        out.append(line)
    return out


def github_video_embeds(text: str) -> list[tuple[int, str]]:
    """(0-based line index, asset id) of every asset URL GitHub renders as a video player."""
    lines = _strip_fenced_code(text)
    embeds: list[tuple[int, str]] = []
    for i, line in enumerate(lines):
        if line.startswith("    ") or line.startswith("\t"):
            continue  # indented code block
        m = _ASSET_URL_RE.fullmatch(line.strip())
        if not m:
            continue
        prev_blank = i == 0 or not lines[i - 1].strip()
        next_blank = i + 1 >= len(lines) or not lines[i + 1].strip()
        if prev_blank and next_blank:
            embeds.append((i, m.group("id")))
    return embeds


def caption_after(text: str, line_index: int) -> str:
    """The first non-blank paragraph after ``line_index`` (joined into one string)."""
    lines = _strip_fenced_code(text)
    i = line_index + 1
    while i < len(lines) and not lines[i].strip():
        i += 1
    para: list[str] = []
    while i < len(lines) and lines[i].strip():
        para.append(lines[i].strip())
        i += 1
    return " ".join(para)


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


def _unescape(raw: str) -> str:
    """Resolve CommonMark backslash escapes (only ASCII punctuation is escapable)."""
    return re.sub(r"\\(.)", lambda m: m.group(1) if m.group(1) in _ASCII_PUNCT else m.group(0), raw)


def _parse_link_tail(s: str, i: int) -> tuple[str, int] | None:
    """Parse an inline link tail ``(destination "title")`` starting at ``s[i] == "("``.

    Follows CommonMark 0.31.2 section 6.3: the destination is ``<...>`` (no line ending, no
    unescaped ``<``/``>``) or a run of non-space, non-control characters with balanced
    parentheses; the optional title is ``"..."``, ``'...'`` or ``(...)``, must be separated from
    the destination by whitespace, and may contain backslash escapes. Returns the unescaped
    destination and the index just past ``)``, or ``None`` when the text is not a link tail.
    """
    assert s[i] == "("
    i = _skip_ws(s, i + 1)
    if i < len(s) and s[i] == "<":
        j = i + 1
        while j < len(s) and s[j] not in "<>\n":
            j += 2 if s[j] == "\\" and j + 1 < len(s) else 1
        if j >= len(s) or s[j] != ">":
            return None
        dest, i = s[i + 1 : j], j + 1
    else:
        j, depth = i, 0
        while j < len(s):
            c = s[j]
            if c == "\\" and j + 1 < len(s) and s[j + 1] in _ASCII_PUNCT:
                j += 2
                continue
            if c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F:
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
        dest, i = s[i:j], j
    k = _skip_ws(s, i)
    if k < len(s) and s[k] in _TITLE_CLOSE and k > i:
        close, j = _TITLE_CLOSE[s[k]], k + 1
        while j < len(s) and s[j] != close:
            if s[k] == "(" and s[j] == "(":
                return None  # an unescaped "(" is not allowed inside a (...) title
            j += 2 if s[j] == "\\" and j + 1 < len(s) else 1
        if j >= len(s):
            return None
        k = _skip_ws(s, j + 1)
    if k >= len(s) or s[k] != ")":
        return None
    return _unescape(dest), k + 1


def inline_links(text: str) -> list[tuple[bool, str, str]]:
    """(is_image, link text, destination) of every CommonMark inline link or image in ``text``."""
    out: list[tuple[bool, str, str]] = []
    pos = 0
    while (m := _LINK_OPEN_RE.search(text, pos)) is not None:
        tail = _parse_link_tail(text, m.end() - 1)
        if tail is None:
            pos = m.start() + 1
            continue
        out.append((m.group("bang") == "!", m.group("label"), tail[0]))
        # Resume just past "[" so an image nested in link text (a linked badge) is found too.
        pos = m.start() + len(m.group("bang")) + 1
    return out


def has_fallback_link(caption: str, asset_id: str) -> bool:
    """A markdown link (not an image) whose target is the same asset URL, so non-GitHub renderers can still reach it."""
    url = f"https://github.com/user-attachments/assets/{asset_id}"
    if caption.startswith(url):
        return False
    return any(not is_image and label.strip() and dest == url for is_image, label, dest in inline_links(caption))


def local_media_refs(text: str) -> list[str]:
    """Relative paths of images referenced by markdown or HTML, outside fenced code."""
    body = "\n".join(_strip_fenced_code(text))
    refs: list[str] = []
    md = [(dest, False) for is_image, _, dest in inline_links(body) if is_image]
    html = [(raw, True) for raw in _HTML_IMG_RE.findall(body)]
    for raw, is_srcset in md + html:
        # Only HTML ``srcset`` is a comma list of "url descriptor"; a markdown destination is one path.
        for candidate in raw.split(",") if is_srcset else [raw]:
            path = candidate.strip().split(" ")[0] if is_srcset else candidate.strip()
            if not path or re.match(r"^[a-z][a-z0-9+.-]*:", path, re.IGNORECASE) or path.startswith("#"):
                continue
            refs.append(path.split("#")[0].split("?")[0])
    return refs


# --------------------------------------------------------------------------- parser unit cases

UUID = "04b0af93-0294-40e9-92b3-a1fdfdd9d2da"
URL = f"https://github.com/user-attachments/assets/{UUID}"


@pytest.mark.parametrize(
    "doc, expected",
    [
        (f"# T\n\n{URL}\n\ntext\n", [(2, UUID)]),
        (f"{URL}", [(0, UUID)]),  # whole document, no surrounding lines
        (f"\n{URL}   \n", [(1, UUID)]),  # trailing whitespace still embeds
        (f"See {URL} for the demo.\n", []),  # inline in a sentence: plain link
        (f"[demo]({URL})\n", []),  # markdown link: plain link
        (f"intro\n{URL}\n", []),  # glued to the previous paragraph
        (f"\n    {URL}\n", []),  # indented code block
        (f"```\n{URL}\n```\n", []),  # fenced code
        (f"~~~md\n\n{URL}\n\n~~~\n", []),  # tilde fence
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
        (f"[Watch](https://github.com/user-attachments/assets/{'0' * 8}-0000-0000-0000-{'0' * 12})", False),
        (f"[Watch]({URL}/x)", False),
        # CommonMark link titles and angle-bracket destinations are still the same link.
        (f'[看]({URL} "t")', True),
        (f"[看]({URL} 't')", True),
        (f"[看]({URL} (t))", True),
        (f'[看]({URL}\t"含 \\"引号\\" 的标题")', True),
        (f"[看](<{URL}>)", True),
        (f'[看](<{URL}> "t")', True),
        (f'[看]( {URL}  "t"  )', True),
        (f"[看 [视频]]({URL})", True),  # nested brackets in the link text
        (f"开头 [demo]({URL}) 结尾", True),
        # Not links to the asset, or not links at all.
        (f"![看]({URL})", False),  # an image is not a fallback link (broken image off GitHub)
        (f'![看]({URL} "t")', False),
        (f"[]({URL})", False),  # empty link text: nothing to click
        (f"\\[看]({URL})", False),  # escaped bracket: literal text
        (f'[看]({URL}"t")', False),  # title must be separated by whitespace
        (f'[看]({URL} "t)', False),  # unterminated title
        (f"[看]({URL} 't\")", False),  # mismatched title quotes
        (f"[看]({URL} (t(x)))", False),  # unescaped "(" inside a (...) title
        (f"[看](<{URL}> x)", False),  # trailing garbage after the destination
        (f"[看](<{URL})", False),  # unclosed angle bracket
        (f'[看]({URL} "t" "u")', False),  # two titles
        (f'[看](https://example.com "{URL}")', False),  # URL only in the title
    ],
)
def test_fallback_link_detection(caption: str, ok: bool) -> None:
    assert has_fallback_link(caption, UUID) is ok


def test_local_media_ref_extraction() -> None:
    doc = (
        "![a](./docs/a.gif)\n"
        '![b](docs/b.png "title")\n'
        "![b2](docs/b2.png 'title')\n"
        "![b3](docs/b3.png (title))\n"
        "![b4](<docs/with space.png>)\n"
        "![b5](docs/e(1).png)\n"
        "[![b6](docs/badge.svg)](https://example.com)\n"
        "\\![not](docs/escaped.png)\n"
        "![c](https://example.com/c.png)\n"
        '<img src="./web/logo.svg" width="1">\n'
        '<source srcset="https://x/y.png">\n'
        "```\n![d](./docs/in_code.gif)\n```\n"
    )
    assert local_media_refs(doc) == [
        "./docs/a.gif",
        "docs/b.png",
        "docs/b2.png",
        "docs/b3.png",
        "docs/with space.png",
        "docs/e(1).png",
        "docs/badge.svg",
        "./web/logo.svg",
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
    caption = caption_after(text, line_index)
    assert has_fallback_link(caption, asset_id), (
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
