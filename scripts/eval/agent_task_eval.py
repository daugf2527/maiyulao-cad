#!/usr/bin/env python3
"""L4 agent-in-the-loop runner over the dev task bank (eval-only, never shipped).

Live runs use claude-cli or pi-cli with the embedded compiler by default.
The retired mcp_core arm only replays legacy transcripts for offline self-checks.
Report per-task accuracy, pass^k across all repeats, tool calls and token use.
Artifacts go to ``.oracle_eval/agent_tasks/<run_id>/``.
``scripts/eval/history.jsonl`` is appended only for a live run with ``--append-history``.
"""
from __future__ import annotations

import argparse
import functools
import hashlib
import json
import math
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterable

import ezdxf
from ezdxf.lldxf.tagwriter import TagCollector

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
import common  # noqa: E402

DEFAULT_TASKS = ROOT / "tests" / "fixtures" / "eval_agent_tasks.jsonl"
HISTORY = HERE / "history.jsonl"
LAYER = "L4 agent-in-the-loop"
ARM = "mcp_core"
SERVER = "maiyulao-cad"
TOOL_PREFIX = f"mcp__{SERVER}__"
CLAUDE = "claude"
DEFAULT_SEED = 20261219
SUBPROCESS_TIMEOUT = 120
ANSWER_INSTRUCTION = "完成后最后一行只输出 ANSWER: 后接 JSON 值。"
SYSTEM_PROMPT = (
    "你在评测中借助 CAD 图纸工具完成任务。只使用已提供的 MCP 工具读取、测量或修改图纸，不要猜测；"
    "工具报错时根据错误信息修正参数后重试。需要另存图纸时，把输出文件写在任务给出的工作目录中。"
    "完成后最后一行只输出 ANSWER: 后接一个 JSON 值（数字、字符串或字符串数组），不要附加其他文字。"
)
SUMMARY_META = (
    "model", "system_prompt_sha256", "tool_list_sha256", "binary_sha256", "backend",
    "seed", "max_tokens_per_run", "claude_version", "arm", "bare",
)
# code_js arm (exp/agent-compiler A/B): the agent writes JavaScript against scripts/eval/agent_ab/cad.mjs
# instead of calling MCP tools. Only `node` may run in Bash, so the CLI is reachable solely through the API.
CODE_ARM = "code_js"
AB_DIR = HERE / "agent_ab"
CODE_API_FILES = ("cad.mjs", "cad.d.ts")
CODE_TOOLS = ("Bash", "Write")
CODE_SYSTEM_PROMPT = (
    "你在评测中借助 CAD 图纸的 JavaScript 接口完成任务。工作目录里有 cad.mjs（接口实现），接口说明见末尾的 cad.d.ts。"
    "用 Write 写 .mjs 脚本（import * as cad from \"./cad.mjs\"），再用 node 运行脚本；Bash 只允许执行 node。"
    "只能通过 cad.* 读取或修改图纸，不要直接读取 .dxf/.dwg 文件内容（这样的运行会被判为失败）。"
    "结果可能很大，在脚本里筛选后只打印需要的内容。不要猜测；接口抛出 CadError 时根据错误信息修正后重试。"
    "需要另存图纸时，把输出文件写在任务给出的工作目录中。"
    "完成后最后一行只输出 ANSWER: 后接一个 JSON 值（数字、字符串或字符串数组），不要附加其他文字。\n\n"
    "cad.d.ts:\n" + (AB_DIR / "cad.d.ts").read_text(encoding="utf-8")
)


# compiler arm (exp/agent-compiler embedded Rust JS VM):
# - claude-cli connects to default `maiyulao-cad mcp` (single tool `cad_eval`).
# - pi-cli connects to default `maiyulao-cad mcp` (single tool `cad_eval`).
COMPILER_ARM = "compiler"
COMPILER_MCP_TOOL = "cad_eval"
COMPILER_TOOLS = (COMPILER_MCP_TOOL, "Bash", "Write")
COMPILER_DTS_PATH = AB_DIR / "compiler.d.ts"
COMPILER_MCP_PROMPT_HEADER = (
    "你在评测中借助内嵌在 CAD 引擎里的 JavaScript 编译器工具 `cad_eval` 完成任务。"
    "全局对象 `cad` 已内置（接口见末尾的 compiler.d.ts），无需 import 任何外部模块。"
    "优先用 `const doc = cad.open(path)` 复用内存缓存；查冻结/关闭图层实体时传 `{ include_hidden: true }` 或查 `doc.hiddenLayers()`。"
    "统计模型空间顶层未炸开实体用 `doc.rawEntities()`（或 `doc.entities({ expand_blocks: false })`），多图套图目录一致性直接调 `cad.audit(dirPath)`。"
    "在脚本内筛选汇总后只返回/打印关键结果，避免返回大段原始数据。不要猜测；报错时根据错误信息修正后重试。"
    "需要另存图纸时，把输出文件写在任务给出的工作目录中。"
    "完成后最后一行只输出 ANSWER: 后接一个 JSON 值（数字、字符串或字符串数组），不要附加其他文字。\n\n"
    "compiler.d.ts:\n"
)
COMPILER_CLI_PROMPT_HEADER = (
    "你在评测中借助内嵌在 CAD 引擎里的 JavaScript 编译器完成任务（环境变量 `$CAD_BIN` 指向引擎二进制）。"
    "全局对象 `cad` 已内置（接口见末尾的 compiler.d.ts），无需 `node` 也无需 `import` 任何模块。"
    "调用方式（任选其一，Bash 只允许运行 `\"$CAD_BIN\" eval ...`）：\n"
    "  - Write 写 `.js` 脚本后运行：`\"$CAD_BIN\" eval --file script.js --json`\n"
    "  - 或直接传代码：`\"$CAD_BIN\" eval --code '<js>' --json`\n"
    "  - 或 stdin 管道：`\"$CAD_BIN\" eval - --json <<'EOF' ... EOF`\n"
    "只能通过 `\"$CAD_BIN\" eval` 内的 `cad.*` 读取或修改图纸，严禁直接读取 `.dxf`/`.dwg` 或调用其他子命令（会被判为失败）。"
    "优先用 `const doc = cad.open(path)` 复用内存缓存；查冻结/关闭图层实体时传 `{ include_hidden: true }` 或查 `doc.hiddenLayers()`。"
    "统计模型空间顶层未炸开实体用 `doc.rawEntities()`（或 `doc.entities({ expand_blocks: false })`），多图套图目录一致性直接调 `cad.audit(dirPath)`。"
    "需要另存图纸时，把输出文件写在任务给出的工作目录中。"
    "完成后最后一行只输出 ANSWER: 后接一个 JSON 值（数字、字符串或字符串数组），不要附加其他文字。\n\n"
    "compiler.d.ts:\n"
)


