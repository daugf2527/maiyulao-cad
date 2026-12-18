"""Wave 6 Stream A regression tests:
  1. PR #49 / Refs #24: CLI & scene-level `labels_json` preflight overwrite protection,
     same-path rejection (`labels_json == out`), unwritable/non-file target fail-fast
     before image write, idempotent re-export of valid labels JSON, and MCP `overwrite: true`
     compatibility.
  2. Issue #45: Lossless 24-bit True-Color RGB (`"rgb": [r, g, b]`) across `inspect` and `query`
     (explicit entity RGB, `ByLayer` true-color layer inheritance, `ByBlock` parent `INSERT`
     true-color inheritance, nested block layer-0 inheritance, and ACI backward compatibility).
"""

from __future__ import annotations

import json
import os
import socket
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parents[1]


def _cli_bin() -> str:
    for env_key in ("MAIYULAO_CAD_BIN", "CADPEEK_CLI_BIN", "CAD_BIN"):
        val = os.environ.get(env_key, "").strip()
        if val and Path(val).is_file():
            return val
    target = ROOT / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        cand = target / profile / "maiyulao-cad"
        if cand.is_file():
            return str(cand)
    raise AssertionError("maiyulao-cad binary not found; build CLI or set MAIYULAO_CAD_BIN")


def _hermetic_env() -> dict[str, str]:
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith("CADPEEK_") and not k.startswith("MAIYULAO_")
    }
    env["CADPEEK_MCP_WORKERS"] = "1"
    return env


def _run_cli(args: list[str], *, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [_cli_bin(), *args],
        capture_output=True,
        text=True,
        cwd=str(cwd) if cwd else None,
        env=_hermetic_env(),
        timeout=30.0,
    )


def _run_mcp_batch(raw_stdin: bytes, *, cwd: Path | None = None) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(
        [_cli_bin(), "mcp"],
        input=raw_stdin,
        capture_output=True,
        cwd=str(cwd) if cwd else None,
        env=_hermetic_env(),
        timeout=30.0,
    )


def _call_msg(req_id: int, name: str, arguments: dict) -> dict:
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    }


def _make_simple_dxf(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (120, 0), (120, 80), (0, 80)], close=True)
    msp.add_text("LABEL_ALPHA", dxfattribs={"height": 6.0, "insert": (20.0, 30.0)})
    doc.saveas(path)
    return path


# ---------------------------------------------------------------------------
# PR #49 / Refs #24: labels_json preflight protection across CLI & MCP
# ---------------------------------------------------------------------------


def test_pr49_cli_render_labels_json_protects_victim_and_preexisting_image(tmp_path: Path) -> None:
    dxf = _make_simple_dxf(tmp_path / "plan.dxf")
    out_img = tmp_path / "existing.jpg"

    # Seed a valid pre-existing rendered image whose bytes must survive failed commands.
    seed = _run_cli(["render", str(dxf), "-o", str(out_img), "--json"], cwd=tmp_path)
    assert seed.returncode == 0, seed.stderr
    orig_img_bytes = out_img.read_bytes()
    assert len(orig_img_bytes) > 64

    # 1. Unrelated JSON / partial JSON / plain text files must all be protected before image write.
    victims = [
        (tmp_path / "victim.json", b'{"important":"user data"}\n'),
        (tmp_path / "partial_labels.json", b'{"labels": []}\n'),
        (tmp_path / "notes.txt", b"do not clobber plain text\n"),
    ]
    for victim_path, payload in victims:
        victim_path.write_bytes(payload)
        cp = _run_cli(
            [
                "render",
                str(dxf),
                "-o",
                str(out_img),
                "--labels-json",
                str(victim_path),
                "--json",
            ],
            cwd=tmp_path,
        )
        assert cp.returncode != 0, f"expected failure for {victim_path}"
        assert victim_path.read_bytes() == payload
        assert out_img.read_bytes() == orig_img_bytes

    # 2. Fresh labels_json path writes cleanly, and re-running idempotently updates valid export.
    valid_labels = tmp_path / "labels_export.json"
    cp_ok1 = _run_cli(
        [
            "render",
            str(dxf),
            "-o",
            str(out_img),
            "--labels-json",
            str(valid_labels),
            "--json",
        ],
        cwd=tmp_path,
    )
    assert cp_ok1.returncode == 0, cp_ok1.stderr
    parsed1 = json.loads(valid_labels.read_text(encoding="utf-8"))
    assert isinstance(parsed1["labels"], list)
    assert parsed1["label_count"] >= 1
    assert len(parsed1["cad_bbox"]) == 4

    cp_ok2 = _run_cli(
        [
            "render",
            str(dxf),
            "-o",
            str(out_img),
            "--labels-json",
            str(valid_labels),
            "--json",
        ],
        cwd=tmp_path,
    )
    assert cp_ok2.returncode == 0, cp_ok2.stderr
    parsed2 = json.loads(valid_labels.read_text(encoding="utf-8"))
    assert parsed2["label_count"] == parsed1["label_count"]


