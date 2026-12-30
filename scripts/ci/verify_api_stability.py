#!/usr/bin/env python3
"""cad_eval / CLI / MCP 公开接口稳定性与弃用门禁（Refs #1213）。

政策见 ``docs/api_stability.md``，登记表是 ``docs/api_surface.json``。本门禁只读源码与文档，
不需要编译，逐项核对：

* 接口面：``compiler_host/mod.rs`` 的 ``CAD_PUBLIC_EXPORTS``（``cad.*``）、主程序 ``enum Commands``
  中未隐藏的子命令（CLI 动词）、``mcp_tool_definitions()`` 列出的 MCP 工具，必须与登记表中
  stable / experimental / deprecated 三类一一对应。新增公开接口要先登记；稳定接口不能直接消失，
  只能先弃用、到公告的大版本再移除并转入 ``removed``。
* 版本联动：弃用条目的 ``removal`` 必须是 ``since`` 之后的大版本 ``X.0.0``；稳定接口只能在大版本
  移除；当前版本取自 ``rust/cadpeek_rs/Cargo.toml``（与 ``sync_versions.py`` 同一读取函数）。
* ``cad.dts()``：顶层导出的 ``@deprecated`` 标注与登记表互相对应，所有 ``@deprecated`` 都写明
  ``since`` 与 ``removal`` 版本。
* CHANGELOG：弃用与移除条目在对应版本小节（未发布的写在 ``[Unreleased]``）中被点名，移除所在
  小节带破坏性变更标记。门禁只读 CHANGELOG，不改写它。
* 面向 AI 的文档（SKILL、llms-install、README）：``cad.<name>(`` 必须是现存导出；已移除接口只能
  出现在写明“已移除 / removed”或移除版本号的迁移说明行里。

用法::

    python3 scripts/ci/verify_api_stability.py [--repo DIR]
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from sync_versions import SEMVER_RE, _read_toml_package_version, _semver_tuple  # noqa: E402

REPO = Path(__file__).resolve().parents[2]
SURFACE = "docs/api_surface.json"
HOST_SRC = "rust/cadpeek_rs/src/compiler_host/mod.rs"
DTS = "scripts/eval/agent_ab/compiler.d.ts"
CLI_SRC = "rust/cadpeek_rs/src/bin/cadpeek_rs.rs"
MCP_SRC = "rust/cadpeek_rs/src/mcp_stdio.rs"
CARGO = "rust/cadpeek_rs/Cargo.toml"
CHANGELOG = "CHANGELOG.md"
RUST_ROOT = "rust"
AGENT_DOCS = (
    "skills/maiyulao-cad/SKILL.md",
    "skills/maiyulao-cad/references/qto-workflow.md",
    "llms-install.md",
    "README.md",
    "README_ZH.md",
)
CODE_KINDS = ("cad_export", "cli_verb", "mcp_tool")
ALL_KINDS = (*CODE_KINDS, "cli_flag", "output_field")
TIERS = ("stable", "experimental", "internal")
RETIRED_MARKER = re.compile(r"(?i)\b(?:removed|retired)\b|已移除|移除|下线|退役")
BREAKING_MARKER = re.compile(r"(?i)\bbreaking\b|破坏性|升级前请检查")
DEPRECATED_TAG = re.compile(r"@deprecated\b([^\n]*)")
TAG_SINCE = re.compile(r"\bsince\s+v?(\d+\.\d+\.\d+)")
TAG_REMOVAL = re.compile(r"\bremoval\s+v?(\d+\.\d+\.\d+)")


class GateError(Exception):
    """源码结构变化到门禁无法定位接口面时抛出，按门禁失败处理。"""


def _read(root: Path, rel: str) -> str:
    path = root / rel
    if not path.is_file():
        raise GateError(f"缺少文件 {rel}")
    return path.read_text(encoding="utf-8")


def _block_after(text: str, header: str, rel: str) -> str:
    """返回 ``header`` 之后到第一处顶格 ``}`` 之间的正文。"""
    m = re.search(header, text, re.M)
    if not m:
        raise GateError(f"{rel} 中找不到 `{header}`")
    end = re.search(r"(?m)^\}", text[m.end():])
    if not end:
        raise GateError(f"{rel} 中 `{header}` 没有结束的 `}}`")
    return text[m.end(): m.end() + end.start()]


def code_cad_exports(root: Path) -> set[str]:
    text = _read(root, HOST_SRC)
    m = re.search(r"const CAD_PUBLIC_EXPORTS: &\[&str\] = &\[(.*?)\];", text, re.S)
    if not m:
        raise GateError(f"{HOST_SRC} 中找不到 CAD_PUBLIC_EXPORTS")
    return set(re.findall(r'"([^"]+)"', m.group(1)))


def _kebab(name: str) -> str:
    return re.sub(r"(?<!^)(?=[A-Z])", "-", name).lower()


def code_cli_verbs(root: Path) -> set[str]:
    """``enum Commands`` 中未带 ``#[command(hide = true)]`` 的子命令（clap 默认 kebab-case）。"""
    body = _block_after(_read(root, CLI_SRC), r"^enum Commands \{", CLI_SRC)
    verbs: set[str] = set()
    hidden = False
    rename: str | None = None
    for line in body.splitlines():
        attr = re.match(r"^    #\[command\((.*)", line)
        if attr:
            hidden = hidden or bool(re.search(r"\bhide\s*=\s*true", attr.group(1)))
            named = re.search(r'\bname\s*=\s*"([^"]+)"', attr.group(1))
            rename = named.group(1) if named else rename
            continue
        variant = re.match(r"^    ([A-Z][A-Za-z0-9]*)\s*(?:[({,]|$)", line)
        if variant:
            if not hidden:
                verbs.add(rename or _kebab(variant.group(1)))
            hidden, rename = False, None
    if not verbs:
        raise GateError(f"{CLI_SRC} 的 enum Commands 中没有解析到子命令")
    return verbs