def load_compiler_dts(cli: str | None = None) -> str:
    """Return built-in compiler TypeScript declarations from `<cli> eval --dts`, falling back to compiler.d.ts."""
    if cli and Path(cli).is_file():
        try:
            cp = subprocess.run(
                [str(Path(cli).resolve()), "eval", "--dts"],
                capture_output=True, text=True, timeout=15, env=_clean_env(),
            )
            if cp.returncode == 0 and cp.stdout.strip():
                return cp.stdout
        except (OSError, subprocess.SubprocessError):
            pass
    return COMPILER_DTS_PATH.read_text(encoding="utf-8")


def compiler_system_prompt(backend: str, cli: str | None = None) -> str:
    del backend
    return COMPILER_MCP_PROMPT_HEADER + load_compiler_dts(cli)


def _clean_env() -> dict[str, str]:
    return {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def tools_sha256(tools: list) -> str:
    """sha256 of the canonical JSON of a tools/list ``result.tools`` array."""
    return _sha256_text(json.dumps(tools, sort_keys=True, separators=(",", ":")))


def load_tasks(path: Path, split: str, ids: list[str] | None) -> list[dict]:
    if split == "holdout":
        raise ValueError("holdout split is deferred")
    if split != "dev":
        raise ValueError(f"unknown split: {split!r}")
    rows = [json.loads(line) for line in Path(path).read_text(encoding="utf-8").splitlines() if line.strip()]
    rows = [r for r in rows if r["split"] == split]
    if ids:
        missing = sorted(set(ids) - {r["id"] for r in rows})
        if missing:
            raise ValueError(f"unknown task ids: {', '.join(missing)}")
        rows = [r for r in rows if r["id"] in set(ids)]
    return rows


def materialize(task: dict, workspace: Path, cli: str) -> list[Path]:
    """Place the task's drawings in ``workspace`` (with a .git boundary) and return their paths."""
    workspace.mkdir(parents=True, exist_ok=True)
    (workspace / ".git").mkdir(exist_ok=True)
    files: list[Path] = []
    for ref in task["files"]:
        if ref.startswith("create:"):
            spec, _, fmt = ref.removeprefix("create:").partition("#")
            dst = workspace / f"{Path(spec).stem}.{fmt}"
            cp = subprocess.run(
                [cli, "annotate", "--create", str(ROOT / spec), "-o", str(dst), "--json"],
                capture_output=True, text=True, timeout=SUBPROCESS_TIMEOUT, env=_clean_env(), cwd=workspace,
            )
            if cp.returncode != 0 or not dst.is_file():
                raise RuntimeError(f"{task['id']}: create {spec} failed rc={cp.returncode}: {cp.stderr[-400:]}")
            files.append(dst)
        elif ref.startswith("project:"):
            if str(ROOT / "scripts") not in sys.path:
                sys.path.insert(0, str(ROOT / "scripts"))
            from make_synthetic_project_set import build_project_set

            project = workspace / "project"
            build_project_set(project, ref.removeprefix("project:"))
            files.extend(sorted(project.glob("*.dxf")))
        elif ref.startswith("gen:"):
            files.append(_gen_fixtures().build(ref.removeprefix("gen:"), workspace))
        else:
            dst = workspace / Path(ref).name
            shutil.copyfile(ROOT / ref, dst)
            files.append(dst)
    return files


def render_prompt(task: dict, files: list[Path], workspace: Path) -> str:
    listed = "、".join(str(Path(p).resolve()) for p in files)
    return f"工作目录：{Path(workspace).resolve()}；文件：{listed}\n{ANSWER_INSTRUCTION}\n\n{task['prompt']}"


def parse_stream(lines: Iterable[str], *, arm: str = CODE_ARM) -> dict:
    """Parse claude ``stream-json`` lines; malformed lines or a missing result event raise."""
    tool_calls: list[str] = []
    is_error_calls = 0
    result = None
    served_models: set[str] = set()
    tool_inputs: list[tuple[str, object]] = []
    peak_context = 0
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            event = json.loads(line)
        except json.JSONDecodeError as exc:
            raise ValueError(f"stream line {number} is not JSON: {exc}") from exc
        if not isinstance(event, dict):
            raise ValueError(f"stream line {number} is not an event object")
        kind = event.get("type")
        message = event.get("message")
        content = message.get("content") if isinstance(message, dict) else None
        items = [i for i in content if isinstance(i, dict)] if isinstance(content, list) else []
        if kind == "assistant":
            tool_calls += [i["name"].removeprefix(TOOL_PREFIX) for i in items if i.get("type") == "tool_use"]
            tool_inputs += [(i["name"], i.get("input")) for i in items if i.get("type") == "tool_use"]
            turn_usage = message.get("usage") if isinstance(message, dict) else None
            if isinstance(turn_usage, dict):
                peak_context = max(peak_context, sum(int(turn_usage.get(k) or 0) for k in (
                    "input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")))
            model_name = message.get("model") if isinstance(message, dict) else None
            if isinstance(model_name, str):
                served_models.add(model_name)
        elif kind == "user":
            is_error_calls += sum(1 for i in items if i.get("type") == "tool_result" and i.get("is_error"))
        elif kind == "result":
            result = event
    if result is None:
        raise ValueError("stream has no result event")
    usage = result.get("usage") or {}
    input_tokens = sum(int(usage.get(k) or 0) for k in (
        "input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"))
    text = result.get("result")
    return {
        "tool_calls": tool_calls,
        "is_error_calls": is_error_calls,
        "input_tokens": input_tokens,
        "output_tokens": int(usage.get("output_tokens") or 0),
        "final_text": text if isinstance(text, str) else None,
        "result_is_error": bool(result.get("is_error")) or result.get("subtype", "success") != "success",
        "served_models": sorted(served_models),
        "cost_usd": result.get("total_cost_usd"),
        "peak_context_tokens": peak_context or None,
        "bypass_calls": count_bypass(tool_inputs, arm=arm),
    }


_DRAWING_RE = re.compile(r"\.(dxf|dwg)\b", re.IGNORECASE)
_FS_READ_RE = re.compile(r"readFileSync|createReadStream|readFile\(|(?<!\.)\bopen\(", re.IGNORECASE)


def count_bypass(tool_inputs: list[tuple[str, object]], *, arm: str = CODE_ARM) -> int:
    """Tool calls that read a drawing without going through the CAD interface (code_js / compiler arms).

    An embedded VM only exposes ``cad.*``, so reading the DXF text directly (Read/Grep tools,
    ``cat``/``grep`` on a drawing, or ``fs`` reads of a drawing inside a script) is disallowed.
    Such runs are scored as failures. MCP tool calls never count."""
    count = 0
    for name, inp in tool_inputs:
        text = json.dumps(inp, ensure_ascii=False) if not isinstance(inp, str) else inp
        if name.startswith("mcp__"):
            continue
        if name in ("Read", "Grep", "Glob", "read", "grep", "find", "ls"):
            count += bool(_DRAWING_RE.search(text))
            continue
        command = inp.get("command", "") if isinstance(inp, dict) else text
        if name in ("Bash", "bash"):
            count += _bash_bypasses(str(command), arm=arm)
        elif _DRAWING_RE.search(text) and _FS_READ_RE.search(text):
            count += 1
    return count


def _shell_segments(command: str) -> list[str]:
    """Split a shell command on ``&&``, ``||``, ``;`` and ``|`` outside quotes (a quoted ``node -e`` script
    may contain any of them)."""
    segments, cur, quote, i = [], [], None, 0
    while i < len(command):
        ch = command[i]
        if quote:
            if ch == "\\" and quote == '"' and i + 1 < len(command):
                cur.append(command[i:i + 2])
                i += 2
                continue
            if ch == quote:
                quote = None
            cur.append(ch)
        elif ch in ("'", '"'):
            quote = ch
            cur.append(ch)
        elif command.startswith(("&&", "||"), i):
            segments.append("".join(cur))
            cur = []
            i += 2
            continue
        elif ch in ";|":
            segments.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
        i += 1
    segments.append("".join(cur))
    return [s for s in segments if s.strip()]


_HEREDOC_RE = re.compile(r"<<-?\s*(['\"]?)(\w+)\1[^\n]*\n(.*?)\n\s*\2\s*(?=\n|$)", re.DOTALL)


def _is_compiler_eval_invocation(words: list[str]) -> bool:
    """True when a shell segment invokes the embedded compiler (`$CAD_BIN eval ...` / `maiyulao-cad eval ...`)."""
    if len(words) < 2:
        return False
    cmd = words[0].strip("\"'")
    is_cad_bin = (
        cmd in ("$CAD_BIN", "${CAD_BIN}", "$CAD_AB_BIN", "${CAD_AB_BIN}", "maiyulao-cad")
        or Path(cmd).name == "maiyulao-cad"
    )
    return is_cad_bin and words[1] == "eval"


def _bash_bypasses(command: str, *, arm: str = CODE_ARM) -> int:
    """1 when a shell command touches a drawing (or the CLI) outside the arm's allowed runner; ``cd`` is ignored.

    Heredoc bodies (``cat > q.mjs <<'EOF' ... EOF`` or ``"$CAD_BIN" eval - --json <<'EOF' ... EOF``)
    are script text, judged like a Write: only an ``fs`` read of a drawing inside them counts."""
    for match in _HEREDOC_RE.finditer(command):
        body = match.group(3)
        if _DRAWING_RE.search(body) and _FS_READ_RE.search(body):
            return 1
    command = _HEREDOC_RE.sub("<<HEREDOC", command)
    for segment in _shell_segments(command):
        words = segment.strip().split()
        if not words or words[0] == "cd":
            continue
        if arm == COMPILER_ARM and _is_compiler_eval_invocation(words):
            if _DRAWING_RE.search(segment) and _FS_READ_RE.search(segment):
                return 1
            continue
        if arm != COMPILER_ARM and words[0] == "node":
            if _DRAWING_RE.search(segment) and _FS_READ_RE.search(segment):
                return 1
            continue
        if _DRAWING_RE.search(segment) or "maiyulao-cad" in segment or "CAD_AB_BIN" in segment or "CAD_BIN" in segment:
            return 1
    return 0


def extract_answer(final_text: str | None) -> object | None:
    """JSON value of the last non-empty line ``ANSWER: <json>``; None when absent or not JSON."""
    lines = [line.strip() for line in (final_text or "").splitlines() if line.strip()]
    if not lines or not lines[-1].startswith("ANSWER:"):
        return None
    try:
        return json.loads(lines[-1].removeprefix("ANSWER:"))
    except json.JSONDecodeError:
        return None


def _number(value: object) -> float | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        return float(value) if math.isfinite(value) else None
    if isinstance(value, str):
        try:
            number = float(value.strip())
        except ValueError:
            return None
        return number if math.isfinite(number) else None
    return None


def _edit_targets(doc, select: str):
    model = doc.modelspace()
    if select in ("TEXT", "DIMENSION.text"):
        return list(model.query(select.split(".")[0]))
    if select.startswith("ATTRIB:"):
        tag = select.removeprefix("ATTRIB:")
        return [a for e in model.query("INSERT") for a in e.attribs if a.dxf.tag == tag]
    raise ValueError(f"unknown grade select: {select!r}")


def _drawing_records(doc) -> Counter:
    """Preserve placement, linked attributes and block membership, including repeats."""
    records = Counter()
    for block in doc.blocks:
        for entity in block:
            writer = TagCollector(optional=False)
            entity.export_dxf(writer)
            records[block.name, tuple((t.code, t.value) for t in writer.tags)] += 1
    return records


def _edit_matches(task: dict, workspace: Path, output: Path, source_hash: str | None) -> bool:
    spec = task["grade"]
    ref, = task["files"]
    if ref.startswith("create:"):
        name, fmt = ref.removeprefix("create:").split("#")
        original = workspace / f"{Path(name).stem}.{fmt}"
    else:
        original = workspace / Path(ref).name
    if source_hash is not None and _sha256_file(original) != source_hash:
        return False
    before = ezdxf.readfile(original)
    after = ezdxf.readfile(output)
    targets = _edit_targets(before, spec["select"])
    changes = spec.get("replacements", {})
    counts = Counter(e.dxf.get("text", "") for e in targets)
    if not changes or any(counts[old] != 1 for old in changes):
        return False
    for entity in targets:
        old = entity.dxf.get("text", "")
        if old in changes:
            entity.dxf.text = changes[old]
    expected = Counter(e.dxf.get("text", "") for e in targets)
    actual = Counter(e.dxf.get("text", "") for e in _edit_targets(after, spec["select"]))
    return (
        sorted(expected) == task["answer"]["value"]
        and actual == expected
        and before.units == after.units
        and _drawing_records(before) == _drawing_records(after)
    )


def _gen_fixtures():
    """Deterministic synthetic drawings for the agent A/B audit tasks (scripts/eval/agent_ab)."""
    if str(AB_DIR) not in sys.path:
        sys.path.insert(0, str(AB_DIR))
    import gen_fixtures

    return gen_fixtures


def grade(task: dict, answer: object, workspace: Path, *, source_hash: str | None = None) -> bool:
    expected = task["answer"]
    if "grade" in task and "checks" in task["grade"]:
        if str(AB_DIR) not in sys.path:
            sys.path.insert(0, str(AB_DIR))
        from dxf_checks import run_checks

        output = Path(workspace) / task["grade"]["output"]
        return output.is_file() and run_checks(output, task["grade"]["checks"])[0]
    if "grade" in task:
        output = Path(workspace) / task["grade"]["output"]
        if not output.is_file():
            return False
        try:
            return _edit_matches(task, workspace, output, source_hash)
        except (OSError, ezdxf.DXFError, ValueError, TypeError):
            return False  # an unreadable output drawing is a failed edit
    return _answer_matches(expected, answer)


def _answer_matches(expected: dict, answer: object) -> bool:
    kind, value = expected["kind"], expected["value"]
    if kind == "exact":
        if isinstance(value, str):
            return isinstance(answer, str) and answer.strip() == value.strip()
        number = _number(answer)
        return number is not None and number == float(value)
    if kind == "approx":
        number = _number(answer)
        return number is not None and abs(number - value) <= expected["tol"]
    if kind == "set":
        return isinstance(answer, list) and sorted(set(map(str, answer))) == value
    raise ValueError(f"unknown answer kind {kind!r}")


def score_run(task: dict, parsed: dict, answer_ok: bool, max_tokens: int, *, rep: int = 0,
              model: str | None = None, arm: str = ARM) -> dict:
    calls = parsed["tool_calls"]
    if arm == ARM:
        acceptable = set(task["acceptable_tools"])
        wrong = sum(1 for name in calls if name not in acceptable)
    elif arm == COMPILER_ARM:
        acceptable = set(COMPILER_TOOLS)
        wrong = sum(1 for name in calls if name != COMPILER_MCP_TOOL and name.capitalize() not in acceptable)
    else:
        acceptable = set(CODE_TOOLS)
        wrong = sum(1 for name in calls if name.capitalize() not in acceptable)
    bypass = (parsed.get("bypass_calls") or 0) if arm != ARM else 0
    measured = parsed["input_tokens"] is not None and parsed["output_tokens"] is not None
    completed = (not parsed["result_is_error"] and measured
                 and parsed["input_tokens"] + parsed["output_tokens"] <= max_tokens
                 and bool(parsed["final_text"]))
    return {
        "task_id": task["id"],
        "rep": rep,
        "arm": arm,
        "model": model,
        "first_tool": calls[0] if calls else None,
        "tool_calls": list(calls),
        "wrong_tool_calls": wrong,
        "is_error_calls": parsed["is_error_calls"],
        "input_tokens": parsed["input_tokens"],
        "output_tokens": parsed["output_tokens"],
        "completed": completed,
        "correct": completed and bool(answer_ok) and not bypass,
        "bypass_calls": bypass,
        "peak_context_tokens": parsed.get("peak_context_tokens"),
        "served_models": parsed.get("served_models", []),
        "cost_usd": parsed.get("cost_usd"),
    }


def bootstrap_ci(per_task: dict[str, float], seed: int, n: int = 2000) -> list[float]:
    """2.5/97.5 percentiles of the mean over tasks resampled with replacement."""
    if not per_task:
        raise ValueError("bootstrap needs at least one task")
    values = [per_task[key] for key in sorted(per_task)]
    k = len(values)
    rng = random.Random(seed)
    means = sorted(sum(values[rng.randrange(k)] for _ in range(k)) / k for _ in range(n))
    return [means[int(0.025 * n)], means[min(n - 1, int(0.975 * n))]]


def summarize(runs: list[dict], meta: dict) -> dict:
    per_task: dict[str, list[float]] = {}
    repetitions: dict[str, set[int]] = {}
    for run in runs:
        per_task.setdefault(run["task_id"], []).append(1.0 if run["correct"] else 0.0)
        repetitions.setdefault(run["task_id"], set()).add(run["rep"])
    rates = {task: statistics.fmean(values) for task, values in per_task.items()}
    # Empirical pass^k uses every scheduled attempt, including incomplete runs.
    k = meta.get("repeats")
    pass_power_k = None
    if rates and k and all(len(values) == k and repetitions[t] == set(range(k))
                           for t, values in per_task.items()):
        pass_power_k = round(statistics.fmean(all(values) for values in per_task.values()), 4)
    measured = [r for r in runs if r["input_tokens"] is not None and r["output_tokens"] is not None]
    total_calls = sum(len(r["tool_calls"]) for r in runs)
    wrong_calls = sum(r["wrong_tool_calls"] for r in runs)
    summary = {
        "layer": LAYER,
        "split": meta.get("split"),
        "tasks": len(per_task),
        "repeats": meta.get("repeats"),
        "runs": len(runs),
        "accuracy_mean": round(statistics.fmean(rates.values()), 4) if rates else None,
        "pass_power_k": pass_power_k,
        "infra_error_runs": sum(bool(r.get("infra_error")) for r in runs),
        "accuracy_median": round(statistics.median(rates.values()), 4) if rates else None,
        "bootstrap95": ([round(x, 4) for x in bootstrap_ci(rates, meta.get("seed", DEFAULT_SEED))]
                        if rates else None),
        "tool_calls_mean": (round(statistics.fmean(len(r["tool_calls"]) for r in measured), 4)
                            if measured else None),
        "tokens_mean": (round(statistics.fmean(r["input_tokens"] + r["output_tokens"] for r in measured), 1)
                        if measured else None),
        "wrong_tool_rate": round(wrong_calls / total_calls, 4) if total_calls else 0.0,
        "is_error_calls": sum(r["is_error_calls"] for r in runs),
        "incomplete_runs": sum(1 for r in runs if not r["completed"]),
        "cost_usd_total": round(sum(r.get("cost_usd") or 0.0 for r in runs), 4),
        "served_models": sorted({m for r in runs for m in r.get("served_models", [])}),
    }
    summary.update({key: meta.get(key) for key in SUMMARY_META})
    return summary


def live_tool_list(cli: str) -> list:
    """``result.tools`` from one ``maiyulao-cad mcp`` session (initialize + tools/list)."""
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "agent-task-eval", "version": "1"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
    ]
    cmd = [cli, "mcp"]
    cp = subprocess.run(cmd, input="".join(json.dumps(r) + "\n" for r in requests),
                        capture_output=True, text=True, timeout=60, env=_clean_env())
    if cp.returncode != 0:
        raise RuntimeError(f"mcp tools/list failed rc={cp.returncode}: {cp.stderr[-400:]}")
    for line in cp.stdout.splitlines():
        message = json.loads(line) if line.strip() else {}
        if message.get("id") == 2 and "result" in message:
            return message["result"]["tools"]
    raise RuntimeError("mcp session returned no tools/list result")


