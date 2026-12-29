"""Repository scripts must only invoke CLI subcommands the shipped binary still exposes.

The retired legacy verbs (``crop``, ``svg``, ``pdf``, ``frames`` ...) were folded into the
canonical primitives (``render``, ``inspect``, ``query``, ``measure`` ...). A script that keeps
calling a retired verb does not crash: its step just records ``ok=False`` and downstream
comparisons are silently skipped (the golden parity gate reported ``ssim=None`` yet
``all_passed=True``). This guard resolves every literal ``[<binary>, "<verb>", ...]`` argv in
``scripts/`` and checks the verb against the binary's own ``--help`` command list.
"""
from __future__ import annotations

import ast
import re
import subprocess
from pathlib import Path

import common
import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPTS_DIR = REPO_ROOT / "scripts"
CAD_BIN = Path(common.cad_bin())
_BINARY_HINT = re.compile(r"(?:^|_)(?:bin|binary|exe|cli)(?:_|$|path)", re.IGNORECASE)
_VERB = re.compile(r"^[a-z][a-z0-9-]*$")
# Scripts under scripts/eval/ also drive other executables (e.g. the engine-eval comparator
# passed as ``--binary``); only files that reference the maiyulao-cad CLI are in scope.
_TARGETS_CAD_CLI = re.compile(r"maiyulao-cad|MAIYULAO_CAD_BIN|cad_bin\b")


def _is_binary_expr(node: ast.expr) -> bool:
    """True for the first argv element when it names the CAD binary (bin_path, str(BIN), ...)."""
    if isinstance(node, ast.Call) and len(node.args) == 1 and not node.keywords:
        return _is_binary_expr(node.args[0])
    if isinstance(node, ast.Name):
        return bool(_BINARY_HINT.search(node.id))
    if isinstance(node, ast.Attribute):
        return bool(_BINARY_HINT.search(node.attr))
    return False


def cli_verbs_in_source(source: str) -> list[tuple[int, str]]:
    """Return ``(line, verb)`` for every ``[<binary>, "<verb>", ...]`` list literal."""
    found: list[tuple[int, str]] = []
    for node in ast.walk(ast.parse(source)):
        if not isinstance(node, ast.List) or len(node.elts) < 2:
            continue
        head, verb = node.elts[0], node.elts[1]
        if (
            _is_binary_expr(head)
            and isinstance(verb, ast.Constant)
            and isinstance(verb.value, str)
            and _VERB.match(verb.value)
        ):
            found.append((node.lineno, verb.value))
    return found


def targets_cad_cli(source: str) -> bool:
    return bool(_TARGETS_CAD_CLI.search(source))


def _exposed_commands() -> set[str]:
    out = subprocess.run(
        [str(CAD_BIN), "--help"], capture_output=True, text=True, timeout=30, check=True
    ).stdout
    section = out.split("Commands:", 1)[1].split("Options:", 1)[0]
    commands = {line.split()[0] for line in section.splitlines() if line.strip()}
    assert {"inspect", "render", "query", "measure"} <= commands, commands
    return commands


def test_collector_detects_binary_argv_shapes():
    src = (
        "a = [bin_path, 'render', x]\n"
        "b = [str(CAD_BIN), 'inspect']\n"
        "c = [self.binary, 'crop', '-o', out]\n"
        "d = [binary, file, '--detail']\n"  # second element not a literal verb
        "e = ['echo', 'render']\n"  # head is not the CAD binary
        "f = [bin_path, '--version']\n"  # a flag, not a subcommand
        "g = [bin_path]\n"
    )
    assert cli_verbs_in_source(src) == [(1, "render"), (2, "inspect"), (3, "crop")]
    assert targets_cad_cli('DEFAULT_BIN = "rust/cadpeek_rs/target/ci/maiyulao-cad"')
    assert targets_cad_cli("b = os.environ['MAIYULAO_CAD_BIN']")
    assert not targets_cad_cli("subprocess.run([binary, 'distance', a, b])")


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
@pytest.mark.parametrize("retired", ["crop", "svg", "pdf", "frames"])
def test_retired_verb_is_refused_and_would_be_flagged(retired):
    proc = subprocess.run(
        [str(CAD_BIN), retired, "x.dwg"], capture_output=True, text=True, timeout=30, check=False
    )
    assert proc.returncode == 2, proc.stderr
    assert retired not in _exposed_commands()
    assert cli_verbs_in_source(f"cmd = [bin_path, {retired!r}, 'x.dwg']") == [(1, retired)]


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
def test_scripts_only_invoke_exposed_cli_commands():
    exposed = _exposed_commands()
    calls: list[str] = []
    stale: list[str] = []
    for path in sorted(SCRIPTS_DIR.rglob("*.py")):
        rel = path.relative_to(REPO_ROOT)
        source = path.read_text(encoding="utf-8")
        if not targets_cad_cli(source):
            continue
        for line, verb in cli_verbs_in_source(source):
            calls.append(f"{rel}:{line}:{verb}")
            if verb not in exposed:
                stale.append(f"{rel}:{line} invokes retired/unknown subcommand {verb!r}")
    assert not stale, "\n".join(stale)
    # The golden parity gate is the canonical consumer; it must stay covered by this scan.
    assert any(c.startswith("scripts/golden_parity_gate.py") and c.endswith(":render") for c in calls), calls