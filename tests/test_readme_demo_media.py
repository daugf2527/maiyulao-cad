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
_MD_IMAGE_RE = re.compile(r"!\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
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


def has_fallback_link(caption: str, asset_id: str) -> bool:
    """A markdown link whose target is the same asset URL, so non-GitHub renderers can still reach it."""
    url = f"https://github.com/user-attachments/assets/{asset_id}"
    return re.search(r"\[[^\]]+\]\(" + re.escape(url) + r"\)", caption) is not None and not caption.startswith(url)


def local_media_refs(text: str) -> list[str]:
    """Relative paths of images referenced by markdown or HTML, outside fenced code."""
    body = "\n".join(_strip_fenced_code(text))
    refs: list[str] = []
    for raw in _MD_IMAGE_RE.findall(body) + _HTML_IMG_RE.findall(body):
        for candidate in raw.split(","):
            path = candidate.strip().split(" ")[0]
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
    ],
)
def test_fallback_link_detection(caption: str, ok: bool) -> None:
    assert has_fallback_link(caption, UUID) is ok


def test_local_media_ref_extraction() -> None:
    doc = (
        "![a](./docs/a.gif)\n"
        '![b](docs/b.png "title")\n'
        "![c](https://example.com/c.png)\n"
        '<img src="./web/logo.svg" width="1">\n'
        '<source srcset="https://x/y.png">\n'
        "```\n![d](./docs/in_code.gif)\n```\n"
    )
    assert local_media_refs(doc) == ["./docs/a.gif", "docs/b.png", "./web/logo.svg"]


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