def claude_version() -> str:
    cp = subprocess.run([CLAUDE, "--version"], capture_output=True, text=True, timeout=30, env=_clean_env())
    if cp.returncode != 0:
        raise RuntimeError(f"claude --version failed rc={cp.returncode}: {cp.stderr[-400:]}")
    return cp.stdout.strip()


# --- pi-cli backend -----------------------------------------------------------------------------
# pi (https://pi.dev) runs models behind OpenAI-compatible gateways (e.g. DeepSeek). Each run gets a
# throwaway --agent-dir holding only the provider config and this run's MCP server, so neither arm sees
# the user's extensions, skills, context files or other MCP servers.
PI = "pi"
PI_MCP_PREFIX = "mcp__maiyulao_cad__"
DEFAULT_PI_MODELS = Path.home() / ".pi" / "agent" / "models.json"


def pi_version() -> str:
    cp = subprocess.run([PI, "--version"], capture_output=True, text=True, timeout=30, env=_clean_env())
    if cp.returncode != 0:
        raise RuntimeError(f"pi --version failed rc={cp.returncode}: {cp.stderr[-400:]}")
    return "pi " + cp.stdout.strip()


def parse_pi_stream(lines: Iterable[str], *, arm: str = CODE_ARM) -> dict:
    """Parse ``pi -p --mode json`` events into the same shape as :func:`parse_stream`."""
    tool_calls: list[str] = []
    tool_inputs: list[tuple[str, object]] = []
    is_error_calls = input_tokens = output_tokens = peak = 0
    cost = 0.0
    served: set[str] = set()
    final_text = None
    last_stop = None
    aborted = False
    seen_assistant = False
    for number, line in enumerate(lines, 1):
        if not line.strip():
            continue
        try:
            event = json.loads(line)
        except json.JSONDecodeError as exc:
            raise ValueError(f"pi stream line {number} is not JSON: {exc}") from exc
        if not isinstance(event, dict):
            raise ValueError(f"pi stream line {number} is not an event object")
        if event.get("type") == "agent_settled":
            aborted = bool(event.get("aborted"))
        if event.get("type") != "message_end" or not isinstance(event.get("message"), dict):
            continue
        message = event["message"]
        role = message.get("role")
        content = message.get("content")
        items = [i for i in content if isinstance(i, dict)] if isinstance(content, list) else []
        if role == "assistant":
            seen_assistant = True
            for item in items:
                if item.get("type") == "toolCall":
                    name = str(item.get("name", ""))
                    tool_calls.append(name.removeprefix(PI_MCP_PREFIX))
                    tool_inputs.append((name, item.get("arguments")))
            texts = [i.get("text", "") for i in items if i.get("type") == "text"]
            if texts:
                final_text = "\n".join(texts)
            usage = message.get("usage") or {}
            turn_in = sum(int(usage.get(k) or 0) for k in ("input", "cacheRead", "cacheWrite"))
            input_tokens += turn_in
            output_tokens += int(usage.get("output") or 0)
            peak = max(peak, turn_in)
            cost += float((usage.get("cost") or {}).get("total") or 0.0)
            if isinstance(message.get("model"), str):
                served.add(message["model"])
            last_stop = message.get("stopReason")
        elif role == "toolResult" and message.get("isError"):
            is_error_calls += 1
    if not seen_assistant:
        raise ValueError("pi stream has no assistant message")
    return {
        "tool_calls": tool_calls,
        "is_error_calls": is_error_calls,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "final_text": final_text,
        "result_is_error": aborted or last_stop in ("error", "aborted"),
        "served_models": sorted(served),
        "cost_usd": cost or None,  # OpenAI-compatible gateways often report no price
        "peak_context_tokens": peak or None,
        "bypass_calls": count_bypass(tool_inputs, arm=arm),
    }


