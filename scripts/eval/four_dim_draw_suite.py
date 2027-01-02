#!/usr/bin/env python3
"""Dimension 1 (`draw`): Complex Engineering Drawing, Decompile, Associative Edits & Strict Writeback.

Strictly enforces project rules (`AGENTS.md` 10 capabilities & `TEST_PLAN.md`):
  - NEVER passes `--allow-lossy-dwg` on modern drawings.
  - Tallies every task into 4 honest buckets: `strict_pass`, `diff`, `refused`, `fail`.
  - Covers historical regressions:
    * Complex 72m2 apartment build + `relocate-opening.js` transactional opening stretch (#538)
    * Parametric `ConstructionIR.patchParams` + `ezpz` constraint sketch DOF convergence (#323/#558)
    * `decompile()` 6 pitfalls: gradient RGB (#630), multi-island hatch & single scale (#546/#590),
      block `base_point` (#619), MTEXT control-code strip (#618), layer `plot:false` & lineweight (#617),
      fractional lineweight diagnostic (#616)
    * Plain `saveAs` byte-identical SHA-256 copy vs `reencode` (`paired-edit-v2`)
    * Associative hatch 4-tier split (`outline` + reverse `-delta`, `partial`, `joint`, `delete_guard`)
      + Layout PaperSpace edit (#553)
    * Real corpus strict in-place continuation + edit (`allow_lossy: false`) + ODA tag audit
      (`370` lineweight, `360` table dict, `SEQEND`, `XDATA 1001`, `DSTYLE` scale)
    * Tier-3 (`AC1015/AC1018`) true upgrade to modern `AC1027/AC1032` with 100% entity conservation
    * Headless BricsCAD `entget` reactor link check & real-drawing bidirectional ping-pong (`#9`)
"""
from __future__ import annotations

import collections
import json
import math
import shutil
from pathlib import Path
from typing import Any

import edit_fidelity_spike as spike
from four_dim_metrics import (
    CorpusItem,
    OdaDxfAuditError,
    Tally,
    added_handles_from_receipt,
    oda_batch_convert_to_dxf,
    oda_strict_compare_pair,
    run_eval,
    sha256_file,
)