def code_mcp_tools(root: Path) -> set[str]:
    body = _block_after(_read(root, MCP_SRC), r"^pub fn mcp_tool_definitions\(\) -> Value \{", MCP_SRC)
    tools = set(re.findall(r'(?:\[|\},)\s*\{\s*"name":\s*"([^"]+)"', body))
    if not tools:
        raise GateError(f"{MCP_SRC} 的 mcp_tool_definitions() 中没有解析到工具")
    return tools


def code_has_literal(root: Path, literal: str) -> bool:
    needle = f'"{literal}"'
    return any(needle in p.read_text(encoding="utf-8", errors="replace") for p in (root / RUST_ROOT).rglob("*.rs"))


def _changelog_sections(text: str) -> dict[str, str]:
    sections: dict[str, str] = {}
    heads = list(re.finditer(r"(?m)^## \[([^\]]+)\]", text))
    for i, h in enumerate(heads):
        end = heads[i + 1].start() if i + 1 < len(heads) else len(text)
        sections[h.group(1)] = text[h.end():end]
    return sections


def _doc_tokens(entry: dict) -> list[str]:
    if entry.get("doc_tokens"):
        return list(entry["doc_tokens"])
    kind, name = entry["kind"], entry["name"]
    return {"cad_export": [f"cad.{name}"], "cli_verb": [f"maiyulao-cad {name}"]}.get(kind, [name])


def _check_entry_schema(entry: dict, bucket: str, errors: list[str]) -> bool:
    label = f"{bucket} {entry.get('kind')}:{entry.get('name')}"
    if entry.get("kind") not in ALL_KINDS or not entry.get("name"):
        errors.append(f"[API-SURFACE-SCHEMA] {label}: kind 必须是 {ALL_KINDS} 之一且 name 非空")
        return False
    fields = ("since", "removal") if bucket == "deprecated" else ("version",)
    for key in (*fields, "replacement", "changelog_ref"):
        if not str(entry.get(key, "")).strip():
            errors.append(f"[API-SURFACE-SCHEMA] {label}: 缺少 `{key}`")
            return False
    for key in fields:
        if not SEMVER_RE.match(entry[key]):
            errors.append(f"[API-SURFACE-SCHEMA] {label}: `{key}`={entry[key]!r} 不是语义化版本")
            return False
    if bucket == "deprecated":
        since, removal = _semver_tuple(entry["since"]), _semver_tuple(entry["removal"])
        if removal[1:] != (0, 0) or removal[0] <= since[0]:
            errors.append(
                f"[API-DEPRECATION-WINDOW] {label}: removal {entry['removal']} 必须是 since {entry['since']} 之后的大版本 X.0.0"
            )
            return False
    elif entry.get("tier", "stable") not in TIERS:
        errors.append(f"[API-SURFACE-SCHEMA] {label}: tier 必须是 {TIERS} 之一")
        return False
    elif entry.get("tier", "stable") == "stable" and _semver_tuple(entry["version"])[1:] != (0, 0):
        errors.append(f"[API-BREAKING-MINOR] {label}: 稳定接口只能在大版本 X.0.0 移除，实际 {entry['version']}")
        return False
    return True