def run_pi(prompt: str, workspace: Path, cli: str, model: str, timeout: float,
           max_budget_usd: float | None, *, bare: bool = False, raw_sink: Path | None = None,
           arm: str = ARM, pi_models: Path = DEFAULT_PI_MODELS) -> tuple[dict, str | None]:
    """One live pi run (any arm). Isolation is always on: pi runs from a throwaway agent dir."""
    del bare, max_budget_usd  # pi has no budget flag
    agent_dir = Path(tempfile.mkdtemp(prefix="pi-agent-"))
    try:
        os.chmod(agent_dir, 0o700)
        shutil.copyfile(pi_models, agent_dir / "models.json")
        (agent_dir / "settings.json").write_text(json.dumps({"quietStartup": True}), encoding="utf-8")
        common_flags = [PI, "-p", "--mode", "json", "--no-session", "--no-skills", "--no-context-files",
                        "--no-prompt-templates", "--no-themes", "--agent-dir", str(agent_dir), "--model", model]
        env = _clean_env()
        resolved_cli = str(Path(cli).resolve())
        if arm == CODE_ARM:
            for name in CODE_API_FILES:
                shutil.copyfile(AB_DIR / name, Path(workspace) / name)
            argv = [*common_flags, "--no-mcp", "--tools", "bash,write", "--append-system-prompt", CODE_SYSTEM_PROMPT]
            env["CAD_AB_BIN"] = resolved_cli
        elif arm == COMPILER_ARM:
            (agent_dir / "mcp.json").write_text(json.dumps({"mcpServers": {SERVER: {
                "command": resolved_cli, "args": ["mcp", "--workspace", str(workspace)],
                "exposure": "direct"}}}), encoding="utf-8")
            argv = [*common_flags, "--no-builtin-tools",
                    "--append-system-prompt", compiler_system_prompt("pi-cli", cli)]
        else:
            raise ValueError("mcp_core arm is retired; legacy --profile core was removed")
        argv += ["--", prompt]
        try:
            cp = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, cwd=workspace, env=env)
        except subprocess.TimeoutExpired:
            incomplete = {"tool_calls": [], "is_error_calls": 0, "input_tokens": None, "output_tokens": None,
                          "final_text": None, "result_is_error": True}
            return incomplete, f"timeout after {timeout}s"
        _save_raw(raw_sink, cp)
        try:
            return parse_pi_stream(cp.stdout.splitlines(), arm=arm), None
        except ValueError as exc:
            raise ValueError(f"pi exit {cp.returncode}: {exc}; stderr: {cp.stderr[-400:]}") from exc
    finally:
        shutil.rmtree(agent_dir, ignore_errors=True)