def _eval_complex_and_decompile(runner: Any, repo_root: Path, work: Path, tally: Tally) -> Path | None:
    """1.1 Complex apartment + transactional opening stretch (#538) + IR/sketch + decompile 6 pitfalls."""
    apt_dir = work / "apartment"
    apt_dir.mkdir(parents=True, exist_ok=True)
    apt_js = (repo_root / "examples" / "apartment.js").read_text(encoding="utf-8")
    rc1, res1, err1 = run_eval(runner, apt_dir, apt_js)
    apt_dwg = apt_dir / "apartment-js.dwg"
    loops = (res1.get("areaLoops") or {}).get("loops") or []
    area_ok = rc1 == 0 and apt_dwg.is_file() and len(loops) == 1 and math.isclose(float(loops[0].get("area") or 0.0), 72_000_000.0, rel_tol=1e-4)
    tally.record("strict_pass" if area_ok else "fail", "draw::complex_apartment_72m2", error=None if area_ok else err1)
    if not apt_dwg.is_file():
        return None

    # Check target version of blank complex creation: default is AC1027; explicitly check Tier-1 AC1032 & AC1021!
    apt_hdr = apt_dwg.read_bytes()[:6].decode("ascii", errors="replace")
    tier1_ver_js = """
    const out = {};
    for (const ver of ["AC1032", "AC1021"]) {
      try {
        const d = new cad.Drawing({ units: "mm", version: ver });
        d.layer("WALL", { color: 7 });
        d.rect(0, 0, 6000, 4000, { layer: "WALL" });
        d.linearDim([0, 0], [6000, 0], { offset: -400, layer: "WALL" });
        const fn = "blank_" + ver + ".dwg";
        d.save(fn, { version: ver });
        out[ver] = true;
      } catch (e) {
        out[ver] = false;
      }
    }
    return out;
    """
    run_eval(runner, apt_dir, tier1_ver_js)
    for ver in ("AC1032", "AC1021"):
        p_ver = apt_dir / f"blank_{ver}.dwg"
        got_ver = p_ver.read_bytes()[:6].decode("ascii", errors="replace") if p_ver.is_file() else "NONE"
        tally.record(
            "strict_pass" if got_ver == ver else "diff",
            f"draw::tier1_blank_creation_{ver}",
            default_header=apt_hdr,
            actual_header=got_ver,
        )

    # Transactional opening relocation (#538) with allow_lossy: false
    shutil.copy2(apt_dwg, apt_dir / "source.dwg")
    reloc_js = (repo_root / "examples" / "relocate-opening.js").read_text(encoding="utf-8")
    rc2, r2, err2 = run_eval(runner, apt_dir, reloc_js)
    moved_dwg = apt_dir / "moved.dwg"
    reloc_ok = (
        rc2 == 0
        and moved_dwg.is_file()
        and r2.get("before") == [3900, 4800]
        and r2.get("after") == [4200, 5100]
        and bool((r2.get("receipt") or {}).get("ok"))
    )
    tally.record("strict_pass" if reloc_ok else "fail", "draw::relocate_opening_strict_tx_538", error=None if reloc_ok else err2)

    # Parametric ConstructionIR patchParams (#558) + ezpz fully-constrained sketch (#323)
    flange_js = (repo_root / "examples" / "flange-sketch-ir.js").read_text(encoding="utf-8")
    rc3, _res3, err3 = run_eval(runner, apt_dir, flange_js)
    q_ir = runner(["query", str(apt_dir / "flange-ir.dxf"), "--type", "CIRCLE", "--json"])[1] if rc3 == 0 else {}
    # 1 outer + 1 bore + 12 polar-patched bolt holes on the r=80 pitch circle = 14 circles (#765)
    holes = [e for e in (q_ir.get("entities") or []) if e.get("layer") == "HOLES"]
    holes_on_pitch = len(holes) == 12 and all(
        isinstance(e.get("bbox"), list)
        and len(e["bbox"]) == 4
        and math.isclose(
            math.hypot((e["bbox"][0] + e["bbox"][2]) / 2.0, (e["bbox"][1] + e["bbox"][3]) / 2.0),
            80.0,
            abs_tol=1e-4,
        )
        for e in holes
    )
    ir_ok = rc3 == 0 and int(q_ir.get("total") or 0) == 14 and holes_on_pitch
    tally.record("strict_pass" if ir_ok else "fail", "draw::parametric_ir_patch_12_bolts_558", circles=q_ir.get("total"), error=None if ir_ok else err3)

    # Decompile 6 historical pitfalls (#546, #590, #616, #617, #618, #619, #630) + plain saveAs SHA-256
    dec_dir = work / "decompile_pitfalls"
    dec_dir.mkdir(parents=True, exist_ok=True)
    dec_js = """
    // Negative test for #616 fractional lineweight clarity
    let fracMsg = "";
    try {
      const bad = new cad.Drawing({ units: "mm" });
      bad.layer("BAD", { lineweight: 0.5 });
      bad.save("bad.dwg");
    } catch (e) {
      fracMsg = String(e.message || e);
    }

    const d = new cad.Drawing({ units: "mm" });
    d.layer("A-WALL", { color: 7, lineweight: "0.35mm" });
    d.layer("A-NOPLOT", { color: 1, plot: false, lineweight: 50 });
    d.layer("A-HATCH", { color: 3 });
    d.block("TAG_BLK", (b) => {
      b.rect(0, 0, 200, 100, { layer: "A-WALL" });
    }, { base_point: [100, 50] });
    d.insert("TAG_BLK", 1000, 1000, { layer: "A-WALL" });
    // Separate 2-island pattern hatch (#590) with scale=15 (#546 must not square to 225)
    d.hatch([[0, 0], [1000, 0], [1000, 1000], [0, 1000]], { pattern: "ANSI31", scale: 15, layer: "A-HATCH" });
    d.hatch([[2000, 0], [3000, 0], [3000, 1000], [2000, 1000]], {
      gradient: { name: "LINEAR", angle_deg: 0, colors: [{ pos: 0, rgb: [20, 120, 220] }, { pos: 1, rgb: [240, 200, 40] }] },
      layer: "A-HATCH"
    });
    d.mtext(200, 1500, "\\A1;首行说明\\P第二行内容", { height: 120, width: 1200, layer: "A-WALL" });
    d.save("orig.dwg");

    const doc = cad.open("orig.dwg");
    doc.saveAs("plain_copy.dwg");
    const dec1 = doc.decompile();
    doc.close();

    // Execute decompiled JS code to materialize recompiled.dwg (replace output filename)
    return {
      fracGuardOk: fracMsg.includes("hundredths of mm"),
      layers1: dec1.layers,
      code: dec1.code,
      insOrigBbox: cad.query("orig.dwg", { instances: true }).instances[0].bbox,
      mtextOrig: cad.query("orig.dwg", { type: "MTEXT" }).entities[0].text
    };
    """
    rc4, d4, err4 = run_eval(runner, dec_dir, dec_js)
    if rc4 != 0 or not d4:
        tally.record("fail", "draw::decompile_6_pitfalls_and_copy_sha256", error=err4)
        return apt_dwg

    copy_byte_identical = sha256_file(dec_dir / "orig.dwg") == sha256_file(dec_dir / "plain_copy.dwg")
    tally.record("strict_pass" if copy_byte_identical else "fail", "draw::plain_saveas_sha256_byte_identical")

    # Run the decompiled code itself to verify roundtrip compilation & base_point / noplot / gradient preservation
    re_code = str(d4["code"]).replace('"decompiled.dxf"', '"recompiled.dwg"').replace("'decompiled.dxf'", "'recompiled.dwg'")
    if "recompiled.dwg" not in re_code:
        re_code = re_code + '\nd.save("recompiled.dwg");\n'
    re_js_path = dec_dir / "recompile_pitfalls.js"
    re_js_path.write_text(re_code, encoding="utf-8")
    rc5, _, err5 = runner(["eval", "--workspace", str(dec_dir), "--json", "--file", str(re_js_path)])
    verify_js = """
    const doc2 = cad.open("recompiled.dwg");
    const dec2 = doc2.decompile();
    doc2.close();
    const ins2 = cad.query("recompiled.dwg", { instances: true }).instances[0];
    const hatches2 = cad.query("recompiled.dwg", { type: "HATCH" }).total;
    const mt2 = cad.query("recompiled.dwg", { type: "MTEXT" }).entities[0].text;
    return { layers2: dec2.layers, ins2Bbox: ins2 ? ins2.bbox : null, hatches2, mt2, code2: dec2.code };
    """
    rc6, d6, err6 = run_eval(runner, dec_dir, verify_js)
    noplot_layer = next((ly for ly in (d6.get("layers2") or []) if ly.get("name") == "A-NOPLOT"), {})
    b0 = d4.get("insOrigBbox") or [0, 0, 0, 0]
    b1 = d6.get("ins2Bbox") or [999, 999, 999, 999]
    base_pt_kept = all(abs(float(x) - float(y)) < 1e-3 for x, y in zip(b0, b1))
    scale_not_squared = "225" not in str(d6.get("code2") or "")
    rgb_kept = "220" in str(d6.get("code2") or "") and int(d6.get("hatches2") or 0) == 2
    noplot_kept = noplot_layer.get("plot") is False and "50" in str(noplot_layer.get("line_weight"))
    mtext_clean = "\\A1;" not in str(d6.get("mt2") or "") and "首行说明" in str(d6.get("mt2") or "")
    dec_ok = (
        rc5 == 0
        and rc6 == 0
        and bool(d4.get("fracGuardOk"))
        and base_pt_kept
        and scale_not_squared
        and rgb_kept
        and noplot_kept
        and mtext_clean
    )
    tally.record(
        "strict_pass" if dec_ok else "diff",
        "draw::decompile_6_pitfalls_roundtrip",
        base_pt_kept=base_pt_kept,
        scale_not_squared=scale_not_squared,
        rgb_kept=rgb_kept,
        noplot_kept=noplot_kept,
        mtext_clean=mtext_clean,
        error=None if dec_ok else (err5 or err6),
    )
    return apt_dwg


