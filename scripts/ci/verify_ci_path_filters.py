#!/usr/bin/env python3
"""校验 ``ci.yml`` 的 ``rust`` 路径过滤覆盖 Rust 构建与测试读取的全部仓库外部输入（Refs #797）。

``changes`` job 用 ``dorny/paths-filter`` 决定 PR 是否运行 Rust 测试与构建。Rust 代码会读取
``rust/`` 之外的受跟踪文件（``include_str!``、``#[path]``、测试里 ``CARGO_MANIFEST_DIR``
拼出的 fixture 路径、Cargo 清单的 ``path`` 键等）；这些文件若不在 ``rust`` 过滤内，只改它们的
PR 会跳过 Rust checks。手写清单会随新增测试漂移，因此本门禁从源码推导输入集合并逐文件比对。

推导规则（只依赖标准库）：

* ``rust/`` 下每个 ``.rs`` 文件中的普通字符串字面量：

  - 以 ``../`` 开头：分别相对该文件目录（``include_str!``/``include_bytes!``/``#[path]``
    的语义）和所属 crate 的清单目录（``env!("CARGO_MANIFEST_DIR")`` 拼接的语义）解析；
  - 其余含 ``/`` 的字面量：相对仓库根解析（测试先求仓库根再 ``join`` 的写法）；
  - ``format!`` 占位符 ``{`` 之后的部分截掉，按其所在目录处理。

  解析结果只有命中受跟踪文件或含受跟踪文件的目录时才算输入；不存在的路径、未入库的路径
  （如 ``web/dist``）和仓库根本身不算。这是保守的上界：误把字面量当输入只会多触发 CI，
  不会漏跑。
* ``rust/`` 下每个 ``Cargo.toml`` 中参与编译的路径：任意表里的 ``path``、``package.build``、
  ``workspace.members``/``default-members``。``readme``、``license-file``、``include``、
  ``exclude`` 只影响 ``cargo package``/``publish``，不参与构建与测试，单独列出、不要求覆盖。
* Cargo 分层配置与 rustup 覆盖文件：从各清单目录向上到仓库根的 ``.cargo/config.toml``、
  ``.cargo/config``、``rust-toolchain.toml``、``rust-toolchain``。

``rust`` 过滤按 ``dorny/paths-filter`` 的真实语义求值（见 ``paths_filter_semantics.py``）：
picomatch（``dot: true``）glob 的取反、``{}``、``[]``、``()``/扩展 glob、开头的 ``/`` 等写法、
状态规则、YAML 锚点与 ``predicate-quantifier`` 都按原意计算。一个输入只有在**所有**变更
状态下都必然触发过滤才算覆盖；``rust/`` 内的 ``.rs``、Cargo 清单/锁文件与被引用文件同样
逐个检查，因此取反排除（如 ``!rust/**/tests/**``）误伤 Rust 输入也会被抓到。对 picomatch
2.x/4.x 结果不一致或依赖 picomatch 怪癖、无法精确判定的 glob，只有当它影响某个输入的
结论时才失败，并逐条给出原因，不会因为 glob 合法却少见而整段崩溃。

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
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from typing import Iterable, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))
from paths_filter_semantics import (  # noqa: E402
    FilterSyntaxError,
    Glob,
    PathsFilterConfig,
    Rule,
    covers,
    dead_globs,
    parse_paths_filter,
    unknown_globs,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_WORKFLOW = ".github/workflows/ci.yml"
DEFAULT_FILTER = "rust"
RUST_ROOT = "rust"

# Cargo 清单中只影响打包（cargo package / publish）的键，不参与编译与测试。
PACKAGING_ONLY_KEYS = frozenset({"readme", "license-file", "include", "exclude"})
# rust/ 内必然参与构建与测试的文件：源码、清单与锁文件。
RUST_SOURCE_SUFFIXES = (".rs",)
RUST_MANIFEST_NAMES = ("Cargo.toml", "Cargo.lock")
# Cargo 分层配置与 rustup 工具链覆盖文件，从清单目录向上逐级查找。
ANCESTOR_CONFIG_FILES = (
    ".cargo/config.toml",
    ".cargo/config",
    "rust-toolchain.toml",
    "rust-toolchain",
)

_STRING_LITERAL = re.compile(r'(?<![A-Za-z0-9_#])"((?:[^"\\\n]|\\.)*)"')
# include_str!/include_bytes!/#[path] 的字面量总是相对所在文件目录，可以不含 ``/``。
_FILE_RELATIVE_LITERAL = re.compile(
    r'(?:\binclude_(?:str|bytes)!\s*\(\s*|#\s*\[\s*path\s*=\s*)"((?:[^"\\\n]|\\.)*)"'
)

# 工作流过滤块缺失、过滤名不存在或 YAML 本身不合法（dorny/paths-filter 运行时同样失败）。
FilterError = FilterSyntaxError


@dataclass(frozen=True)
class ExternalInput:
    path: str  # 仓库相对 POSIX 路径（受跟踪文件）
    origin: str  # 引用位置，如 rust/cadpeek_rs/tests/x.rs:12


@dataclass(frozen=True)
class Verdict:
    item: ExternalInput
    statuses: tuple[Optional[str], ...]  # 未必然触发过滤的变更状态（None = statusMap 之外）


@dataclass
class Report:
    inputs: list[ExternalInput] = field(default_factory=list)  # rust/ 之外的输入
    internal: list[ExternalInput] = field(default_factory=list)  # rust/ 之内的输入
    packaging_only: list[tuple[str, str]] = field(default_factory=list)
    uncovered: list[Verdict] = field(default_factory=list)  # 确定不触发
    unproven: list[Verdict] = field(default_factory=list)  # 无法证明触发
    unknown_globs: list[Glob] = field(default_factory=list)
    dead_globs: list[str] = field(default_factory=list)
    quantifier: str = "some"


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
            return []  # 仓库根是拼接基准，不是输入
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


# --------------------------------------------------------------------------- gate


def collect_external_inputs(
    tracked: TrackedTree,
    read_text,
    rust_root: str = RUST_ROOT,
) -> Report:
    report = Report()
    manifests = {f for f in tracked.files if is_under(f, rust_root) and f.endswith("Cargo.toml")}
    seen: set[str] = set()

    def add(candidate: str, origin: str) -> None:
        if candidate == rust_root:
            return  # 与仓库根一样，rust/ 本身只是拼接基准（如 tests 里的 "../.."），不是输入
        for f in tracked.resolve(candidate):
            if f in seen:
                continue
            seen.add(f)
            target = report.internal if is_under(f, rust_root) else report.inputs
            target.append(ExternalInput(f, origin))

    for rel in tracked.files:
        name = PurePosixPath(rel).name
        if is_under(rel, rust_root) and (rel.endswith(RUST_SOURCE_SUFFIXES) or name in RUST_MANIFEST_NAMES):
            add(rel, "rust source/manifest")

    for rel in tracked.files:
        if not is_under(rel, rust_root) or not rel.endswith(".rs"):
            continue
        text = read_text(rel)
        mdir = manifest_dir_for(rel, manifests)
        for lineno, line in enumerate(text.splitlines(), 1):
            if '"' not in line or ("/" not in line and "include_" not in line and "path" not in line):
                continue
            for cand in scan_rust_literals(rel, line, mdir):
                add(cand, f"{rel}:{lineno}")

    manifest_dirs = []
    for rel in sorted(manifests):
        manifest_dirs.append(PurePosixPath(rel).parent)
        build_paths, packaging = scan_manifest(rel, read_text(rel))
        for cand in build_paths:
            add(cand, rel)
        for key, cand in packaging:
            if not is_under(cand, rust_root):
                report.packaging_only.append((key, cand))

    for cand in ancestor_configs(manifest_dirs):
        add(cand, "cargo/rustup ancestor config")
    return report


def collect_repo_inputs(repo: Path, tracked_files: list[str] | None = None) -> Report:
    tracked = TrackedTree(tracked_files if tracked_files is not None else git_tracked_files(repo))
    return collect_external_inputs(
        tracked, lambda rel: (repo / rel).read_text(encoding="utf-8", errors="replace")
    )


def load_filter(workflow_text: str, filter_name: str) -> tuple[PathsFilterConfig, list[Rule]]:
    config = parse_paths_filter(workflow_text)
    if filter_name not in config.rules:
        raise FilterError(f"path filter {filter_name!r} not found in workflow")
    return config, config.rules[filter_name]


def evaluate(report: Report, config: PathsFilterConfig, rules: list[Rule], tracked_files: Iterable[str]) -> Report:
    """逐个输入判定：所有变更状态下必然触发 → 覆盖；确定漏掉 → uncovered；否则 unproven。"""
    report.quantifier = config.quantifier
    report.uncovered, report.unproven = [], []
    for item in report.inputs + report.internal:
        verdict, missing = covers(rules, item.path, config.quantifier)
        if verdict is True:
            continue
        target = report.uncovered if verdict is False else report.unproven
        target.append(Verdict(item, tuple(missing)))
    report.unknown_globs = unknown_globs(rules)
    report.dead_globs = dead_globs(rules, tracked_files)
    return report


def verify(repo: Path, workflow: str, filter_name: str, tracked_files: list[str] | None = None) -> Report:
    # 先解析过滤块，YAML 错误不必扫描源码。
    config, rules = load_filter((repo / workflow).read_text(encoding="utf-8"), filter_name)
    files = tracked_files if tracked_files is not None else git_tracked_files(repo)
    report = collect_repo_inputs(repo, files)
    return evaluate(report, config, rules, files)


def _status_text(statuses: tuple[Optional[str], ...]) -> str:
    return ",".join(s if s is not None else "<other>" for s in statuses)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--repo", type=Path, default=REPO_ROOT)
    ap.add_argument("--workflow", default=DEFAULT_WORKFLOW)
    ap.add_argument("--filter", default=DEFAULT_FILTER)
    ap.add_argument("--verbose", action="store_true")
    args = ap.parse_args(argv)
    try:
        report = verify(args.repo.resolve(), args.workflow, args.filter)
    except (FilterError, OSError, subprocess.CalledProcessError, tomllib.TOMLDecodeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2
    if args.verbose:
        for item in report.inputs:
            print(f"input  {item.path}  <- {item.origin}")
        for item in report.internal:
            print(f"rust   {item.path}  <- {item.origin}")
        for key, path in report.packaging_only:
            print(f"packaging-only  {key} = {path}")
    for glob in report.dead_globs:
        hint = " (paths-filter matches repo-relative paths, which never start with '/')" if glob.startswith("/") else ""
        print(f"WARNING: glob {glob!r} in the '{args.filter}' path filter matches no tracked file{hint}", file=sys.stderr)
    if report.uncovered:
        print(
            f"ERROR: {len(report.uncovered)} Rust input(s) not covered by the '{args.filter}' path "
            f"filter in {args.workflow} (predicate-quantifier: {report.quantifier}):",
            file=sys.stderr,
        )
        for v in report.uncovered:
            print(f"  {v.item.path}  <- {v.item.origin}  [missed: {_status_text(v.statuses)}]", file=sys.stderr)
    if report.unproven:
        print(
            f"ERROR: coverage of {len(report.unproven)} Rust input(s) by the '{args.filter}' path filter "
            "cannot be proven: these globs have no exact meaning shared by picomatch 2.x and 4.x:",
            file=sys.stderr,
        )
        for glob in report.unknown_globs:
            print(f"  glob {glob.raw!r}: {glob.unknown_reason}", file=sys.stderr)
        for v in report.unproven:
            print(f"  {v.item.path}  <- {v.item.origin}  [undecided: {_status_text(v.statuses)}]", file=sys.stderr)
    if report.uncovered or report.unproven:
        return 1
    print(
        f"OK: {len(report.inputs)} external and {len(report.internal)} in-tree Rust input file(s) "
        f"covered by the '{args.filter}' path filter (predicate-quantifier: {report.quantifier}); "
        f"{len(report.packaging_only)} packaging-only reference(s) ignored."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