def run_claude(prompt: str, workspace: Path, cli: str, model: str, timeout: float,
               max_budget_usd: float | None, *, bare: bool = False,
               raw_sink: Path | None = None) -> tuple[dict, str | None]:
    """One live run; returns (parsed stream, error). A timeout yields an incomplete run."""
    config = Path(workspace) / "mcp.json"
    config.write_text(json.dumps({"mcpServers": {SERVER: {
        "command": str(Path(cli).resolve()), "args": ["mcp", "--workspace", str(workspace)], "env": {},
    }}}, indent=2), encoding="utf-8")
    argv = [
        CLAUDE, "-p", prompt, "--output-format", "stream-json", "--verbose", "--model", model,
        "--mcp-config", str(config), "--strict-mcp-config", "--tools", "",
        "--allowedTools", f"mcp__{SERVER}", "--append-system-prompt", SYSTEM_PROMPT,
        *_isolation_flags(bare),
    ]
    if max_budget_usd is not None:
        argv += ["--max-budget-usd", str(max_budget_usd)]
    try:
        cp = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, cwd=workspace, env=_clean_env())
    except subprocess.TimeoutExpired:
        incomplete = {"tool_calls": [], "is_error_calls": 0, "input_tokens": None, "output_tokens": None,
                      "final_text": None, "result_is_error": True}
        return incomplete, f"timeout after {timeout}s"
    try:
        _save_raw(raw_sink, cp)
        return parse_stream(cp.stdout.splitlines()), None
    except ValueError as exc:
        raise ValueError(f"claude exit {cp.returncode}: {exc}; stderr: {cp.stderr[-400:]}") from exc