def _eval_associative_and_layout_edits(runner: Any, work: Path, tally: Tally) -> Path:
    """1.2 Associative hatch 4-tier split (`outline`, `partial`, `joint`, `delete_guard`) + Layout edit (#553)."""
    a_dir = work / "assoc"
    a_dir.mkdir(parents=True, exist_ok=True)
    setup_js = """
    // 1. Single closed polyline associative hatch (`outline`) + PaperSpace Layout1 (#553)
    const d1 = new cad.Drawing({ units: "mm" });
    d1.layer("WALL", { color: 7 });
    d1.layer("HATCH", { color: 3 });
    const poly = d1.addRect(0, 0, 3000, 2000, { layer: "WALL" });
    d1.hatch(poly, { associative: true, pattern: "ANSI31", scale: 20, layer: "HATCH" });
    d1.layout("Layout1", [420, 297], [{ center: [210, 148.5], size: [360, 240], view_center: [1500, 1000], view_height: 3000 }]);
    d1.save("outline_base.dwg");
    const polyHex = cad.query("outline_base.dwg", { type: "LWPOLYLINE" }).entities[0].handle_hex;
    return { polyId: polyHex };
    """
    rc0, info, err0 = run_eval(runner, a_dir, setup_js)
    if rc0 != 0 or not info:
        tally.record("fail", "draw::assoc_setup", error=err0)
        return a_dir / "outline_base.dwg"

    # Build genuine 4-LINE edge-boundary associative HATCH via ezdxf (bidirectional 330 reactor handles)
    import ezdxf as _ezdxf

    m_doc = _ezdxf.new("R2013")
    m_doc.header["$INSUNITS"] = 4
    msp = m_doc.modelspace()
    pts = [(0.0, 0.0), (3000.0, 0.0), (3000.0, 2000.0), (0.0, 2000.0)]
    lines = [msp.add_line(pts[i], pts[(i + 1) % 4]) for i in range(4)]
    hatch = msp.add_hatch(color=4)
    hatch.set_pattern_fill("ANSI31", scale=20.0)
    ep = hatch.paths.add_edge_path()
    for idx_l, ln in enumerate(lines):
        ep.add_line(pts[idx_l], pts[(idx_l + 1) % 4])
    hatch.associate(ep, lines)
    m_doc.saveas(a_dir / "multi_edge_base.dxf")
    # Convert to native binary DWG via saveAs so associative DWG engine is exercised directly
    run_eval(runner, a_dir, 'const d = cad.open("multi_edge_base.dxf"); d.saveAs("multi_edge_base.dwg", { reencode: true }); d.close(); return 1;')
    edges = [ln.dxf.handle for ln in lines]
    poly_id = json.dumps(info["polyId"])
    e0_js = json.dumps(edges[0])
    all_edges_js = json.dumps(edges)

    # (a) Outline move (+120, -70) + reopen reverse move (-120, +70) -> strict residual check
    outline_js = f"""
    const doc = cad.open("outline_base.dwg");
    doc.beginEdit().move({poly_id}, 120, -70).commit("outline_moved.dwg", {{ allow_lossy: false }});
    doc.close();
    const hMoved = cad.query("outline_moved.dwg", {{ type: "HATCH" }}).entities[0].bbox;

    const docR = cad.open("outline_moved.dwg");
    docR.beginEdit().move({poly_id}, -120, 70).commit("outline_rev.dwg", {{ allow_lossy: false }});
    docR.close();
    const hRev = cad.query("outline_rev.dwg", {{ type: "HATCH" }}).entities[0].bbox;
    return {{ hMoved, hRev }};
    """
    rc_o, ro, err_o = run_eval(runner, a_dir, outline_js)
    hm = ro.get("hMoved") or [0, 0, 0, 0]
    hr = ro.get("hRev") or [999, 999, 999, 999]
    moved_ok = rc_o == 0 and math.isclose(hm[0], 120.0, abs_tol=1e-4) and math.isclose(hm[1], -70.0, abs_tol=1e-4)
    rev_ok = rc_o == 0 and math.isclose(hr[0], 0.0, abs_tol=1e-5) and math.isclose(hr[1], 0.0, abs_tol=1e-5)
    tally.record("strict_pass" if (moved_ok and rev_ok) else ("diff" if moved_ok else "fail"), "draw::assoc_outline_move_and_reverse", error=None if moved_ok else err_o)

    # (b) Delete protection probe: default delete of associative boundary MUST refuse and publish NO file
    del_js = f"""
    let refused = false;
    const doc = cad.open("outline_base.dwg");
    try {{
      doc.beginEdit().delete({poly_id}).commit("should_not_publish.dwg", {{ allow_lossy: false }});
    }} catch (e) {{
      refused = true;
    }}
    doc.close();
    return {{ refused }};
    """
    rc_d, res_d, _ = run_eval(runner, a_dir, del_js)
    guard_ok = rc_d == 0 and bool(res_d.get("refused")) and not (a_dir / "should_not_publish.dwg").exists()
    tally.record("strict_pass" if guard_ok else "fail", "draw::assoc_default_delete_protection")

    # (c) Joint move of all 4 connected boundary lines (+120, -70)
    joint_js = f"""
    const doc = cad.open("multi_edge_base.dwg");
    doc.beginEdit().move({all_edges_js}, 120, -70).commit("joint_moved.dwg", {{ allow_lossy: false }});
    doc.close();
    return {{ h: cad.query("joint_moved.dwg", {{ type: "HATCH" }}).entities[0].bbox }};
    """
    rc_j, res_j, err_j = run_eval(runner, a_dir, joint_js)
    if rc_j == 0:
        hj = res_j.get("h") or [0, 0, 0, 0]
        j_ok = math.isclose(hj[0], 120.0, abs_tol=1e-4) and math.isclose(hj[1], -70.0, abs_tol=1e-4)
        tally.record("strict_pass" if j_ok else "diff", "draw::assoc_joint_4edge_move")
    else:
        status_j = "refused" if not (a_dir / "joint_moved.dwg").exists() else "fail"
        tally.record(status_j, "draw::assoc_joint_4edge_move", reason=err_j[:180])

    # (d) Move only the bottom edge by (0, -80).
    partial_js = f"""
    const doc = cad.open("multi_edge_base.dwg");
    doc.beginEdit().move({e0_js}, 0, -80).commit("partial_moved.dwg", {{ allow_lossy: false }});
    doc.close();
    return {{ h: cad.query("partial_moved.dwg", {{ type: "HATCH" }}).entities[0].bbox }};
    """
    rc_p, res_p, err_p = run_eval(runner, a_dir, partial_js)
    if rc_p == 0 and (a_dir / "partial_moved.dwg").is_file():
        hp = res_p.get("h") or [0, 0, 0, 0]
        p_ok = math.isclose(hp[1], -80.0, abs_tol=1e-3)
        tally.record("strict_pass" if p_ok else "diff", "draw::assoc_partial_1of4_edge_move")
    else:
        # Honest accounting: refused stays in denominator as `refused`, NEVER counted as pass!
        status_p = "refused" if not (a_dir / "partial_moved.dwg").exists() else "fail"
        tally.record(status_p, "draw::assoc_partial_1of4_edge_move", reason=err_p[:180])

    # (e) PaperSpace Layout1 in-place sheet annotation (#553)
    sheet_js = """
    const doc = cad.open("outline_base.dwg");
    doc.beginEdit().add({ type: "text", layout: "Layout1", at: [300, 25], text: "SHEET-REV-A", height: 5, layer: "WALL" }).commit("sheet_edited.dwg", { allow_lossy: false });
    doc.close();
    const qSheet = cad.query("sheet_edited.dwg", { layout: "Layout1", type: "ANY_TEXT" });
    return { count: qSheet.total, texts: qSheet.entities.map(e => e.text) };
    """
    rc_s, res_s, err_s = run_eval(runner, a_dir, sheet_js)
    txts_s = res_s.get("texts") or []
    s_ok = rc_s == 0 and any("SHEET-REV-A" in str(t) for t in txts_s)
    tally.record("strict_pass" if s_ok else "fail", "draw::paperspace_layout_sheet_edit_553", error=None if s_ok else err_s)
    return a_dir / "outline_moved.dwg"