def test_pr49_rejects_same_out_and_labels_path_and_nonfile_or_unwritable_targets(
    tmp_path: Path,
) -> None:
    (tmp_path / ".git").mkdir()
    dxf = _make_simple_dxf(tmp_path / "plan.dxf")

    # 1. Non-existent relative alias (`same.jpg` vs `./same.jpg`) rejected up front.
    cp_same = _run_cli(
        ["render", str(dxf), "-o", "same.jpg", "--labels-json", "./same.jpg", "--json"],
        cwd=tmp_path,
    )
    assert cp_same.returncode != 0
    assert not (tmp_path / "same.jpg").exists()

    # 2. MCP `overwrite: True` still rejects `out == labels_json`.
    same_mcp = tmp_path / "same_mcp.jpg"
    req_same = (
        json.dumps(
            _call_msg(
                1,
                "cad_render",
                {
                    "file": str(dxf),
                    "out": str(same_mcp),
                    "labels_json": str(same_mcp),
                    "overwrite": True,
                },
            )
        ).encode("utf-8")
        + b"\n"
    )
    res_same = json.loads(_run_mcp_batch(req_same, cwd=tmp_path).stdout)["result"]
    assert res_same["isError"] is True
    assert json.loads(res_same["content"][0]["text"])["error_code"] == "INVALID_ARGS"

    # 3. Directory and Unix socket targets fail fast before touching pre-existing image.
    guarded_img = tmp_path / "guarded.jpg"
    guarded_sentinel = b"PREEXISTING_IMAGE_SENTINEL"
    guarded_img.write_bytes(guarded_sentinel)

    dir_target = tmp_path / "a_directory"
    dir_target.mkdir()
    cp_dir = _run_cli(
        [
            "render",
            str(dxf),
            "-o",
            str(guarded_img),
            "--labels-json",
            str(dir_target),
            "--json",
        ],
        cwd=tmp_path,
    )
    assert cp_dir.returncode != 0
    assert guarded_img.read_bytes() == guarded_sentinel

    sock_path = tmp_path / "ipc.sock"
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        srv.bind(str(sock_path))
        cp_sock = _run_cli(
            [
                "render",
                str(dxf),
                "-o",
                str(guarded_img),
                "--labels-json",
                str(sock_path),
                "--json",
            ],
            cwd=tmp_path,
        )
        assert cp_sock.returncode != 0
        assert guarded_img.read_bytes() == guarded_sentinel
    finally:
        srv.close()

    if hasattr(os, "geteuid") and os.geteuid() != 0:
        ro_dir = tmp_path / "readonly_dir"
        ro_dir.mkdir()
        ro_dir.chmod(0o555)
        try:
            cp_ro = _run_cli(
                [
                    "render",
                    str(dxf),
                    "-o",
                    str(guarded_img),
                    "--labels-json",
                    str(ro_dir / "nested" / "labels.json"),
                    "--json",
                ],
                cwd=tmp_path,
            )
            assert cp_ro.returncode != 0
            assert guarded_img.read_bytes() == guarded_sentinel
        finally:
            ro_dir.chmod(0o755)