def _save_raw(raw_sink: Path | None, cp: subprocess.CompletedProcess) -> None:
    """Keep the raw stream-json (and stderr) of a live run so failures can be inspected afterwards."""
    if raw_sink is None:
        return
    raw_sink.parent.mkdir(parents=True, exist_ok=True)
    raw_sink.write_text(cp.stdout or "", encoding="utf-8")
    if cp.stderr:
        raw_sink.with_suffix(".stderr.txt").write_text(cp.stderr, encoding="utf-8")


def _isolation_flags(bare: bool) -> list[str]:
    """Enforce the allowlist even if user settings say bypassPermissions; --bare additionally skips the
    user's CLAUDE.md, hooks and plugins so neither arm sees personal instructions (auth then comes only
    from ANTHROPIC_API_KEY / ANTHROPIC_AUTH_TOKEN in the environment)."""
    return ["--permission-mode", "dontAsk", *(["--bare"] if bare else [])]


def code_api_sha256() -> str:
    """Identity of the code_js arm's tool surface (the API files the agent sees)."""
    return _sha256_text("".join((AB_DIR / name).read_text(encoding="utf-8") for name in CODE_API_FILES))


def run_claude_code(prompt: str, workspace: Path, cli: str, model: str, timeout: float,
                    max_budget_usd: float | None, *, bare: bool = False,
                    raw_sink: Path | None = None) -> tuple[dict, str | None]:
    """One live code_js run: no MCP servers, Bash limited to node, API files copied into the workspace."""
    for name in CODE_API_FILES:
        shutil.copyfile(AB_DIR / name, Path(workspace) / name)
    config = Path(workspace) / "mcp.json"
    config.write_text(json.dumps({"mcpServers": {}}), encoding="utf-8")
    argv = [
        CLAUDE, "-p", prompt, "--output-format", "stream-json", "--verbose", "--model", model,
        "--mcp-config", str(config), "--strict-mcp-config", "--tools", ",".join(CODE_TOOLS),
        "--allowedTools", "Bash(node:*)", "Write", "--append-system-prompt", CODE_SYSTEM_PROMPT,
        *_isolation_flags(bare),
    ]
    if max_budget_usd is not None:
        argv += ["--max-budget-usd", str(max_budget_usd)]
    env = dict(_clean_env(), CAD_AB_BIN=str(Path(cli).resolve()))
    try:
        cp = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, cwd=workspace, env=env)
    except subprocess.TimeoutExpired:
        incomplete = {"tool_calls": [], "is_error_calls": 0, "input_tokens": None, "output_tokens": None,
                      "final_text": None, "result_is_error": True}
        return incomplete, f"timeout after {timeout}s"
    try:
        _save_raw(raw_sink, cp)
        return parse_stream(cp.stdout.splitlines()), None
    except ValueError as exc:
        raise ValueError(f"claude exit {cp.returncode}: {exc}; stderr: {cp.stderr[-400:]}") from exc