# The adds the corpus strict edit makes inside its transaction, one entity each (`rx`/`ry` are JS locals
# of the edit script). The ODA audit expects the receipt to list exactly one added handle per entry, so
# the expected count follows from this tuple rather than from a number kept in step with the script.
_STRICT_EDIT_ADDS = (
    "tx.circle(rx + 200, ry + 200, 100);",
    "tx.line(rx, ry, rx + 400, ry);",
)


# The adds step 3 of the BricsCAD round trip makes in its one edit. As with `_STRICT_EDIT_ADDS`, the ODA
# audit expects one added handle per entry and the point count one more point per entry.
_BIDIR_STEP3_ADDS = ('.add({ type: "point", at: [37.5, 37.5] })',)


def _eval_corpus_strict_edits(
    runner: Any,
    items: list[CorpusItem],
    oda_bin: str | None,
    dwgread_fn: Any,
    work: Path,
    tally: Tally,
) -> None:
    """1.3 Real corpus strict zero-lossy continuation & edit + ODA tag audit + Tier-3 true upgrade."""
    c_dir = work / "corpus_edits"
    c_dir.mkdir(parents=True, exist_ok=True)
    oda_pairs: list[tuple[str, Path, Path, set[str]]] = []

    for idx, item in enumerate(items):
        if item.ext not in {".dwg", ".dxf"} or item.tier == "frozen_compat":
            continue
        sub = c_dir / f"c_{idx:03d}"
        sub.mkdir(parents=True, exist_ok=True)
        src_copy = sub / f"src{item.ext}"
        shutil.copy2(item.path, src_copy)
        orig_sha = sha256_file(src_copy)

        if item.tier == "tier3_legacy_import":
            # Tier 3 (`AC1015/AC1018`): upgrade via decompile -> modern AC1032/AC1027 DWG, 100% entity conservation
            up_js = f"""
            const srcDoc = cad.open({json.dumps(src_copy.name)});
            const vis0 = (srcDoc.inspect().inspect || srcDoc.inspect()).visible_entities || 0;
            const dec = srcDoc.decompile();
            srcDoc.close();
            return {{ vis0, code: dec.code }};
            """
            rc_u, res_u, err_u = runner(["eval", "--allow-external-xrefs", "--workspace", str(sub), "--json", "--code", up_js])
            du = res_u.get("result") or {}
            if rc_u != 0 or "code" not in du:
                tally.record("refused" if "Unsupported" in err_u else "fail", f"tier3_upgrade::{item.rel_id}", reason=err_u[:160])
                continue
            up_code = str(du["code"]).replace('"decompiled.dxf"', '"upgraded.dwg"').replace("'decompiled.dxf'", "'upgraded.dwg'")
            if "upgraded.dwg" not in up_code:
                up_code += '\nd.save("upgraded.dwg");\n'
            up_js_path = sub / "tier3_upgrade.js"
            up_js_path.write_text(up_code, encoding="utf-8")
            rc_b, _, err_b = runner(["eval", "--workspace", str(sub), "--json", "--file", str(up_js_path)])
            up_dwg = sub / "upgraded.dwg"
            if rc_b != 0 or not up_dwg.is_file():
                tally.record("diff", f"tier3_upgrade::{item.rel_id}", reason=err_b[:160])
                continue
            hdr = up_dwg.read_bytes()[:6].decode("ascii", errors="replace")
            _, ins2, _ = runner(["inspect", str(up_dwg), "--json"])
            vis2 = int(((ins2.get("inspect") or ins2).get("visible_entities")) or 0)
            vis0 = int(du.get("vis0") or 0)
            # Zero 5% forgiveness: upgraded modern DWG must be AC1027/AC1032 and conserve 100% of visible entities!
            if hdr in {"AC1027", "AC1032"} and vis2 == vis0 and sha256_file(src_copy) == orig_sha:
                tally.record("strict_pass", f"tier3_upgrade::{item.rel_id}", upgraded_to=hdr, entities=vis2)
            else:
                tally.record("diff", f"tier3_upgrade::{item.rel_id}", upgraded_to=hdr, vis_before=vis0, vis_after=vis2)
            continue

        # Tier 1 (`AC1032/AC1021`) & Tier 2 (`AC1024/AC1027`): STRICT `allow_lossy: false` continuation & edit!
        out_file = sub / f"edited{item.ext}"
        edit_js = f"""
        const doc = cad.open({json.dumps(src_copy.name)}, {{ layout: "Model" }});
        const ins = doc.inspect().inspect || doc.inspect();
        const bb = ins.bbox || {{ xmin: 0, ymin: 0, xmax: 1000, ymax: 1000 }};
        const rx = (bb.xmax !== undefined ? bb.xmax : bb[2]) + 500.0;
        const ry = (bb.ymin !== undefined ? bb.ymin : bb[1]);
        const tx = doc.beginEdit();
        {chr(10).join(_STRICT_EDIT_ADDS)}
        const receipt = tx.commit({json.dumps(out_file.name)}, {{ allow_lossy: false, include_changes: true }});
        doc.close();
        return receipt;
        """
        rc_e, res_e, err_e = runner(["eval", "--allow-external-xrefs", "--workspace", str(sub), "--json", "--code", edit_js])
        if sha256_file(src_copy) != orig_sha:
            tally.record("fail", f"strict_edit::{item.rel_id}", reason="source copy mutated!")
            continue
        if rc_e != 0 or not out_file.is_file():
            # If guard cleanly refused without leaving a corrupt partial file -> honest `refused`!
            if not out_file.exists():
                tally.record("refused", f"strict_edit::{item.rel_id}", ver=item.dwg_version, reason=err_e[:180])
            else:
                tally.record("fail", f"strict_edit::{item.rel_id}", ver=item.dwg_version, reason=err_e[:180])
            continue

        # Check version preservation + LibreDWG core error non-increase
        same_ver = True
        if item.ext == ".dwg":
            same_ver = out_file.read_bytes()[:6].decode("ascii", errors="replace") == item.dwg_version
        dr_before = dwgread_fn(src_copy)
        dr_after = dwgread_fn(out_file)
        dr_ok = dr_before is None or dr_after is None or dr_after <= dr_before
        if not (same_ver and dr_ok):
            tally.record("fail", f"strict_edit::{item.rel_id}", same_ver=same_ver, dwgread_before=dr_before, dwgread_after=dr_after)
            continue

        if oda_bin and item.ext == ".dwg":
            # The added entities take handles the ODA export gave its own objects in the source copy.
            added = added_handles_from_receipt(res_e.get("result") or {})
            if len(added) != len(_STRICT_EDIT_ADDS):
                tally.record(
                    "fail",
                    f"strict_edit::{item.rel_id}",
                    reason=f"receipt lists {len(added)} of {len(_STRICT_EDIT_ADDS)} added handles",
                )
                continue
            oda_pairs.append((item.rel_id, src_copy, out_file, added))
        else:
            tally.record("strict_pass", f"strict_edit::{item.rel_id}", ver=item.dwg_version)

    # Batch ODA -> ACAD2018 DXF tag-level verification for all published DWG edits
    if oda_bin and oda_pairs:
        dwg_map: dict[str, Path] = {}
        for idx, (_, b_p, a_p, _) in enumerate(oda_pairs):
            dwg_map[f"b_{idx}"] = b_p
            dwg_map[f"a_{idx}"] = a_p
        dxfs = oda_batch_convert_to_dxf(oda_bin, dwg_map, timeout=120)
        for idx, (rel_id, _, _, excl) in enumerate(oda_pairs):
            bd, ad = dxfs.get(f"b_{idx}"), dxfs.get(f"a_{idx}")
            if not bd or not ad:
                tally.record("fail", f"strict_edit::{rel_id}", reason="ODA conversion failed")
                continue
            try:
                cmp_res = oda_strict_compare_pair(bd, ad, excl)
            except OdaDxfAuditError as exc:
                tally.record("fail", f"strict_edit::{rel_id}", reason=f"ODA tag audit: {exc}"[:240])
                continue
            status = "strict_pass" if cmp_res["strict_clean"] else "diff"
            tally.record(status, f"strict_edit::{rel_id}", oda_tag_audit=cmp_res)


