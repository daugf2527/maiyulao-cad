#![cfg(feature = "cli")]
//! CLI / MCP single-source `command_dispatch` & `CadError` parity integration tests.
//!
//! Covers:
//! 1. Typed `CadErrorCode` / `CadError` -> `(code, exit_code, hint)` single-source contract.
//! 2. Strongly-typed Request `validate()` / `validate_and_route()` fail-closed boundaries.
//! 3. Live CLI (`maiyulao-cad`) vs in-process MCP (`handle_mcp_message_with_config`) parity on
//!    both success paths (`inspect`, `render` raster/PDF/SVG, `query`, `measure`) and invalid-input
//!    fail-closed error codes (`INVALID_ARGS`, `INVALID_BBOX`).

use _rust_core::render::RenderBackend;
use _rust_core::command_dispatch::{
    validate_audit_line_faces, ContextOpts, InspectPreviewOpts, InspectRequest, InspectTarget,
    LoopsRequest, MatchSymbolRequest, MeasureFlagSpec, PdfRenderRequest, QueryFlagSpec,
    RasterRenderRequest, RenderRequest, RenderRoute, StatsRequest, SvgRenderRequest,
    TileRenderRequest, DEFAULT_INSPECT_MAX_TEXTS, DEFAULT_RENDER_MAX_KB, DEFAULT_RENDER_MAX_PX,
    DEFAULT_TILE_MAX_ZOOM, DEFAULT_TILE_MIN_ZOOM, DEFAULT_TILE_SIZE,
};
use _rust_core::error_classify::{classify_error_message, CadError, CadErrorCode};
use _rust_core::mcp_stdio::{handle_mcp_message_with_config, McpServerConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir};

fn stage_fixture(tmp: &Path, name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(name);
    let dst = tmp.join(name);
    std::fs::copy(&src, &dst).unwrap_or_else(|e| panic!("copy {src:?} -> {dst:?}: {e}"));
    dst
}

fn run_cli_json(args: &[&str]) -> (i32, Value) {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "CLI {args:?} (exit={code}) did not emit JSON: {e}\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (code, parsed)
}

fn run_mcp_tool(tool: &str, arguments: Value, workspace: &Path) -> (bool, Value) {
    let cfg = McpServerConfig {
        profile: "full".to_string(),
        workspace: Some(workspace.to_path_buf()),
        allow_external_output: false,
        allow_external_xrefs: false,
        ..Default::default()
    };
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": tool,
            "arguments": arguments
        }
    });
    let resp_raw =
        handle_mcp_message_with_config(&req.to_string(), &cfg).expect("tools/call must reply");
    let resp: Value = serde_json::from_str(&resp_raw).expect("valid json-rpc response");
    assert!(
        resp.get("error").is_none(),
        "unexpected json-rpc protocol error for {tool}: {resp}"
    );
    let result = &resp["result"];
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing text payload in MCP result: {result}"));
    let body: Value = serde_json::from_str(text)
        .unwrap_or_else(|e| panic!("MCP text payload is not JSON ({e}): {text}"));
    (is_error, body)
}

#[test]
fn typed_error_enum_matches_legacy_prefix_classification() {
    let prefix_matrix: &[(&str, CadErrorCode, u8)] = &[
        ("InvalidArgs: bad flag", CadErrorCode::InvalidArgs, 2),
        ("InvalidFormat: png not allowed", CadErrorCode::InvalidArgs, 2),
        ("InvalidUnit: cubit", CadErrorCode::InvalidArgs, 2),
        ("InvalidScale: 0", CadErrorCode::InvalidArgs, 2),
        ("InvalidGapTol: -1", CadErrorCode::InvalidArgs, 2),
        ("InvalidPoint: abc", CadErrorCode::InvalidArgs, 2),
        ("InvalidBBox: nan", CadErrorCode::InvalidBBox, 2),
        ("Expected 4 comma-separated numbers, got: '1,2'", CadErrorCode::InvalidBBox, 2),
        ("RulePackError: bad toml", CadErrorCode::RulePackError, 2),
        ("UnknownTool: cad_nope", CadErrorCode::UnknownTool, 2),
        ("FileNotFound: /no/such.dwg", CadErrorCode::FileNotFound, 1),
        ("EmptyFile: no layouts", CadErrorCode::EmptyDrawing, 1),
        ("UnsupportedFormat: .obj", CadErrorCode::UnsupportedFormat, 1),
        ("UnsupportedTileFormat: webp", CadErrorCode::UnsupportedFormat, 2),
        ("UnsupportedEPSG: 99999", CadErrorCode::UnsupportedFormat, 2),
        ("LOSSY_WRITE_REFUSED: xdata lost", CadErrorCode::LossyWriteRefused, 1),
        ("LOSSY_DWG_WRITE_REFUSED: R12", CadErrorCode::LossyDwgWriteRefused, 1),
        ("ExpectedChangesMismatch: modified mismatch", CadErrorCode::ExpectedChangesMismatch, 1),
        ("ClosedWorldUnverified: diff truncated", CadErrorCode::ClosedWorldUnverified, 1),
        ("ResourceLimitExceeded: 16M entities", CadErrorCode::ResourceLimit, 1),
        ("ResourceLimitExceeded: exceeds available budget", CadErrorCode::ResourceLimit, 1),
        ("ExpansionBudgetExceeded: nested insert", CadErrorCode::ResourceLimit, 1),
        ("OutputTooLarge: > 6 MiB", CadErrorCode::OutputTooLarge, 1),
        ("DwgReadError: corrupt header", CadErrorCode::ParseError, 1),
        ("InputChanged: mtime changed", CadErrorCode::InputChanged, 1),
        ("StaleSource: gone", CadErrorCode::StaleSource, 1),
        ("AmbiguousSource: 2 hits", CadErrorCode::AmbiguousSource, 1),
        ("acadrust panicked while parsing", CadErrorCode::UpstreamPanic, 1),
        ("unexpected io failure", CadErrorCode::RuntimeError, 1),
    ];

    for &(raw, expected_code, expected_exit) in prefix_matrix {
        let err = CadError::from_message(raw);
        assert_eq!(err.code(), expected_code, "from_message code for {raw}");
        assert_eq!(err.exit_code(), expected_exit, "exit_code for {raw}");
        let classified = classify_error_message(raw);
        assert_eq!(classified, err.classify(), "classify parity for {raw}");
        assert_eq!(classified.code, expected_code.as_str());
        assert_eq!(classified.exit_code, expected_exit);
        assert_eq!(classified.error_code(), Some(expected_code));
    }
}