def run_claude_compiler(prompt: str, workspace: Path, cli: str, model: str, timeout: float,
                        max_budget_usd: float | None, *, bare: bool = False,
                        raw_sink: Path | None = None) -> tuple[dict, str | None]:
    """One live compiler run via claude-cli: default MCP exposing only `cad_eval`."""
    config = Path(workspace) / "mcp.json"
    config.write_text(json.dumps({"mcpServers": {SERVER: {
        "command": str(Path(cli).resolve()),
        "args": ["mcp", "--workspace", str(workspace)],
        "env": {},
    }}}, indent=2), encoding="utf-8")
    argv = [
        CLAUDE, "-p", prompt, "--output-format", "stream-json", "--verbose", "--model", model,
        "--mcp-config", str(config), "--strict-mcp-config", "--tools", "",
        "--allowedTools", f"mcp__{SERVER}",
        "--append-system-prompt", compiler_system_prompt("claude-cli", cli),
        *_isolation_flags(bare),
    ]
    if max_budget_usd is not None:
        argv += ["--max-budget-usd", str(max_budget_usd)]
    try:
        cp = subprocess.run(argv, capture_output=True, text=True, timeout=timeout, cwd=workspace, env=_clean_env())
    except subprocess.TimeoutExpired:
        incomplete = {"tool_calls": [], "is_error_calls": 0, "input_tokens": None, "output_tokens": None,
                      "final_text": None, "result_is_error": True}
        return incomplete, f"timeout after {timeout}s"
    try:
        _save_raw(raw_sink, cp)
        return parse_stream(cp.stdout.splitlines(), arm=COMPILER_ARM), None
    except ValueError as exc:
        raise ValueError(f"claude exit {cp.returncode}: {exc}; stderr: {cp.stderr[-400:]}") from exc


INFRA_RETRIES = 3
INFRA_BACKOFF_S = 20


def is_infra_failure(parsed: dict, error: str | None) -> bool:
    """A run the provider never served: an error result with no input and no output tokens (expired
    gateway credential, 5xx, rate limit). Timeouts are not infra failures: the model was working."""
    if error and error.startswith("timeout"):
        return False
    return bool(parsed.get("result_is_error")) and not parsed.get("input_tokens") and not parsed.get("output_tokens")


def _load_replay(replay_dir: Path) -> dict[tuple[str, int], list[dict]]:
    records = {}
    for line in (replay_dir / "transcripts.jsonl").read_text(encoding="utf-8").splitlines():
        if line.strip():
            record = json.loads(line)
            records[(record["task_id"], int(record["rep"]))] = record["events"]
    return records


def _git_head() -> str:
    return subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT, capture_output=True,
                          text=True, timeout=30, check=True).stdout.strip()


def _parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(description="L4 agent-in-the-loop runner (manual; not part of CI)")
    ap.add_argument("--tasks", type=Path, default=DEFAULT_TASKS, help="task bank JSONL")
    ap.add_argument("--split", default="dev", help="task split; only dev is available")
    ap.add_argument("--task-ids", default=None, help="comma-separated task ids (default: all)")
    ap.add_argument("--repeats", type=int, default=5, help="runs per task (>= 1)")
    ap.add_argument("--backend", choices=("replay", "claude-cli", "pi-cli"), required=True)
    ap.add_argument("--pi-models", type=Path, default=DEFAULT_PI_MODELS,
                    help="pi models.json holding the provider for --model (pi-cli backend)")
    ap.add_argument("--replay-dir", type=Path, default=None, help="replay fixtures (replay backend)")
    ap.add_argument("--model", default=None, help="model id passed to claude (claude-cli backend)")
    ap.add_argument("--max-tokens-per-run", type=int, default=200000,
                    help="input+output tokens above which a run counts as incomplete")
    ap.add_argument("--max-budget-usd", type=float, default=None, help="passed to claude (claude-cli backend)")
    ap.add_argument("--timeout", type=float, default=900.0, help="seconds per live run")
    ap.add_argument("--cli", default=None, help="maiyulao-cad binary (default: common.cad_bin())")
    ap.add_argument("--out", type=Path, default=None,
                    help="output dir (default: .oracle_eval/agent_tasks/<UTC timestamp>)")
    ap.add_argument("--append-history", action="store_true",
                    help="append the summary to scripts/eval/history.jsonl (live backend only)")
    ap.add_argument("--seed", type=int, default=DEFAULT_SEED, help="bootstrap seed")
    ap.add_argument("--arm", choices=(ARM, CODE_ARM, COMPILER_ARM), default=COMPILER_ARM,
                    help="compiler: default in-binary Rust JS compiler (mcp / eval); "
                         "code_js: JS API via node; mcp_core: retired (replay backend only)")
    ap.add_argument("--bare", action="store_true",
                    help="claude --bare: skip user CLAUDE.md/hooks/plugins (needs ANTHROPIC_API_KEY or "
                         "ANTHROPIC_AUTH_TOKEN in the environment); required for A/B runs")
    return ap