def _record_counts(rows: list[dict[str, Any]]) -> collections.Counter[str]:
    return collections.Counter(json.dumps(r, sort_keys=True) for r in rows)


def _check_apartment_move(cli: Any, runner: Any, base: Path, tally: Tally) -> None:
    case = "draw::single_entity_move_only_1_changed_and_restored"

    def query(path: Path):
        rc, data, error = runner(["query", str(path), "--limit", "500", "--json"])
        if rc or data.get("truncated") or not data.get("entities"):
            tally.record("fail", case, reason=error or "missing or incomplete apartment query")
            return None
        return data

    current = query(base)
    if not current:
        return
    original = current["entities"]
    circle = next((e for e in original if e["etype"] == "CIRCLE" and not e.get("insert_handle_path")
                   and not e.get("block_path")), None)
    if not circle:
        tally.record("fail", case, reason="no editable model circle")
        return
    handle = circle["handle_hex"]
    moved = []
    for step, delta in enumerate(([250, 100], [-250, -100]), 1):
        target = base.with_name(f"apt_m{step}.dwg")
        op = {"op": "move", "handle_hex": handle, "etype": "CIRCLE", "delta": delta}
        ok, error = cli.edit(base, current["snapshot_version"], op, target, handle)
        if not ok:
            tally.record("fail", case, step=step, reason=error)
            return
        current = query(target)
        if not current:
            return
        if step == 1:
            moved = current["entities"]
        base = target

    before, after = _record_counts(original), _record_counts(moved)
    translated = {**circle, "bbox": [v + d for v, d in zip(circle["bbox"], [250, 100] * 2)]}
    verified = (before - after == _record_counts([circle]) and after - before == _record_counts([translated]))
    restored = _record_counts(current["entities"]) == before
    tally.record("strict_pass" if verified and restored else "diff", case, total_records=len(original),
                 changed_cnt=sum((before - after).values()), translated=verified, restored=restored)


def _attribute_edit_matches(before: collections.Counter[str], rows: list[dict[str, Any]],
                            item: dict[str, Any], tag: str) -> bool:
    """Require one edited INSERT. Preserve all other instances, including duplicates and nested rows."""
    after = _record_counts(rows)
    added = after - before
    if added.total() != 1 or before - after != _record_counts([item]):
        return False
    actual = json.loads(next(iter(added)))
    expected = {**item, "attribs": {**item["attribs"], tag: spike.ATTR_VALUE}}
    # A longer attribute value can expand the edited INSERT's text bounds.
    if "bbox" in item and actual.get("bbox") != item["bbox"]:
        bbox = actual.get("bbox")
        if not (isinstance(bbox, list) and len(bbox) == 4
                and all(type(v) in (int, float) and math.isfinite(v) for v in bbox)
                and bbox[0] <= bbox[2] and bbox[1] <= bbox[3]):
            return False
        expected["bbox"] = bbox
    return actual == expected