#[test]
fn request_validators_enforce_all_route_and_flag_boundaries() {
    // 1. InspectRequest
    let mut inspect = InspectRequest {
        file: "plan.dwg",
        layout: "auto",
        auto_rotate: true,
        fields: None,
        full: false,
        include_entities: false,
        include_occluded: false,
        max_texts: DEFAULT_INSPECT_MAX_TEXTS,
        budget_tokens: None,
        sheet_set: None,
        out: None,
        recursive: true,
        max_files: None,
        preview: Some(InspectPreviewOpts {
            out: "prev.jpg",
            theme: "dark",
            ctb: None,
            grid: true,
            max_px: 980,
            max_kb: 98,
        }),
        ctx: ContextOpts::default(),
    };
    assert!(inspect.validate().is_ok());
    assert_eq!(inspect.target_kind(), InspectTarget::FileSingleLayout);
    assert!(inspect
        .default_catalog_out_dir()
        .ends_with(".cadpeek_catalog"));

    inspect.preview = Some(InspectPreviewOpts {
        out: "",
        theme: "dark",
        ctb: None,
        grid: false,
        max_px: 980,
        max_kb: 98,
    });
    assert!(inspect.validate().is_err());

    // 2. RenderRequest route matrix
    let base_render = RenderRequest {
        file: "plan.dwg",
        out: "out.jpg",
        layout: "auto",
        auto_rotate: true,
        theme: "color",
        bbox: None,
        norm: None,
        layers: &[],
        max_px: DEFAULT_RENDER_MAX_PX,
        max_kb: DEFAULT_RENDER_MAX_KB,
        ctb: None,
        grid: false,
        font: None,
        shx_dir: None,
        labels_json: None,
        overwrite: false,
        plot: false,
        stb_layers: None,
        source: None,
        preview: false,
        chord_tol: None,
        close_gaps: None,
        split_frames: false,
        export_cad_dir: None,
        cad_format: "dwg",
        tiles: false,
        min_zoom: DEFAULT_TILE_MIN_ZOOM,
        max_zoom: DEFAULT_TILE_MAX_ZOOM,
        tile_size: DEFAULT_TILE_SIZE,
        format: None,
        epsg: None,
        renderer: RenderBackend::TinySkia,
        ctx: ContextOpts::default(),
    };

    let mut r_source = base_render.clone();
    r_source.source = Some("1A.deadbeef");
    assert_eq!(r_source.validate_and_route().unwrap(), RenderRoute::Source);

    let mut r_preview = base_render.clone();
    r_preview.preview = true;
    assert_eq!(r_preview.validate_and_route().unwrap(), RenderRoute::Preview);

    let mut r_tiles = base_render.clone();
    r_tiles.tiles = true;
    r_tiles.out = "./tiles";
    r_tiles.format = Some("geojson");
    assert_eq!(r_tiles.validate_and_route().unwrap(), RenderRoute::Tiles);

    let mut r_sf_jpg = base_render.clone();
    r_sf_jpg.split_frames = true;
    r_sf_jpg.out = "./frames_out";
    assert_eq!(
        r_sf_jpg.validate_and_route().unwrap(),
        RenderRoute::SplitFrames { export_pdf: false }
    );

    // 3. Sub-request validators fail closed
    let bad_pdf = PdfRenderRequest {
        file: "plan.dwg",
        out: "out.pdf",
        layout: "auto",
        auto_rotate: true,
        theme: "color",
        bbox: Some((0.0, 0.0, 10.0, 10.0)),
        norm: None,
        full_norm_unbounded: false,
        ctb: None,
        grid: false,
        font: None,
        split_frames: true,
        layers: None,
        plot: false,
        stb_layers: None,
        shx_dir: None,
    };
    assert!(bad_pdf.validate().is_err());

    let bad_raster = RasterRenderRequest {
        file: "plan.dwg",
        out: "out.jpg",
        layout: "auto",
        auto_rotate: true,
        theme: "invalid_theme",
        bbox: None,
        norm: None,
        max_px: 1200,
        max_kb: 100,
        ctb: None,
        grid: false,
        font: None,
        split_frames: false,
        split_frames_pdf: false,
        shx_dir: None,
        labels_json: None,
        allow_labels_overwrite: false,
        revclouds: &[],
        layers: None,
        renderer: RenderBackend::TinySkia,
    };
    assert!(bad_raster.validate().is_err());

    let bad_svg = SvgRenderRequest {
        file: "",
        out: "out.svg",
        layout: "auto",
        auto_rotate: true,
        theme: "color",
        bbox: None,
        norm: None,
        max_px: 1600,
        ctb: None,
        font: None,
        layers: None,
        shx_dir: None,
    };
    assert!(bad_svg.validate().is_err());

    let bad_tile = TileRenderRequest {
        file: "plan.dwg",
        out: "./tiles",
        layout: "auto",
        auto_rotate: true,
        theme: "color",
        min_zoom: 0,
        max_zoom: 2,
        tile_size: 256,
        format: "tiff",
        epsg: None,
        gcps: &[],
        ctb: None,
        font: None,
        shx_dir: None,
        layers: None,
    };
    let tile_err = bad_tile.validate().unwrap_err();
    assert_eq!(tile_err.code(), CadErrorCode::UnsupportedFormat);
    assert_eq!(tile_err.classify().exit_code, 2);

    // Query / Measure / Stats / Loops / MatchSymbol / Audit checks
    assert!(QueryFlagSpec {
        has_instances: true,
        has_text: true,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(MeasureFlagSpec {
        layout: "Model",
        only: Some("blocks"),
        loops: true,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(StatsRequest {
        file: "a.dwg",
        layout: "Model",
        auto_rotate: true,
        layer_csv: None,
        bbox: None,
        unit: None,
        scale: Some(-2.0),
        csv_dir: None,
        include_nonplot_layers: false,
        gap_tol: None,
        include_occluded: false,
    }
    .validate()
    .is_err());
    assert!(LoopsRequest {
        file: "a.dwg",
        layout: "Model",
        auto_rotate: true,
        layers: &[],
        bbox: Some([f64::NAN, 0.0, 10.0, 10.0]),
        min_area: 0.0,
        include_vertices: true,
        limit: 50,
        unit: None,
        scale: None,
        include_nonplot_layers: false,
        gap_tol: None,
        include_occluded: false,
    }
    .validate()
    .is_err());
    assert!(MatchSymbolRequest {
        file: "a.dwg",
        sample_bbox: [0.0, f64::INFINITY, 10.0, 10.0],
        layout: "auto",
        auto_rotate: true,
        min_score: 0.8,
        allow_scale: false,
        allow_mirror: false,
        layers: &[],
        offset: 0,
        limit: 100,
    }
    .validate()
    .is_err());
    assert!(validate_audit_line_faces("a.dwg", "all", true).is_err());
}

#[test]
fn cli_and_mcp_parity_on_inspect_render_query_measure() {
    let tmp = hermetic_tempdir();
    let dwg = stage_fixture(tmp.path(), "lineweights.dwg");
    let dwg_s = dwg.to_str().unwrap();

    // 1. inspect single-layout parity
    let (cli_code, cli_ins) = run_cli_json(&["inspect", dwg_s, "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_ins) = run_mcp_tool("cad_inspect", json!({ "file": dwg_s }), tmp.path());
    assert!(!mcp_err, "MCP cad_inspect failed: {mcp_ins}");
    let cli_inner = &cli_ins["inspect"];
    assert_eq!(cli_inner["active_layout"], mcp_ins["active_layout"]);
    assert_eq!(cli_inner["visible_entities"], mcp_ins["visible_entities"]);
    assert_eq!(cli_inner["bbox"], mcp_ins["bbox"]);
    assert_eq!(cli_inner["texts_total"], mcp_ins["texts_total"]);
    assert_eq!(cli_inner["dims_total"], mcp_ins["dims_total"]);
    assert_eq!(cli_ins["doc_id"], mcp_ins["doc_id"]);

    // 2. inspect --layout all parity
    let (cli_code, cli_all) = run_cli_json(&["inspect", dwg_s, "--layout", "all", "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_all) = run_mcp_tool(
        "cad_inspect",
        json!({ "file": dwg_s, "layout": "all" }),
        tmp.path(),
    );
    assert!(!mcp_err, "MCP cad_inspect all failed: {mcp_all}");
    assert_eq!(cli_all["inspect"]["layout_count"], mcp_all["layout_count"]);
    assert_eq!(cli_all["inspect"]["active_layout"], "all");
    assert_eq!(mcp_all["active_layout"], "all");

    // 3. render raster (.jpg), vector (.pdf), and (.svg) parity
    let cli_jpg = tmp.path().join("cli_out.jpg");
    let mcp_jpg = tmp.path().join("mcp_out.jpg");
    let (cli_code, cli_r) =
        run_cli_json(&["render", dwg_s, "-o", cli_jpg.to_str().unwrap(), "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_r) = run_mcp_tool(
        "cad_render",
        json!({ "file": dwg_s, "out": mcp_jpg.to_str().unwrap() }),
        tmp.path(),
    );
    assert!(!mcp_err, "MCP cad_render jpg failed: {mcp_r}");
    assert_eq!(cli_r["layout"], mcp_r["layout"]);
    assert_eq!(cli_r["width"], mcp_r["width"]);
    assert_eq!(cli_r["height"], mcp_r["height"]);
    assert_eq!(cli_r["drawn_primitives"], mcp_r["drawn_primitives"]);
    assert_eq!(cli_r["doc_id"], mcp_r["doc_id"]);

    let cli_pdf = tmp.path().join("cli_out.pdf");
    let mcp_pdf = tmp.path().join("mcp_out.pdf");
    let (cli_code, cli_p) =
        run_cli_json(&["render", dwg_s, "-o", cli_pdf.to_str().unwrap(), "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_p) = run_mcp_tool(
        "cad_render",
        json!({ "file": dwg_s, "out": mcp_pdf.to_str().unwrap() }),
        tmp.path(),
    );
    assert!(!mcp_err, "MCP cad_render pdf failed: {mcp_p}");
    assert_eq!(cli_p["total_pages"], mcp_p["total_pages"]);
    assert_eq!(cli_p["doc_id"], mcp_p["doc_id"]);

    let cli_svg = tmp.path().join("cli_out.svg");
    let mcp_svg = tmp.path().join("mcp_out.svg");
    let (cli_code, cli_s) =
        run_cli_json(&["render", dwg_s, "-o", cli_svg.to_str().unwrap(), "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_s) = run_mcp_tool(
        "cad_render",
        json!({ "file": dwg_s, "out": mcp_svg.to_str().unwrap() }),
        tmp.path(),
    );
    assert!(!mcp_err, "MCP cad_render svg failed: {mcp_s}");
    assert_eq!(cli_s["elements_written"], mcp_s["elements_written"]);
    assert_eq!(cli_s["doc_id"], mcp_s["doc_id"]);

    // 4. query aggregate & measure --only parity
    let (cli_code, cli_q) =
        run_cli_json(&["query", dwg_s, "--group-by", "layer", "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_q) = run_mcp_tool(
        "cad_query",
        json!({ "file": dwg_s, "group_by": "layer" }),
        tmp.path(),
    );
    assert!(!mcp_err, "MCP cad_query failed: {mcp_q}");
    assert_eq!(cli_q["total"], mcp_q["total"]);
    assert_eq!(cli_q["groups"], mcp_q["groups"]);

    let (cli_code, cli_m) =
        run_cli_json(&["measure", dwg_s, "--only", "blocks", "--json"]);
    assert_eq!(cli_code, 0);
    let (mcp_err, mcp_m) = run_mcp_tool(
        "cad_measure",
        json!({ "file": dwg_s, "only": "blocks" }),
        tmp.path(),
    );
    assert!(!mcp_err, "MCP cad_measure failed: {mcp_m}");
    assert_eq!(cli_m["active_layout"], mcp_m["active_layout"]);
    assert_eq!(cli_m["by_block"], mcp_m["by_block"]);
}

#[test]
fn cli_and_mcp_fail_closed_with_identical_error_codes() {
    let tmp = hermetic_tempdir();
    let dwg = stage_fixture(tmp.path(), "lineweights.dwg");
    let dwg_s = dwg.to_str().unwrap();
    let bad_pdf = tmp.path().join("bad.pdf");
    let bad_pdf_s = bad_pdf.to_str().unwrap();
    let bad_png = tmp.path().join("bad.png");
    let bad_png_s = bad_png.to_str().unwrap();
    let csv_dir = tmp.path().join("csv_out");
    let csv_dir_s = csv_dir.to_str().unwrap();

    let cases: Vec<(&str, Vec<&str>, &str, Value, &str)> = vec![
        (
            "render split_frames rejects file path",
            vec!["render", dwg_s, "-o", bad_pdf_s, "--split-frames", "--json"],
            "cad_render",
            json!({ "file": dwg_s, "out": bad_pdf_s, "split_frames": true }),
            "INVALID_ARGS",
        ),
        (
            "render rejects raster format with .pdf",
            vec!["render", dwg_s, "-o", bad_pdf_s, "--format", "png", "--json"],
            "cad_render",
            json!({ "file": dwg_s, "out": bad_pdf_s, "format": "png" }),
            "INVALID_ARGS",
        ),
        (
            "render plot rejects non-pdf output",
            vec!["render", dwg_s, "-o", bad_png_s, "--plot", "--json"],
            "cad_render",
            json!({ "file": dwg_s, "out": bad_png_s, "plot": true }),
            "INVALID_ARGS",
        ),
        (
            "render rejects invalid theme",
            vec!["render", dwg_s, "-o", bad_png_s, "--theme", "neon", "--json"],
            "cad_render",
            json!({ "file": dwg_s, "out": bad_png_s, "theme": "neon" }),
            "INVALID_ARGS",
        ),
        (
            "render rejects degenerate norm",
            vec!["render", dwg_s, "-o", bad_png_s, "--norm", "0.5,0.0,0.5,1.0", "--json"],
            "cad_render",
            json!({ "file": dwg_s, "out": bad_png_s, "norm": "0.5,0.0,0.5,1.0" }),
            "INVALID_BBOX",
        ),
        (
            "query count_only rejects offset",
            vec!["query", dwg_s, "--count-only", "--offset", "5", "--json"],
            "cad_query",
            json!({ "file": dwg_s, "count_only": true, "offset": 5 }),
            "INVALID_ARGS",
        ),
        (
            "query include_blocks requires instances",
            vec!["query", dwg_s, "--include-blocks", "--json"],
            "cad_query",
            json!({ "file": dwg_s, "include_blocks": true }),
            "INVALID_ARGS",
        ),
        (
            "query include_properties rejects counts",
            vec!["query", dwg_s, "--include-properties", "--count-only", "--json"],
            "cad_query",
            json!({ "file": dwg_s, "include_properties": true, "count_only": true }),
            "INVALID_ARGS",
        ),
        (
            "query include_properties rejects layout=all",
            vec!["query", dwg_s, "--include-properties", "--layout", "all", "--json"],
            "cad_query",
            json!({ "file": dwg_s, "include_properties": true, "layout": "all" }),
            "INVALID_ARGS",
        ),
        (
            "measure csv_dir rejects loops",
            vec!["measure", dwg_s, "--loops", "--csv-dir", csv_dir_s, "--json"],
            "cad_measure",
            json!({ "file": dwg_s, "loops": true, "csv_dir": csv_dir_s }),
            "INVALID_ARGS",
        ),
        (
            "measure only rejects layout=all",
            vec!["measure", dwg_s, "--only", "blocks", "--layout", "all", "--json"],
            "cad_measure",
            json!({ "file": dwg_s, "only": "blocks", "layout": "all" }),
            "INVALID_ARGS",
        ),
        (
            "measure rooms rejects layout=all",
            vec!["measure", dwg_s, "--rooms", "--layout", "all", "--json"],
            "cad_measure",
            json!({ "file": dwg_s, "rooms": true, "layout": "all" }),
            "INVALID_ARGS",
        ),
        (
            "audit line_faces rejects layout=all",
            vec!["audit", dwg_s, "--line-faces", "--layout", "all", "--json"],
            "cad_audit",
            json!({ "file": dwg_s, "line_faces": true, "layout": "all" }),
            "INVALID_ARGS",
        ),
    ];

    for (label, cli_args, mcp_tool, mcp_args, expected_code) in cases {
        let (cli_exit, cli_val) = run_cli_json(&cli_args);
        assert_eq!(cli_exit, 2, "{label}: CLI expected exit 2, got {cli_val}");
        assert_eq!(
            cli_val["error_code"].as_str(),
            Some(expected_code),
            "{label}: CLI error_code mismatch: {cli_val}"
        );

        let (mcp_is_err, mcp_val) = run_mcp_tool(mcp_tool, mcp_args, tmp.path());
        assert!(mcp_is_err, "{label}: MCP expected isError=true, got {mcp_val}");
        assert_eq!(
            mcp_val["error_code"].as_str(),
            Some(expected_code),
            "{label}: MCP error_code mismatch: {mcp_val}"
        );
    }
}

#[test]
fn render_modes_without_a_region_refuse_one() {
    let tmp = hermetic_tempdir();
    let dwg = stage_fixture(tmp.path(), "lineweights.dwg");
    let dwg_s = dwg.to_str().unwrap();
    let glb = tmp.path().join("out.glb");
    let dir = tmp.path().join("out_dir");
    let cad = tmp.path().join("cad_dir");
    let (glb_s, dir_s, cad_s) =
        (glb.to_str().unwrap(), dir.to_str().unwrap(), cad.to_str().unwrap());

    for (out, flags, options) in [
        (dir_s, vec!["--tiles"], json!({ "tiles": true })),
        (dir_s, vec!["--preview"], json!({ "preview": true })),
        (dir_s, vec!["--split-frames"], json!({ "split_frames": true })),
        (dir_s, vec!["--split-frames", "--format", "pdf"],
            json!({ "split_frames": true, "format": "pdf" })),
        (dir_s, vec!["--export-cad-dir", cad_s], json!({ "export_cad_dir": cad_s })),
        (glb_s, vec![], json!({})),
    ] {
        for (region, value) in [("bbox", "0,0,10,10"), ("norm", "0.1,0.1,0.5,0.5")] {
            let region_flag = format!("--{region}");
            let mut args = vec!["render", dwg_s, "-o", out, region_flag.as_str(), value, "--json"];
            args.extend(&flags);
            let mut mcp_args = options.clone();
            mcp_args["file"] = json!(dwg_s);
            mcp_args["out"] = json!(out);
            mcp_args[region] = json!(value);

            let (rc, cli) = run_cli_json(&args);
            let (err, mcp) = run_mcp_tool("cad_render", mcp_args, tmp.path());
            assert_eq!(rc, 2, "{args:?}: {cli}");
            assert!(err, "{args:?}: {mcp}");
            for body in [&cli, &mcp] {
                assert_eq!(body["error_code"], "INVALID_ARGS", "{args:?}: {body}");
                let text = body.to_string();
                assert!(text.contains("does not support bbox or norm"), "{args:?}: {text}");
            }
        }
    }
    for path in [&glb, &dir, &cad] {
        assert!(!path.exists(), "{path:?} was written");
    }
}

#[test]
fn cli_and_mcp_parity_on_measure_rooms_and_reconciliation() {
    let tmp = hermetic_tempdir();
    let bench_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/takeoff_bench");
    let dxf4 = tmp.path().join("04_open_doorway_diagonal_room.dxf");
    let dxf5 = tmp.path().join("05_axes_seam_and_schedule.dxf");
    std::fs::copy(bench_dir.join("04_open_doorway_diagonal_room.dxf"), &dxf4).expect("copy dxf4");
    std::fs::copy(bench_dir.join("05_axes_seam_and_schedule.dxf"), &dxf5).expect("copy dxf5");
    let dxf4_s = dxf4.to_str().unwrap();
    let dxf5_s = dxf5.to_str().unwrap();

    // 1. T3A-04: single-line 45-deg chamfer room with 900mm open doorway -> 28.0 m²
    let (rc4, cli4) = run_cli_json(&["measure", dxf4_s, "--rooms", "--no-vertices", "--json"]);
    assert_eq!(rc4, 0, "CLI measure --rooms on dxf4 failed: {cli4}");
    let (err4, mcp4) = run_mcp_tool(
        "cad_measure",
        json!({ "file": dxf4_s, "rooms": true, "include_vertices": false }),
        tmp.path(),
    );
    assert!(!err4, "MCP cad_measure(rooms=true) on dxf4 failed: {mcp4}");
    assert_eq!(cli4["rooms_count"], 1);
    assert_eq!(cli4["rooms_total_area_m2"], 28.0);
    assert_eq!(cli4["rooms"], mcp4["rooms"]);
    assert_eq!(cli4["rooms_total_area_m2"], mcp4["rooms_total_area_m2"]);

    // 2. T3A-05: Axes-split 48.0 m² room + schedule reconciliation (12 declared vs 10 chairs = -2)
    let (rc5, cli5) = run_cli_json(&["measure", dxf5_s, "--rooms", "--no-vertices", "--json"]);
    assert_eq!(rc5, 0, "CLI measure --rooms on dxf5 failed: {cli5}");
    let (err5, mcp5) = run_mcp_tool(
        "cad_measure",
        json!({ "file": dxf5_s, "rooms": true, "include_vertices": false }),
        tmp.path(),
    );
    assert!(!err5, "MCP cad_measure(rooms=true) on dxf5 failed: {mcp5}");
    assert_eq!(cli5["rooms_count"], 1);
    assert_eq!(cli5["rooms_total_area_m2"], 48.0);
    assert_eq!(cli5["rooms"], mcp5["rooms"]);
    assert_eq!(cli5["room_reconciliation"], mcp5["room_reconciliation"]);
    assert_eq!(cli5["room_reconciliation"]["rooms_within_2_pct"], 1);
    assert_eq!(cli5["room_reconciliation"]["capacity_checks"][0]["declared_seats"], 12);
    assert_eq!(cli5["room_reconciliation"]["capacity_checks"][0]["actual_blocks"], 10);
    assert_eq!(cli5["room_reconciliation"]["capacity_checks"][0]["diff"], -2);
}

#[test]
fn cli_and_mcp_parity_on_measure_symbols_and_legend_exclusion() {
    let tmp = hermetic_tempdir();
    let bench_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/takeoff_bench");
    let dxf3 = tmp.path().join("03_layer0_exploded_symbols.dxf");
    std::fs::copy(bench_dir.join("03_layer0_exploded_symbols.dxf"), &dxf3).expect("copy dxf3");
    let dxf3_s = dxf3.to_str().unwrap();

    let (rc3, cli3) = run_cli_json(&["measure", dxf3_s, "--symbols", "--json"]);
    assert_eq!(rc3, 0, "CLI measure --symbols failed: {cli3}");
    let (err3, mcp3) = run_mcp_tool(
        "cad_measure",
        json!({ "file": dxf3_s, "symbols": true }),
        tmp.path(),
    );
    assert!(!err3, "MCP cad_measure(symbols=true) failed: {mcp3}");
    assert_eq!(cli3["legend_tables_found"], 1);
    assert_eq!(cli3["legend_templates_count"], 2);
    assert_eq!(cli3["total_field_instances"], 10);
    assert_eq!(cli3["total_legend_excluded"], 2);
    assert_eq!(cli3["symbols"], mcp3["symbols"]);
    assert_eq!(cli3["total_field_instances"], mcp3["total_field_instances"]);

    let syms = cli3["symbols"].as_array().expect("symbols array");
    let smoke = syms
        .iter()
        .find(|s| s["label"] == "烟感探测器")
        .expect("smoke detector group");
    let light = syms
        .iter()
        .find(|s| s["label"] == "嵌入式筒灯")
        .expect("downlight group");
    assert_eq!(smoke["field_count"], 6);
    assert_eq!(smoke["legend_excluded_count"], 1);
    assert_eq!(light["field_count"], 4);
    assert_eq!(light["legend_excluded_count"], 1);
    assert!(
        !smoke["instances"][0]["source_handles"]
            .as_array()
            .expect("source_handles")
            .is_empty(),
        "evidence handles must be populated"
    );
}

/// A 100 x 100 square in Model and, on request, a 20 x 10 border in the paper layout.
fn write_area_fixture(path: &Path, with_paper_border: bool) {
    use acadrust::entities::{LwPolyline, LwVertex};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector2};

    let rect = |w: f64, h: f64| {
        let mut poly = LwPolyline::new();
        poly.is_closed = true;
        poly.vertices = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)]
            .map(|(x, y)| LwVertex::new(Vector2::new(x, y)))
            .to_vec();
        EntityType::LwPolyline(poly)
    };
    let mut doc = CadDocument::new();
    doc.add_entity(rect(100.0, 100.0)).expect("model square");
    if with_paper_border {
        doc.add_paper_space_entity(rect(20.0, 10.0)).expect("paper border");
    }
    DxfWriter::new(&doc).write_to_file(path).expect("write fixture");
}

#[test]
fn audit_all_layouts_does_not_add_paper_area_to_a_model_area_rule() {
    let tmp = hermetic_tempdir();
    let rules = tmp.path().join("limits.toml");
    std::fs::write(
        &rules,
        "[[compliance_rules]]\nid = \"AREA\"\ntarget = \"total_net_area_cad\"\nmin = 10100.0\n",
    )
    .expect("write rules");
    let rules = rules.to_str().unwrap();

    for (name, with_paper, layout, status, observed) in [
        // 10,000 is below the limit. Adding the 200 of the paper border would pass it.
        ("mixed.dxf", true, "Model", "violated", json!(10000.0)),
        ("mixed.dxf", true, "all", "pending_domain_metrics", Value::Null),
        ("model.dxf", false, "all", "violated", json!(10000.0)),
    ] {
        let file = tmp.path().join(name);
        write_area_fixture(&file, with_paper);
        let file = file.to_str().unwrap();
        let (rc, cli) =
            run_cli_json(&["audit", file, "--layout", layout, "--standards", rules, "--json"]);
        assert_eq!(rc, 0, "{name} {layout}: {cli}");
        let (err, mcp) = run_mcp_tool(
            "cad_audit",
            json!({ "file": file, "layout": layout, "standards": rules }),
            tmp.path(),
        );
        assert!(!err, "{name} {layout}: {mcp}");
        for body in [&cli, &mcp] {
            let rule = &body["standards_audit"]["compliance_rule_results"][0];
            assert_eq!(rule["status"], status, "{name} {layout}: {rule}");
            assert_eq!(rule["observed_number"], observed, "{name} {layout}: {rule}");
        }
    }
}

/// A 4 x 3 m room with 200 mm walls and a 900 mm door opening, `k` drawing units to the metre.
fn write_room_fixture(path: &Path, insunits: i16, k: f64) {
    use acadrust::entities::{Line, LwPolyline, LwVertex, Text};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector2, Vector3};

    let mut doc = CadDocument::new();
    doc.header.insertion_units = insunits;
    let inner = [(1.5, 0.0), (0.0, 0.0), (0.0, 3.0), (4.0, 3.0), (4.0, 0.0), (2.4, 0.0)];
    let outer = [(1.5, -0.2), (-0.2, -0.2), (-0.2, 3.2), (4.2, 3.2), (4.2, -0.2), (2.4, -0.2)];
    for face in [inner, outer] {
        let mut poly = LwPolyline::new();
        poly.common.layer = "WALL".into();
        poly.vertices =
            face.map(|(x, y)| LwVertex::new(Vector2::new(x * k, y * k))).to_vec();
        doc.add_entity(EntityType::LwPolyline(poly)).expect("wall face");
    }
    for x in [1.5, 2.4] {
        let mut jamb = Line::from_coords(x * k, -0.2 * k, 0.0, x * k, 0.0, 0.0);
        jamb.common.layer = "WALL".into();
        doc.add_entity(EntityType::Line(jamb)).expect("jamb");
    }
    let label = Text::with_value("OFFICE".to_string(), Vector3::new(2.2 * k, 1.6 * k, 0.0));
    doc.add_entity(EntityType::Text(label.with_height(0.18 * k))).expect("label");
    DxfWriter::new(&doc).write_to_file(path).expect("write room fixture");
}

/// Run `measure <file> <mode>` and the same MCP call, each with the unit and scale if given.
fn measure_with_units(
    file: &Path,
    mode: &str,
    unit: Option<&str>,
    scale: Option<f64>,
) -> [Value; 2] {
    let file_s = file.to_str().unwrap();
    let flag = format!("--{mode}");
    let scale_s = scale.map(|s| s.to_string());
    let mut args = vec!["measure", file_s, flag.as_str(), "--json"];
    let mut mcp_args = json!({ "file": file_s });
    mcp_args[mode] = json!(true);
    if let Some(u) = unit {
        args.extend(["--unit", u]);
        mcp_args["unit"] = json!(u);
    }
    if let (Some(text), Some(value)) = (scale_s.as_deref(), scale) {
        args.extend(["--scale", text]);
        mcp_args["scale"] = json!(value);
    }
    let (rc, cli) = run_cli_json(&args);
    assert_eq!(rc, 0, "{args:?}: {cli}");
    let (err, mcp) = run_mcp_tool("cad_measure", mcp_args, file.parent().unwrap());
    assert!(!err, "{args:?}: {mcp}");
    [cli, mcp]
}

#[test]
fn measure_rooms_uses_the_given_unit_and_scale() {
    let tmp = hermetic_tempdir();
    let with_context = tmp.path().join("with_context");
    std::fs::create_dir(&with_context).expect("context directory");
    std::fs::write(
        with_context.join(".maiyulao-context.toml"),
        "[context]\nbase_unit = \"dm\"\nscale = 2.0\n",
    )
    .expect("write context");

    let plain = tmp.path().to_path_buf();
    for (dir, name, insunits, k, unit, scale, known) in [
        (&plain, "millimetres.dxf", 4, 1000.0, None, None, true),
        (&plain, "unitless.dxf", 0, 1000.0, Some("mm"), None, true),
        // A scale alone does not say what the units of a unitless drawing are.
        (&plain, "unitless.dxf", 0, 1000.0, None, Some(1.0), false),
        // Drawn in metres under a millimetre header.
        (&plain, "metres.dxf", 4, 1.0, Some("m"), None, true),
        // A 1:20 detail.
        (&plain, "detail.dxf", 4, 50.0, Some("mm"), Some(20.0), true),
        (&plain, "detail.dxf", 4, 50.0, None, Some(20.0), true),
        // The drawing context says decimetres at 1:2; the options of a call go before it.
        (&with_context, "context.dxf", 4, 5.0, None, None, true),
        (&with_context, "context.dxf", 4, 5.0, Some("cm"), Some(20.0), true),
    ] {
        let file = dir.join(name);
        write_room_fixture(&file, insunits, k);
        for body in measure_with_units(&file, "rooms", unit, scale) {
            let case = format!("{name} unit={unit:?} scale={scale:?}: {body}");
            assert_eq!(body["rooms_meta"]["unit_inferred"], !known, "{case}");
            if !known {
                assert_eq!(body["rooms_total_area_m2"], Value::Null, "{case}");
                continue;
            }
            assert_eq!(body["rooms_count"], 1, "{case}");
            let area = body["rooms_total_area_m2"].as_f64().expect("area in square metres");
            assert!((area - 12.0).abs() < 0.01, "{case}");
            let door = body["door_openings"][0]["clear_width_mm"].as_f64().expect("door width");
            assert!((door - 900.0).abs() < 1.0, "{case}");
        }
    }
}

#[test]
fn measure_symbols_uses_the_given_unit_and_scale() {
    let tmp = hermetic_tempdir();
    let name = "03_layer0_exploded_symbols.dxf";
    let file = tmp.path().join(name);
    let bench_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/takeoff_bench");
    std::fs::copy(bench_dir.join(name), &file).expect("copy fixture");

    // Symbols are 30 to 1800 mm. Read as metres, or 1000 times larger, nothing here is that small.
    for (unit, scale, instances) in [
        (None, None, 10),
        (Some("mm"), None, 10),
        (Some("m"), None, 0),
        (None, Some(1000.0), 0),
    ] {
        for body in measure_with_units(&file, "symbols", unit, scale) {
            assert_eq!(
                body["total_field_instances"], instances,
                "unit={unit:?} scale={scale:?}: {body}"
            );
        }
    }
}

#[test]
fn shared_pages_and_measurement_keep_the_full_response_on_both_transports() {
    let tmp = hermetic_tempdir();
    let path = stage_fixture(tmp.path(), "lineweights.dwg");
    let file = path.to_str().unwrap();
    for (verb, flags, mut params) in [
        ("query", vec!["--include-hidden", "--include-properties", "--offset", "1"],
            json!({"include_hidden":true,"include_properties":true,"offset":1})),
        ("query", vec!["--instances", "--include-blocks", "--with-axes"],
            json!({"instances":true,"include_blocks":true,"with_axes":true})),
        ("query", vec!["--layout", "all", "--text", "[A-Z]", "--regex"],
            json!({"layout":"all","text":"[A-Z]","regex":true})),
        ("measure", vec!["--layout", "all", "--loops"], json!({"layout":"all","loops":true})),
        ("measure", vec!["--only", "lengths", "--bbox", "0,0,10000,10000"],
            json!({"only":"lengths","bbox":[0,0,10000,10000]})),
        ("measure", vec!["--line-faces", "--mixed-faces", "--norm", "0,0,0.5,0.5"],
            json!({"line_faces":true,"mixed_faces":true,"norm":[0,0,0.5,0.5]})),
    ] {
        let mut args = vec![verb, file, "--limit", "3", "--json"];
        args.extend(flags);
        let (code, cli) = run_cli_json(&args);
        assert_eq!(code, 0, "{args:?}: {cli}");
        params["file"] = json!(file);
        params["limit"] = json!(3);
        let (err, mcp) = run_mcp_tool(&format!("cad_{verb}"), params, tmp.path());
        assert!(!err, "{args:?}: {mcp}");
        assert_eq!(cli, mcp, "{args:?}");
    }
}