def main(argv: list[str] | None = None) -> int:
    ap = _parser()
    args = ap.parse_args(argv)
    live = args.backend in ("claude-cli", "pi-cli")
    if args.append_history and not live:
        ap.error("--append-history requires a live backend")
    if args.repeats < 1:
        ap.error("--repeats must be >= 1")
    if not live and args.replay_dir is None:
        ap.error("--replay-dir is required for the replay backend")
    if live and not args.model:
        ap.error("--model is required for live backends")
    code_arm = args.arm == CODE_ARM
    compiler_arm = args.arm == COMPILER_ARM
    if code_arm and not live:
        ap.error("--arm code_js requires the claude-cli backend (no replay transcripts exist for it)")
    if compiler_arm and not live:
        ap.error("--arm compiler requires a live backend (no replay transcripts exist for it)")
    if args.arm == ARM and live:
        ap.error("--arm mcp_core is retired for live runs (legacy --profile core removed); use --arm compiler or --arm code_js")
    if args.bare and args.backend == "claude-cli" and not (
            os.getenv("ANTHROPIC_API_KEY") or os.getenv("ANTHROPIC_AUTH_TOKEN")):
        ap.error("--bare needs ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN in the environment")
    ids = [i.strip() for i in (args.task_ids or "").split(",") if i.strip()] or None
    try:
        tasks = load_tasks(args.tasks, args.split, ids)
    except ValueError as exc:
        ap.error(str(exc))
    cli = args.cli or common.cad_bin()
    if live and not Path(cli).is_file():
        ap.error(f"maiyulao-cad binary not found: {cli}")
    out = args.out or common.OUT / "agent_tasks" / datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")

    plan = [(task, rep) for task in tasks for rep in range(args.repeats)]
    if live:
        if code_arm:
            tools = []
        else:
            tools = live_tool_list(cli)
        version = pi_version() if args.backend == "pi-cli" else claude_version()
        model, replay = args.model, {}
    else:
        replay = _load_replay(args.replay_dir)
        missing = [f"{t['id']}#{rep}" for t, rep in plan if (t["id"], rep) not in replay]
        if missing:
            print(f"error: no replay record for {', '.join(missing)}", file=sys.stderr)
            return 1
        tools = json.loads((args.replay_dir / "tools_list.json").read_text(encoding="utf-8"))["tools"]
        version, model = None, args.model or "replay"
    if compiler_arm:
        sys_prompt_text = compiler_system_prompt(args.backend, cli)
        tool_hash = tools_sha256(tools)
    elif code_arm:
        sys_prompt_text = CODE_SYSTEM_PROMPT
        tool_hash = code_api_sha256()
    else:
        sys_prompt_text = SYSTEM_PROMPT
        tool_hash = tools_sha256(tools)
    meta = {
        "split": args.split, "repeats": args.repeats, "backend": args.backend, "model": model, "arm": args.arm,
        "bare": args.bare,
        "system_prompt_sha256": _sha256_text(sys_prompt_text),
        "tool_list_sha256": tool_hash,
        "binary_sha256": _sha256_file(Path(cli)) if Path(cli).is_file() else None,
        "seed": args.seed, "max_tokens_per_run": args.max_tokens_per_run, "claude_version": version,
    }

    out.mkdir(parents=True, exist_ok=True)
    runs = []
    try:
        with (out / "runs.jsonl").open("w", encoding="utf-8") as sink:
            for task, rep in plan:
                with tempfile.TemporaryDirectory(prefix="l4-agent-") as tmp:
                    workspace = Path(tmp).resolve()
                    files = materialize(task, workspace, cli)
                    source_hash = _sha256_file(files[0]) if "replacements" in task.get("grade", {}) else None
                    if live:
                        if args.backend == "pi-cli":
                            runner = functools.partial(run_pi, arm=args.arm, pi_models=args.pi_models)
                        elif compiler_arm:
                            runner = run_claude_compiler
                        elif code_arm:
                            runner = run_claude_code
                        else:
                            runner = run_claude
                        parsed, error = runner(render_prompt(task, files, workspace), workspace, cli,
                                               model, args.timeout, args.max_budget_usd, bare=args.bare,
                                               raw_sink=out / "raw" / f"{task['id']}#{rep}.jsonl")
                        attempts = 1
                        # Provider/gateway failures (no tokens processed at all) are infrastructure noise,
                        # not model behaviour: retry with backoff, then record them as infra_error.
                        while is_infra_failure(parsed, error) and attempts < INFRA_RETRIES:
                            time.sleep(INFRA_BACKOFF_S * attempts)
                            attempts += 1
                            parsed, error = runner(render_prompt(task, files, workspace), workspace, cli,
                                                   model, args.timeout, args.max_budget_usd, bare=args.bare,
                                                   raw_sink=out / "raw" / f"{task['id']}#{rep}.jsonl")
                    else:
                        parsed = parse_stream(json.dumps(e, ensure_ascii=False) for e in replay[(task["id"], rep)])
                        error = None
                    answer = extract_answer(parsed["final_text"])
                    ok = grade(task, answer, workspace, source_hash=source_hash)
                    edit_checks = {}
                    if source_hash is not None:
                        edit_checks = {"drawing_ok": ok, "answer_ok": _answer_matches(task["answer"], answer)}
                        ok = all(edit_checks.values())
                    if live:  # keep what the agent produced (drawings, scripts) next to the transcript
                        keep = out / "artifacts" / f"{task['id']}#{rep}"
                        shutil.copytree(workspace, keep, dirs_exist_ok=True,
                                        ignore=shutil.ignore_patterns(".git", "mcp.json", *CODE_API_FILES))
                run = score_run(task, parsed, ok, args.max_tokens_per_run, rep=rep, model=model, arm=args.arm)
                run.update(edit_checks)
                run["error"] = error
                run["infra_error"] = bool(live and is_infra_failure(parsed, error))
                runs.append(run)
                sink.write(json.dumps(run, ensure_ascii=False) + "\n")
                sink.flush()
    except (ValueError, RuntimeError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1

    summary = summarize(runs, meta)
    (out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False, indent=2))
    if args.append_history:
        row = {"ts": datetime.now(timezone.utc).strftime("%Y-%m-%d"), "commit": _git_head(),
               "binary_sha16": common.sha16(cli), "l4_agent_tasks": summary}
        with HISTORY.open("a", encoding="utf-8") as f:
            f.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