def _check_changelog(entry: dict, version: str, current: tuple[int, int, int], sections: dict[str, str],
                     breaking: bool, errors: list[str]) -> None:
    key = "Unreleased" if _semver_tuple(version) > current else version
    body = sections.get(key)
    label = f"{entry['kind']}:{entry['name']}"
    if body is None:
        errors.append(f"[API-CHANGELOG] {label}: CHANGELOG 没有 [{key}] 小节")
    elif entry["changelog_ref"] not in body:
        errors.append(f"[API-CHANGELOG] {label}: CHANGELOG [{key}] 未点名 `{entry['changelog_ref']}`，请写明变更与迁移路径")
    elif breaking and not BREAKING_MARKER.search(body):
        errors.append(f"[API-CHANGELOG] {label}: CHANGELOG [{key}] 缺少破坏性变更标记（Breaking / 升级前请检查调用方式）")


def _check_dts(root: Path, deprecated: dict[str, dict], errors: list[str]) -> None:
    dts = _read(root, DTS)
    for m in DEPRECATED_TAG.finditer(dts):
        tail = m.group(1)
        if not (TAG_SINCE.search(tail) and TAG_REMOVAL.search(tail)):
            line = dts.count("\n", 0, m.start()) + 1
            errors.append(f"[API-DTS-DEPRECATED] {DTS}:{line}: @deprecated 需写成 `@deprecated since X.Y.Z, removal N.0.0; use ...`")
    tagged: dict[str, str] = {}
    decl = re.compile(r"(?ms)/\*\*((?:(?!\*/).)*)\*/\s*\n  (?:function|class|const)\s+(\w+)")
    for m in decl.finditer(dts):
        tag = DEPRECATED_TAG.search(m.group(1))
        if tag:
            tagged[m.group(2)] = tag.group(1)
    for name, tail in tagged.items():
        entry = deprecated.get(name)
        if entry is None:
            errors.append(f"[API-DTS-DEPRECATED] cad.{name} 在 cad.dts() 标了 @deprecated，但 {SURFACE} 未登记弃用")
            continue
        since, removal = TAG_SINCE.search(tail), TAG_REMOVAL.search(tail)
        if since and removal and (since.group(1), removal.group(1)) != (entry["since"], entry["removal"]):
            errors.append(f"[API-DTS-DEPRECATED] cad.{name}: cad.dts() 与 {SURFACE} 的 since/removal 不一致")
    for name in deprecated:
        if name not in tagged:
            errors.append(f"[API-DTS-DEPRECATED] cad.{name} 已登记弃用，但 cad.dts() 的声明上没有 @deprecated 标注")


def _check_docs(root: Path, known_exports: set[str], removed: list[dict], errors: list[str]) -> None:
    for rel in AGENT_DOCS:
        path = root / rel
        if not path.is_file():
            continue
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            for name in re.findall(r"\bcad\.([A-Za-z_]\w*)\s*\(", line):
                if name not in known_exports:
                    errors.append(f"[API-DOC-SYNC] {rel}:{lineno}: `cad.{name}(` 不是现存的 cad 导出")
            for entry in removed:
                for token in _doc_tokens(entry):
                    pattern = rf"(?<![\w.-]){re.escape(token)}(?![\w-])"
                    if re.search(pattern, line) and not (RETIRED_MARKER.search(line) or entry["version"] in line):
                        errors.append(
                            f"[API-DOC-SYNC] {rel}:{lineno}: `{token}` 已于 {entry['version']} 移除；"
                            f"改用 {entry['replacement']}，或在同一行注明已移除及版本"
                        )