def test_pr49_mcp_idempotent_labels_json_and_explicit_overwrite_compat(tmp_path: Path) -> None:
    (tmp_path / ".git").mkdir()
    dxf = _make_simple_dxf(tmp_path / "plan.dxf")
    out_img = tmp_path / "mcp_out.jpg"
    labels_path = tmp_path / "mcp_labels.json"
    victim = tmp_path / "mcp_victim.json"
    victim_bytes = b'{"important":"mcp user data"}\n'
    victim.write_bytes(victim_bytes)

    reqs = b"".join(
        [
            # 1. Create fresh labels_json (overwrite omitted)
            json.dumps(
                _call_msg(
                    1,
                    "cad_render",
                    {"file": str(dxf), "out": str(out_img), "labels_json": str(labels_path)},
                )
            ).encode("utf-8")
            + b"\n",
            # 2. Re-export onto existing valid labels_json without overwrite=True (idempotent)
            json.dumps(
                _call_msg(
                    2,
                    "cad_render",
                    {"file": str(dxf), "out": str(out_img), "labels_json": str(labels_path)},
                )
            ).encode("utf-8")
            + b"\n",
            # 3. Refuse clobbering unrelated victim.json without overwrite=True
            json.dumps(
                _call_msg(
                    3,
                    "cad_render",
                    {"file": str(dxf), "out": str(out_img), "labels_json": str(victim)},
                )
            ).encode("utf-8")
            + b"\n",
        ]
    )
    cp = _run_mcp_batch(reqs, cwd=tmp_path)
    assert cp.returncode == 0, cp.stderr.decode("utf-8", "replace")
    by_id = {r["id"]: r["result"] for r in map(json.loads, cp.stdout.splitlines())}
    assert by_id[1]["isError"] is False, by_id[1]
    assert by_id[2]["isError"] is False, by_id[2]
    assert by_id[3]["isError"] is True, by_id[3]
    assert victim.read_bytes() == victim_bytes

    # 4. Explicit overwrite=True permits overwriting unrelated regular file
    req_ow = (
        json.dumps(
            _call_msg(
                4,
                "cad_crop",
                {
                    "file": str(dxf),
                    "out": str(out_img),
                    "labels_json": str(victim),
                    "overwrite": True,
                },
            )
        ).encode("utf-8")
        + b"\n"
    )
    cp_ow = _run_mcp_batch(req_ow, cwd=tmp_path)
    assert cp_ow.returncode == 0
    res_ow = json.loads(cp_ow.stdout)["result"]
    assert res_ow["isError"] is False, res_ow
    assert json.loads(victim.read_text(encoding="utf-8"))["label_count"] >= 1


# ---------------------------------------------------------------------------
# Issue #45: Lossless 24-bit True-Color RGB across `inspect` and `query`
# ---------------------------------------------------------------------------

ORANGE_RGB = (255, 128, 0)
ORANGE_TRUE_COLOR_420 = (255 << 16) | (128 << 8) | 0  # 16744448


