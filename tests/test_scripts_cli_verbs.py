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

# --- Flag-level contract: the verb existing is not enough, the binary must accept the argv. ---
# The `render` primitive routes .svg/.pdf by the `-o` extension. `--format pdf|svg` is the explicit
# vector selector that replaced the retired `pdf`/`svg` verbs: it may restate a matching extension or
# force a vector route for a raster/extension-less `-o`, but a format that contradicts a vector
# extension (or targets .glb) is INVALID_ARGS. An argv that passes the verb scan but carries such a
# contradiction would again turn every gate step into ``ok=False`` and silently skip the comparison.

_FIXTURE_DXF = REPO_ROOT / "tests" / "fixtures" / "torture_master.dxf"
_GATE_STEPS = ("inspect", "crop", "svg", "pdf", "query")


def _gate_module():
    import sys

    if str(SCRIPTS_DIR) not in sys.path:
        sys.path.insert(0, str(SCRIPTS_DIR))
    import golden_parity_gate

    return golden_parity_gate


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
def test_golden_gate_every_render_step_is_accepted_by_binary(tmp_path):
    gate = _gate_module()
    record = gate.measure_drawing(
        str(CAD_BIN), _FIXTURE_DXF, tmp_path, "torture", save_artifacts=True, timeout_s=120
    )
    assert record["errors"] == [], record["errors"]
    assert record["ok"] is True
    for step in _GATE_STEPS:
        assert record[step]["ok"] is True, (step, record[step])
    assert record["crop"]["width"] > 0 and record["crop"]["height"] > 0
    assert record["svg"]["elements_written"] > 0
    assert record["pdf"]["page_count"] >= 1
    svg_head = (tmp_path / "exports" / "torture.svg").read_bytes().lstrip()[:64]
    assert svg_head.startswith((b"<?xml", b"<svg")), svg_head
    assert (tmp_path / "exports" / "torture.pdf").read_bytes().startswith(b"%PDF-")


_VECTOR_MAGIC = {"svg": (b"<?xml", b"<svg"), "pdf": (b"%PDF-",)}


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
@pytest.mark.parametrize(
    ("out_name", "fmt", "kind"),
    [
        ("x.svg", "svg", "svg"),
        ("x.pdf", "pdf", "pdf"),
        ("X.SVG", "SVG", "svg"),
        ("sheet.png", "pdf", "pdf"),  # explicit vector format wins over a raster extension
    ],
)
def test_render_accepts_explicit_vector_format(tmp_path, out_name, fmt, kind):
    gate = _gate_module()
    out = tmp_path / out_name
    ok, payload, err = gate._run_json_cmd(
        [str(CAD_BIN), "render", str(_FIXTURE_DXF), "-o", str(out), "--format", fmt, "--json"], 60
    )
    assert ok is True, err
    assert payload.get("ok", True) is True, payload
    head = out.read_bytes().lstrip()[:64]
    assert head.startswith(_VECTOR_MAGIC[kind]), head


@pytest.mark.skipif(not CAD_BIN.is_file(), reason="maiyulao-cad binary not present")
@pytest.mark.parametrize(
    ("out_name", "fmt"),
    [
        ("x.pdf", "svg"),
        ("x.svg", "pdf"),
        ("x.glb", "pdf"),
        ("x.svg", "png"),
        ("x.png", "webp"),
    ],
)
def test_render_refuses_format_that_contradicts_output(tmp_path, out_name, fmt):
    gate = _gate_module()
    out = tmp_path / out_name
    ok, _payload, err = gate._run_json_cmd(
        [str(CAD_BIN), "render", str(_FIXTURE_DXF), "-o", str(out), "--format", fmt, "--json"], 60
    )
    assert ok is False
    assert "rc=2" in err and "InvalidFormat" in err, err
    assert not out.exists()
    # The gate's own form (extension-routed, no --format) must succeed for vector outputs.
    if out.suffix.lower() in (".svg", ".pdf"):
        ok2, payload2, err2 = gate._run_json_cmd(
            [str(CAD_BIN), "render", str(_FIXTURE_DXF), "-o", str(out), "--json"], 60
        )
        assert ok2 is True, err2
        assert payload2.get("ok", True) is True
        assert out.is_file() and out.stat().st_size > 0


def test_golden_gate_unrunnable_binary_fails_every_step_loudly(tmp_path):
    gate = _gate_module()
    record = gate.measure_drawing(
        str(tmp_path / "missing-maiyulao-cad"),
        _FIXTURE_DXF,
        tmp_path,
        "t",
        save_artifacts=False,
        timeout_s=5,
    )
    assert record["ok"] is False
    for step in _GATE_STEPS:
        assert record[step]["ok"] is False, step
    assert any(e.startswith("svg:") for e in record["errors"])
    assert any(e.startswith("pdf:") for e in record["errors"])