def _check_block_attributes(cli: spike.Cli, source: Path, work: Path, tally: Tally,
                            *, dynamic_mode: str | None = None) -> dict[str, Any]:
    dynamic = dynamic_mode is not None
    prefix = "dyn" if dynamic else "door"
    rows, snap, error = cli.query(source, "INSERT") if source.is_file() else (None, None, "missing fixture")
    candidates = spike.attribute_candidates(rows or [])
    if dynamic:
        candidates = [c for c in candidates if c.get("is_dynamic_block")]
    sample = candidates
    if dynamic and dynamic_mode != "full" and len(candidates) > 8:
        sample = candidates[:4] + candidates[-4:]

    before = _record_counts(rows or [])
    reasons: collections.Counter[str] = collections.Counter()
    passed = 0
    for idx, item in enumerate(sample):
        handle, tag = item["handle_hex"], min(item["attribs"])
        target = work / f"{prefix}_attr_{idx}.dwg"
        op = {"op": "set", "handle_hex": handle, "attributes": {tag: spike.ATTR_VALUE}}
        ok, message = cli.edit(source, snap, op, target, handle)
        if not ok:
            if dynamic and target.exists():
                tally.record("fail", f"draw::dynamic_block_partial_file_{handle}")
            reasons[spike.classify_refusal(message or "")] += 1
            continue
        if not target.is_file():
            error = "successful edit produced no drawing"
            continue
        current, _, read_error = cli.query(target, "INSERT")
        if current is None:
            error = read_error or "cannot reopen edited drawing"
        elif _attribute_edit_matches(before, current, item, tag):
            passed += 1

    if not dynamic:
        stats: dict[str, Any] = {"ok": passed, "total": len(candidates)}
        status = "strict_pass" if len(candidates) == passed == 6 else "fail"
        tally.record(status, "draw::static_block_attributes_6of6", **stats)
        return stats

    stats = {"total_in_drawing": len(candidates), "tested": len(sample), "ok": passed,
             "refused_reasons": dict(reasons)}
    if error or not sample:
        status = "fail"
        stats["reason"] = error or "missing dynamic block candidates"
    elif passed == len(sample):
        status = "strict_pass"
    elif reasons.total() == len(sample):
        status = "refused"
    else:
        status = "diff"
    tally.record(status, "draw::dynamic_block_attributes_ac1021", **stats)
    return stats


def _eval_52check_block_attrs_text_xref(
    bin_path: str,
    runner: Any,
    repo_root: Path,
    mode: str,
    work: Path,
    tally: Tally,
) -> dict[str, Any]:
    """52-check matrix: static vs dynamic block attributes, single-entity move/restore, text spike, 2-round continue & xref."""
    s_dir = work / "spike_52"
    s_dir.mkdir(parents=True, exist_ok=True)
    cli = spike.Cli(bin_path)

    # 1. Static block attributes (`examples/door-array.json`: 6/6 independent edits, other 5 unchanged)
    door_dwg = s_dir / "door.dwg"
    runner(["annotate", "--create", str(repo_root / "examples" / "door-array.json"), "-o", str(door_dwg), "--json"])
    _check_block_attributes(cli, door_dwg, s_dir, tally)

    # 2. Dynamic block attributes (121 dynamic blocks in AC1021)
    dyn_fixture = repo_root / "tests" / "fixtures" / "public_dwgs" / "blocks_and_tables_-_metric.dwg"
    dyn_stats = _check_block_attributes(cli, dyn_fixture, s_dir, tally, dynamic_mode=mode)

    # 3. Single-entity move (+250, +100) and move-back on apartment.json (only 1 record changes, 100% restored)
    apt_create = s_dir / "apt_move_base.dwg"
    runner(["annotate", "--create", str(repo_root / "examples" / "apartment.json"), "-o", str(apt_create), "--json"])
    _check_apartment_move(cli, runner, apt_create, tally)

    # 4. Mixed CJK/Greek/Latin top-level TEXT edit + relative Xref strict save + Xref overlay (Model vs Layout)
    pub_dir = repo_root / "tests" / "fixtures" / "public_dwgs"
    txt_ok, txt_cands = 0, 0
    for name in ("title-block.dwg", "canteen.dwg", "map-of-uae.dwg", "blocks_and_tables_-_metric.dwg"):
        fp = pub_dir / name
        if not fp.is_file():
            continue
        t_rows, t_snap, _ = cli.query(fp, "TEXT")
        top_t = [r for r in (t_rows or []) if not r.get("insert_handle_path")]
        if not top_t:
            continue
        txt_cands += 1
        th = top_t[0]["handle_hex"]
        t_out = s_dir / f"txt_{fp.stem}.dwg"
        ok_t, _ = cli.edit(fp, t_snap, {"op": "set", "handle_hex": th, "value": spike.TEXT_VALUE}, t_out, th)
        if ok_t and t_out.is_file():
            back_t, _, _ = cli.query(t_out, "TEXT")
            hit = next((r for r in (back_t or []) if r.get("handle_hex") == th), None)
            if hit and hit.get("text") == spike.TEXT_VALUE:
                txt_ok += 1
    if txt_cands > 0:
        tally.record("strict_pass" if txt_ok == txt_cands else "diff", "draw::mixed_unicode_text_edit_readback", ok=txt_ok, total=txt_cands)

    xref_src = pub_dir / "new-office-layout-with-xref.dwg"
    if xref_src.is_file():
        x_dir = s_dir / "xref_copy"
        shutil.copytree(pub_dir, x_dir)
        x_in = x_dir / "new-office-layout-with-xref.dwg"
        x_out = x_dir / "office_noted.dwg"
        rc_x, _, err_x = runner(["annotate", "--allow-external-xrefs", str(x_in), "--note", "100,100,XREF-OK", "--strict-lossless", "-o", str(x_out), "--json"])
        _, q_xi, _ = runner(["query", "--allow-external-xrefs", str(x_out), "--type", "INSERT", "--json"]) if rc_x == 0 else (1, {}, "")
        tally.record(
            "strict_pass" if (rc_x == 0 and x_out.is_file() and int(q_xi.get("total") or 0) >= 31) else "diff",
            "draw::strict_save_with_relative_xref",
            inserts_kept=q_xi.get("total"),
            error=None if rc_x == 0 else err_x[:160],
        )

    # Xref overlay on Model (supported) vs PaperSpace Layout sheet (currently refused on layout active drawing)
    if apt_create.is_file():
        ov_m = s_dir / "overlay_model.dwg"
        rc_om, _, _ = runner(["annotate", str(apt_create), "--note", "0,0,OV-M", "--xref-overlay", "-o", str(ov_m), "--json"])
        tally.record("strict_pass" if (rc_om == 0 and ov_m.is_file()) else "diff", "draw::xref_overlay_model_space")
    layout_src = pub_dir / "lineweights.dwg"
    if layout_src.is_file():
        ov_l = s_dir / "overlay_layout.dwg"
        rc_ol, _, err_ol = runner(["annotate", str(layout_src), "--note", "0,0,OV-L", "--xref-overlay", "-o", str(ov_l), "--json"])
        if rc_ol == 0 and ov_l.is_file():
            tally.record("strict_pass", "draw::xref_overlay_layout_space")
        else:
            tally.record("refused" if not ov_l.exists() else "fail", "draw::xref_overlay_layout_space", reason=err_ol[:160])

    return dyn_stats