def _make_true_color_matrix_dxf(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()

    # Layer with 24-bit True-Color (group code 420 = 16744448)
    ly_tc = doc.layers.add("TC_ORANGE_LAYER")
    ly_tc.rgb = ORANGE_RGB

    # Layer with classic ACI color 3 (green)
    doc.layers.add("ACI_GREEN_LAYER", color=3)

    # 1. Top-level TEXT with explicit 24-bit RGB (420 = 16744448)
    t_top = msp.add_text("TOP_EXPLICIT_RGB", dxfattribs={"height": 5.0, "insert": (10.0, 100.0)})
    t_top.rgb = ORANGE_RGB

    # 2. Top-level TEXT & LINE inheriting 24-bit RGB via ByLayer (256)
    msp.add_text(
        "TOP_BYLAYER_RGB",
        dxfattribs={"height": 5.0, "insert": (10.0, 90.0), "layer": "TC_ORANGE_LAYER", "color": 256},
    )
    msp.add_line(
        (0.0, 0.0),
        (200.0, 0.0),
        dxfattribs={"layer": "TC_ORANGE_LAYER", "color": 256},
    )

    # 3. Explicit entity ACI (1 = red) on a True-Color layer must override layer RGB (no `rgb` emitted)
    msp.add_text(
        "EXPLICIT_ACI_ON_TC_LAYER",
        dxfattribs={"height": 5.0, "insert": (10.0, 80.0), "layer": "TC_ORANGE_LAYER", "color": 1},
    )

    # 4. Classic ACI ByLayer entity (ACI 3, no `rgb` field)
    msp.add_text(
        "CLASSIC_ACI_BYLAYER",
        dxfattribs={"height": 5.0, "insert": (10.0, 70.0), "layer": "ACI_GREEN_LAYER", "color": 256},
    )

    # 5. Block containing:
    #    - explicit 24-bit RGB TEXT inside block
    #    - layer "0" ByBlock (color=0) TEXT inheriting parent INSERT's 24-bit RGB
    #    - layer "0" ByLayer (color=256) TEXT inheriting parent INSERT's layer RGB
    blk = doc.blocks.new(name="RGB_PROBE_BLK")
    bt_exp = blk.add_text("BLK_EXPLICIT_RGB", dxfattribs={"height": 4.0, "insert": (0.0, 0.0)})
    bt_exp.rgb = ORANGE_RGB

    blk.add_text(
        "BLK_BYBLOCK_ON_ZERO",
        dxfattribs={"height": 4.0, "insert": (0.0, -8.0), "layer": "0", "color": 0},
    )
    blk.add_attdef(
        tag="STATUS",
        text="DEFAULT",
        insert=(0.0, -16.0),
        dxfattribs={"height": 4.0, "layer": "0", "color": 0},
    )

    # Insert #1: on layer "0", parent INSERT has explicit 24-bit RGB (420 = 16744448)
    ins_rgb = msp.add_blockref("RGB_PROBE_BLK", (80.0, 100.0), dxfattribs={"layer": "0"})
    ins_rgb.rgb = ORANGE_RGB
    att = ins_rgb.add_attrib("STATUS", "ATT_BYBLOCK_RGB", (80.0, 84.0), dxfattribs={"height": 4.0, "layer": "0", "color": 0})
    assert att.dxf.color == 0

    # 6. Block with layer-"0" ByLayer child inserted onto TC_ORANGE_LAYER
    blk_ly0 = doc.blocks.new(name="ZERO_BYLAYER_BLK")
    blk_ly0.add_text(
        "BLK_LAYER0_BYLAYER_INHERIT",
        dxfattribs={"height": 4.0, "insert": (0.0, 0.0), "layer": "0", "color": 256},
    )
    msp.add_blockref(
        "ZERO_BYLAYER_BLK",
        (80.0, 60.0),
        dxfattribs={"layer": "TC_ORANGE_LAYER", "color": 256},
    )

    # 7. Nested 2-level INSERT chain: OUTER_INS (explicit RGB) -> MID_INS (ByBlock) -> INNER TEXT (ByBlock)
    blk_inner = doc.blocks.new(name="INNER_BYBLOCK_BLK")
    blk_inner.add_text(
        "NESTED_BYBLOCK_RGB",
        dxfattribs={"height": 4.0, "insert": (0.0, 0.0), "layer": "0", "color": 0},
    )
    blk_outer = doc.blocks.new(name="OUTER_WRAP_BLK")
    blk_outer.add_blockref(
        "INNER_BYBLOCK_BLK",
        (0.0, 0.0),
        dxfattribs={"layer": "0", "color": 0},
    )
    ins_outer = msp.add_blockref("OUTER_WRAP_BLK", (80.0, 40.0), dxfattribs={"layer": "0"})
    ins_outer.rgb = ORANGE_RGB

    doc.saveas(path)
    return path


def test_issue45_inspect_and_query_preserve_24bit_rgb_across_inheritance_chains(
    tmp_path: Path,
) -> None:
    (tmp_path / ".git").mkdir()
    dxf = _make_true_color_matrix_dxf(tmp_path / "true_color_matrix.dxf")

    expected_orange_texts = {
        "TOP_EXPLICIT_RGB",
        "TOP_BYLAYER_RGB",
        "BLK_EXPLICIT_RGB",
        "BLK_BYBLOCK_ON_ZERO",
        "ATT_BYBLOCK_RGB",
        "BLK_LAYER0_BYLAYER_INHERIT",
        "NESTED_BYBLOCK_RGB",
    }

    # 1. CLI `inspect --json` (summary mode) and `inspect --full --json` (streaming mode)
    for extra_flags in (["--json"], ["--full", "--json"]):
        cp_ins = _run_cli(["inspect", str(dxf), *extra_flags], cwd=tmp_path)
        assert cp_ins.returncode == 0, cp_ins.stderr
        ins_payload = json.loads(cp_ins.stdout)["inspect"]
        by_text = {item["text"]: item for item in ins_payload["texts"]}

        for label in expected_orange_texts:
            assert label in by_text, f"missing {label} in inspect ({extra_flags})"
            assert by_text[label].get("rgb") == [255, 128, 0], (extra_flags, label, by_text[label])
            assert isinstance(by_text[label]["aci"], int)

        # Explicit entity ACI overrides layer True-Color; classic ACI omits `rgb`
        assert by_text["EXPLICIT_ACI_ON_TC_LAYER"]["aci"] == 1
        assert "rgb" not in by_text["EXPLICIT_ACI_ON_TC_LAYER"]
        assert by_text["CLASSIC_ACI_BYLAYER"]["aci"] == 3
        assert "rgb" not in by_text["CLASSIC_ACI_BYLAYER"]

    # 2. CLI `query --type ANY_TEXT --json`
    cp_q_text = _run_cli(["query", str(dxf), "--type", "ANY_TEXT", "--json"], cwd=tmp_path)
    assert cp_q_text.returncode == 0, cp_q_text.stderr
    q_entities = json.loads(cp_q_text.stdout)["entities"]
    q_by_text = {ent["text"]: ent for ent in q_entities if ent.get("text")}

    for label in expected_orange_texts:
        assert label in q_by_text, f"missing {label} in query --type ANY_TEXT"
        assert q_by_text[label].get("rgb") == [255, 128, 0], (label, q_by_text[label])
        assert isinstance(q_by_text[label]["aci"], int)

    assert q_by_text["EXPLICIT_ACI_ON_TC_LAYER"]["aci"] == 1
    assert "rgb" not in q_by_text["EXPLICIT_ACI_ON_TC_LAYER"]
    assert q_by_text["CLASSIC_ACI_BYLAYER"]["aci"] == 3
    assert "rgb" not in q_by_text["CLASSIC_ACI_BYLAYER"]

    # 3. Unfiltered paged CLI `query` (exercises shallow/windowed QueryPage & non-text geometry)
    cp_q_all = _run_cli(["query", str(dxf), "--limit", "50", "--json"], cwd=tmp_path)
    assert cp_q_all.returncode == 0, cp_q_all.stderr
    all_ents = json.loads(cp_q_all.stdout)["entities"]
    lines = [e for e in all_ents if e["etype"] == "LINE"]
    assert len(lines) == 1
    assert lines[0].get("rgb") == [255, 128, 0]
    assert isinstance(lines[0]["aci"], int)

    # 4. MCP `cad_inspect` and `cad_query` parity
    mcp_reqs = b"".join(
        [
            json.dumps(_call_msg(1, "cad_inspect", {"file": str(dxf), "full": True})).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(2, "cad_query", {"file": str(dxf), "types": "ANY_TEXT"})
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(3, "cad_query", {"file": str(dxf), "text": "BLK_BYBLOCK_ON_ZERO"})
            ).encode("utf-8")
            + b"\n",
        ]
    )
    cp_mcp = _run_mcp_batch(mcp_reqs, cwd=tmp_path)
    assert cp_mcp.returncode == 0, cp_mcp.stderr.decode("utf-8", "replace")
    mcp_res = {
        r["id"]: json.loads(r["result"]["content"][0]["text"])
        for r in map(json.loads, cp_mcp.stdout.splitlines())
    }
    mcp_ins_texts = {t["text"]: t for t in mcp_res[1]["texts"]}
    mcp_q_texts = {e["text"]: e for e in mcp_res[2]["entities"] if e.get("text")}
    for label in expected_orange_texts:
        assert mcp_ins_texts[label]["rgb"] == [255, 128, 0]
        assert mcp_q_texts[label]["rgb"] == [255, 128, 0]
    assert mcp_res[3]["entities"][0]["rgb"] == [255, 128, 0]