def check(root: Path = REPO) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    notices: list[str] = []
    try:
        surface = json.loads(_read(root, SURFACE))
        current = _semver_tuple(_read_toml_package_version(root / CARGO))
        code = {
            "cad_export": code_cad_exports(root),
            "cli_verb": code_cli_verbs(root),
            "mcp_tool": code_mcp_tools(root),
        }
        sections = _changelog_sections(_read(root, CHANGELOG))
    except (GateError, ValueError, json.JSONDecodeError) as exc:
        return [f"[API-GATE-INPUT] {exc}"], notices

    deprecated = [e for e in surface.get("deprecated", []) if _check_entry_schema(e, "deprecated", errors)]
    removed = [e for e in surface.get("removed", []) if _check_entry_schema(e, "removed", errors)]
    seen: dict[tuple[str, str], str] = {}

    def register(kind: str, name: str, bucket: str) -> None:
        if (kind, name) in seen:
            errors.append(f"[API-SURFACE-SCHEMA] {kind}:{name} 同时登记在 {seen[(kind, name)]} 和 {bucket}")
        seen[(kind, name)] = bucket

    for bucket in ("stable", "experimental"):
        for kind, names in surface.get(bucket, {}).items():
            if kind not in CODE_KINDS:
                errors.append(f"[API-SURFACE-SCHEMA] {bucket}.{kind}: 只支持 {CODE_KINDS}")
                continue
            for name in names:
                register(kind, name, bucket)
    for bucket, entries in (("deprecated", deprecated), ("removed", removed)):
        for e in entries:
            register(e["kind"], e["name"], bucket)

    for (kind, name), bucket in sorted(seen.items()):
        present = name in code[kind] if kind in code else (
            code_has_literal(root, name) if kind == "output_field" else bucket != "removed"
        )
        if bucket == "stable" and not present:
            errors.append(f"[API-STABLE-REMOVED] {kind}:{name} 是稳定接口却已从代码消失：先按弃用流程公告，到公告的大版本再移除")
        elif bucket == "experimental" and not present:
            errors.append(f"[API-SURFACE-STALE] 实验接口 {kind}:{name} 已不在代码中，请在 {SURFACE} 把它移入 removed（tier=experimental）")
        elif bucket == "deprecated":
            entry = next(e for e in deprecated if (e["kind"], e["name"]) == (kind, name))
            due = current >= _semver_tuple(entry["removal"])
            if not present and not due:
                errors.append(f"[API-REMOVED-EARLY] {kind}:{name} 公告 {entry['removal']} 才可移除，当前版本已删除")
            elif not present:
                errors.append(f"[API-SURFACE-STALE] {kind}:{name} 已移除，请在 {SURFACE} 把它从 deprecated 移入 removed")
            elif due:
                notices.append(f"[API-REMOVAL-DUE] {kind}:{name} 已到公告的移除版本 {entry['removal']}，可在本大版本移除")
        elif bucket == "removed" and kind in code and present:
            errors.append(f"[API-SURFACE-STALE] {kind}:{name} 登记为已移除，但代码仍公开它")
    for kind, names in code.items():
        for name in sorted(names):
            if (kind, name) not in seen:
                errors.append(f"[API-UNREGISTERED] 新公开接口 {kind}:{name} 未登记：在 {SURFACE} 的 stable 或 experimental 中声明")

    for e in deprecated:
        _check_changelog(e, e["since"], current, sections, False, errors)
    for e in removed:
        _check_changelog(e, e["version"], current, sections, e.get("tier", "stable") == "stable", errors)
    _check_dts(root, {e["name"]: e for e in deprecated if e["kind"] == "cad_export"}, errors)
    _check_docs(root, code["cad_export"], removed, errors)
    return errors, notices


def main() -> int:
    ap = argparse.ArgumentParser(description="cad_eval 公开接口稳定性与弃用门禁（#1213）")
    ap.add_argument("--repo", type=Path, default=REPO)
    args = ap.parse_args()
    errors, notices = check(args.repo.resolve())
    for n in notices:
        print(n)
    if errors:
        print(f"API STABILITY GATE FAILED ({len(errors)} violations):", file=sys.stderr)
        for e in errors:
            print(f"  - {e}", file=sys.stderr)
        return 1
    print("API STABILITY GATE PASSED (0 violations)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