def _eval_bricscad_reactor_and_pingpong(
    runner: Any,
    bricscad_runner: Any,
    oda_bin: str | None,
    repo_root: Path,
    apt_dwg: Path | None,
    assoc_dwg: Path,
    work: Path,
    tally: Tally,
) -> dict[str, Any]:
    """1.4 Headless BricsCAD `entget` reactor check + apartment ping-pong + Tier-1 AC1032/AC1021 real corpus bidirectional edit!"""
    if bricscad_runner is None or apt_dwg is None or not apt_dwg.is_file():
        return {"skipped": True}
    p_dir = work / "bricscad_pingpong"
    p_dir.mkdir(parents=True, exist_ok=True)
    apt_in = p_dir / "apt_r1.dwg"
    apt_bc = p_dir / "apt_r2_bc.dwg"
    assoc_in = p_dir / "assoc_check.dwg"
    shutil.copy2(apt_dwg, apt_in)
    if assoc_dwg.is_file():
        shutil.copy2(assoc_dwg, assoc_in)

    meta_out = p_dir / "bc_check.txt"
    lsp_file = p_dir / "verify_links.lsp"
    lsp_file.write_text(
        f"""
(defun c:BC_VERIFY (/ f ssH ent ed assocFlag)
  (setq f (open "{str(meta_out).replace(chr(92), '/')}" "w"))
  (setq ssH (ssget "_X" '((0 . "HATCH"))))
  (if (and ssH (> (sslength ssH) 0))
    (progn
      (setq ent (ssname ssH 0)
            ed (entget ent)
            assocFlag (cdr (assoc 71 ed)))
      (write-line (strcat "HATCH_ASSOC_71=" (itoa (if assocFlag assocFlag 0))) f)
      (write-line (strcat "HATCH_SRC_330_COUNT=" (itoa (vl-list-length (vl-remove-if-not '(lambda (x) (= (car x) 330)) ed)))) f)
    )
    (write-line "HATCH_ASSOC_71=NONE" f)
  )
  (close f)
)
""",
        encoding="utf-8",
    )

    scr_lines = [
        '(setvar "PROXYNOTICE" 0)',
        '(setvar "FILEDIA" 0)',
        '(setvar "CMDDIA" 0)',
        '(setvar "EXPERT" 5)',
        '(setvar "AUDITCTL" 1)',
        '(setvar "SDI" 1)',
    ]
    if assoc_in.is_file():
        scr_lines.extend(
            [
                f'(command "_.OPEN" "{str(assoc_in).replace(chr(92), "/")}")',
                '(command "_.AUDIT" "_N")',
                f'(load "{str(lsp_file).replace(chr(92), "/")}")',
                "(c:BC_VERIFY)",
            ]
        )
    # Open complex 72m2 apartment, run AUDIT, natively add a Furniture circle & modify drawing in BricsCAD, SAVEAS
    scr_lines.extend(
        [
            f'(command "_.OPEN" "{str(apt_in).replace(chr(92), "/")}")',
            '(command "_.AUDIT" "_N")',
            '(entmake (list (cons 0 "CIRCLE") (cons 8 "FURN") (cons 10 (list 4500.0 5200.0 0.0)) (cons 40 350.0)))',
            f'(command "_.SAVEAS" "2018" "{str(apt_bc).replace(chr(92), "/")}")',
            '(command "_.QUIT" "_Y")',
        ]
    )
    rc_bc, log_bc = bricscad_runner(scr_lines, p_dir)
    if not apt_bc.is_file():
        tally.record("fail", "draw::bricscad_real_apartment_pingpong", reason=f"rc={rc_bc}", log=log_bc[-200:])
        return {"skipped": False, "ok": False}

    # Reopen BricsCAD-saved apartment in maiyulao-cad and perform a STRICT (`allow_lossy: false`) round-3 continuation!
    r3_js = """
    const doc = cad.open("apt_r2_bc.dwg");
    const c1 = doc.query({ type: "CIRCLE" }).total;
    const rooms1 = doc.query({ layer: "LABEL", type: "ANY_TEXT" }).total;
    doc.beginEdit().circle(2500, 5200, 260, { layer: "FURN" }).commit("apt_r3_ours.dwg", { allow_lossy: false });
    doc.close();
    const c2 = cad.query("apt_r3_ours.dwg", { type: "CIRCLE" }).total;
    const rooms2 = cad.query("apt_r3_ours.dwg", { layer: "LABEL", type: "ANY_TEXT" }).total;
    return { c1, c2, rooms1, rooms2 };
    """
    rc3, d3, err3 = run_eval(runner, p_dir, r3_js)
    kv = meta_out.read_text(encoding="utf-8", errors="replace") if meta_out.is_file() else ""
    assoc_71_ok = "HATCH_ASSOC_71=1" in kv
    ping_ok = rc3 == 0 and d3.get("c1") == 1 and d3.get("c2") == 2 and d3.get("rooms2") == 5
    tally.record(
        "strict_pass" if (ping_ok and assoc_71_ok) else ("diff" if ping_ok else "fail"),
        "draw::bricscad_real_apartment_pingpong_and_reactor",
        hatch_assoc_71_in_bricscad=assoc_71_ok,
        round3=d3,
        error=None if ping_ok else err3[:180],
    )

    # Fill `⚪ 未测`: Tier-1 AC1032 (`title-block.dwg`, save "2018") & AC1021 (`map-of-uae.dwg`, save "2007")
    # 3-step bidirectional ping-pong: Maiyulao edit -> BricsCAD AUDIT + edit + native SAVEAS -> Maiyulao strict reopen & edit!
    pub_dir = repo_root / "tests" / "fixtures" / "public_dwgs"
    tier1_bidir: list[dict[str, Any]] = []
    for ver_hdr, bc_ver, fname in (("AC1032", "2018", "title-block.dwg"), ("AC1021", "2007", "map-of-uae.dwg")):
        src_p = next(pub_dir.rglob(fname), pub_dir / fname)
        if not src_p.is_file():
            continue
        t_dir = p_dir / f"tier1_{ver_hdr}"
        t_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src_p, t_dir / "orig.dwg")
        step1_js = """
        const doc = cad.open("orig.dwg", { layout: "Model" });
        const p0 = doc.query({ type: "POINT", layout: "Model" }).total;
        doc.beginEdit().add({ type: "point", at: [12.5, 12.5] }).commit("r1_ours.dwg", { allow_lossy: false });
        doc.close();
        return { p0, p1: cad.query("r1_ours.dwg", { type: "POINT", layout: "Model" }).total };
        """
        rc_s1, res_s1, err_s1 = run_eval(runner, t_dir, step1_js)
        r1_p = t_dir / "r1_ours.dwg"
        r2_bc = t_dir / "r2_bc.dwg"
        if rc_s1 != 0 or not r1_p.is_file():
            tally.record("diff", f"draw::bricscad_tier1_bidir_{ver_hdr}", stage="step1_ours", error=err_s1[:160])
            continue
        bricscad_runner(
            [
                '(setvar "PROXYNOTICE" 0)',
                '(setvar "FILEDIA" 0)',
                '(setvar "CMDDIA" 0)',
                '(setvar "EXPERT" 5)',
                '(setvar "AUDITCTL" 1)',
                '(setvar "SDI" 1)',
                f'(command "_.OPEN" "{str(r1_p).replace(chr(92), "/")}")',
                '(command "_.AUDIT" "_N")',
                '(entmake (list (cons 0 "POINT") (cons 8 "0") (cons 10 (list 25.0 25.0 0.0))))',
                f'(command "_.SAVEAS" "{bc_ver}" "{str(r2_bc).replace(chr(92), "/")}")',
                '(command "_.QUIT" "_Y")',
            ],
            t_dir,
        )
        if not r2_bc.is_file():
            tally.record("fail", f"draw::bricscad_tier1_bidir_{ver_hdr}", stage="step2_bricscad")
            continue
        step3_js = f"""
        const doc = cad.open("r2_bc.dwg", {{ layout: "Model" }});
        const p2 = doc.query({{ type: "POINT", layout: "Model" }}).total;
        const rec = doc.beginEdit(){"".join(_BIDIR_STEP3_ADDS)}.commit("r3_ours.dwg", {{ allow_lossy: false, include_changes: true }});
        doc.close();
        return {{ p2, p3: cad.query("r3_ours.dwg", {{ type: "POINT", layout: "Model" }}).total, receipt: rec }};
        """
        rc_s3, s3_res, err_s3 = run_eval(runner, t_dir, step3_js)
        r3_p = t_dir / "r3_ours.dwg"
        p0 = int(res_s1.get("p0") or 0)
        p3 = int(s3_res.get("p3") or -1)
        added_handles = added_handles_from_receipt(s3_res.get("receipt") or {})
        hdr3 = r3_p.read_bytes()[:6].decode("ascii", errors="replace") if r3_p.is_file() else "NONE"
        adt_txt = (t_dir / "r1_ours.adt").read_text(encoding="utf-8", errors="replace").lower() if (t_dir / "r1_ours.adt").is_file() else ""
        adt_clean = (not adt_txt) or ("errors found 0" in adt_txt) or ("errors: 0" in adt_txt) or ("0 error" in adt_txt)
        oda_ok = True
        oda_error = None
        if oda_bin and r2_bc.is_file() and r3_p.is_file():
            dxfs = oda_batch_convert_to_dxf(oda_bin, {"r2": r2_bc, "r3": r3_p}, timeout=60)
            if dxfs.get("r2") and dxfs.get("r3"):
                # Without the added point's handle the audit can't tell it from an untouched object.
                if len(added_handles) != len(_BIDIR_STEP3_ADDS):
                    oda_ok = False
                    oda_error = f"receipt lists {len(added_handles)} of {len(_BIDIR_STEP3_ADDS)} added handles"
                else:
                    try:
                        oda_ok = oda_strict_compare_pair(dxfs["r2"], dxfs["r3"], added_handles)["strict_clean"]
                    except OdaDxfAuditError as exc:
                        oda_ok, oda_error = False, str(exc)[:240]
        # One point from step 1, one from BricsCAD, then one per step-3 add.
        ok_bd = rc_s3 == 0 and r3_p.is_file() and hdr3 == ver_hdr and p3 == p0 + 2 + len(_BIDIR_STEP3_ADDS) and adt_clean and oda_ok
        row_bd = {"version": ver_hdr, "file": fname, "points_0_to_3": [p0, p3], "hdr": hdr3, "audit_clean": adt_clean, "oda_clean": oda_ok}
        if oda_error:
            row_bd["oda_error"] = oda_error
        tier1_bidir.append(row_bd)
        tally.record(
            "strict_pass" if ok_bd else ("diff" if r3_p.is_file() and not oda_error else "fail"),
            f"draw::bricscad_tier1_bidir_{ver_hdr}",
            **row_bd,
            error=None if rc_s3 == 0 else err_s3[:160],
        )

    return {"skipped": False, "ok": ping_ok and assoc_71_ok, "reactor_meta": kv.strip(), "round3": d3, "tier1_bidirectional": tier1_bidir}


def run_draw_suite(
    *,
    bin_path: str,
    mode: str,
    runner: Any,
    bricscad_runner: Any,
    oda_bin: str | None,
    dwgread_fn: Any,
    repo_root: Path,
    corpus_sample: list[CorpusItem],
    work_dir: Path,
) -> dict[str, Any]:
    tally = Tally()
    apt_dwg = _eval_complex_and_decompile(runner, repo_root, work_dir, tally)
    assoc_dwg = _eval_associative_and_layout_edits(runner, work_dir, tally)
    dyn_stats = _eval_52check_block_attrs_text_xref(bin_path, runner, repo_root, mode, work_dir, tally)
    _eval_corpus_strict_edits(runner, corpus_sample, oda_bin, dwgread_fn, work_dir, tally)
    bc_info = _eval_bricscad_reactor_and_pingpong(runner, bricscad_runner, oda_bin, repo_root, apt_dwg, assoc_dwg, work_dir, tally)
    return {
        "tally": tally.to_dict(),
        "dynamic_block_attributes": dyn_stats,
        "bricscad_pingpong": bc_info,
    }
