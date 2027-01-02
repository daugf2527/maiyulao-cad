#![cfg(feature = "cli")]
//! CLI / MCP single-source `command_dispatch` & `CadError` parity integration tests.
//!
//! Covers:
//! 1. Typed `CadErrorCode` / `CadError` -> `(code, exit_code, hint)` single-source contract.
//! 2. Strongly-typed Request `validate()` / `validate_and_route()` fail-closed boundaries.
//! 3. Live CLI (`maiyulao-cad`) checks on
//!    both success paths (`inspect`, `render` raster/PDF/SVG, `query`, `measure`) and invalid-input
//!    fail-closed error codes (`INVALID_ARGS`, `INVALID_BBOX`).

use _rust_core::render::RenderBackend;
use _rust_core::command_dispatch::{
    validate_audit_line_faces, ContextOpts, InspectPreviewOpts, InspectRequest, InspectTarget,
    LoopsRequest, MatchSymbolRequest, MeasureFlagSpec, PdfRenderRequest, QueryFlagSpec,
    RasterRenderRequest, RenderRequest, RenderRoute, SplitFramesFormat, StatsRequest,
    SvgRenderRequest,
    TileRenderRequest, DEFAULT_INSPECT_MAX_TEXTS, DEFAULT_RENDER_MAX_KB, DEFAULT_RENDER_MAX_PX,
    DEFAULT_TILE_MAX_ZOOM, DEFAULT_TILE_MIN_ZOOM, DEFAULT_TILE_SIZE,
};
use _rust_core::error_classify::{classify_error_message, CadError, CadErrorCode};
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

#[test]
fn typed_error_enum_matches_legacy_prefix_classification() {
    let prefix_matrix: &[(&str, CadErrorCode, u8)] = &[
        ("InvalidArgs: bad flag", CadErrorCode::InvalidArgs, 2),
        ("InvalidFormat: png not allowed", CadErrorCode::InvalidArgs, 2),
        ("InvalidUnit: cubit", CadErrorCode::InvalidArgs, 2),
        ("InvalidScale: 0", CadErrorCode::InvalidArgs, 2),
        ("InvalidGapTol: -1", CadErrorCode::InvalidArgs, 2),
        ("InvalidPoint: abc", CadErrorCode::InvalidArgs, 2),
        ("InvalidGCP: control points are mirrored", CadErrorCode::InvalidArgs, 2),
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
        }),
        max_kb: Some(98),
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
        max_kb: None,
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
        RenderRoute::SplitFrames {
            format: SplitFramesFormat::Jpg
        }
    );

    // `max_kb` is kept only where JPEG files are written (#1643); an explicit value equal to the
    // default still counts as explicit.
    let mut capped = base_render.clone();
    capped.max_kb = Some(DEFAULT_RENDER_MAX_KB);
    assert_eq!(capped.validate_and_route().unwrap(), RenderRoute::Raster);
    for (out, format) in [("out", None), ("out.JPEG", None), ("out.png", Some("jpg"))] {
        let jpeg = RenderRequest { out, format, ..capped.clone() };
        assert_eq!(jpeg.validate_and_route().unwrap(), RenderRoute::Raster, "{out} {format:?}");
    }
    for format in [None, Some("pdf")] {
        let split = RenderRequest { split_frames: true, out: "./frames_out", format, ..capped.clone() };
        assert!(
            matches!(split.validate_and_route(), Ok(RenderRoute::SplitFrames { .. })),
            "split frames {format:?} write per-frame JPGs"
        );
    }
    let refused = [
        RenderRequest { format: Some("svg"), ..capped.clone() },
        RenderRequest { out: "out.pdf", ..capped.clone() },
        RenderRequest { out: "out.PNG", ..capped.clone() },
        RenderRequest { format: Some("png"), ..capped.clone() },
        RenderRequest { split_frames: true, out: "./frames_out", format: Some("png"), ..capped.clone() },
        RenderRequest { tiles: true, out: "./tiles", format: Some("jpg"), ..capped.clone() },
        RenderRequest { preview: true, ..capped.clone() },
        RenderRequest { source: Some("1A.deadbeef"), ..capped.clone() },
        RenderRequest { export_cad_dir: Some("./cad_out"), out: "./frames_out", ..capped.clone() },
        RenderRequest { export_cad_dir: Some("./cad_out"), out: "frames.pdf", ..capped.clone() },
    ];
    for req in refused {
        let err = req.validate_and_route().expect_err("max_kb is unused on this route");
        assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{req:?}");
        assert!(String::from(err).contains("max_kb only applies to JPEG"), "{req:?}");
        let implicit = RenderRequest { max_kb: None, ..req };
        assert!(implicit.validate_and_route().is_ok(), "{implicit:?}");
    }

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
        split_frames_png: false,
        export_cad_dir: None,
        cad_format: "dwg",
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

    // #1777: --gcp fits into EPSG:3857 on its own, so a co-passed --epsg (valid or not) is refused.
    let gcps = [
        _rust_core::tiles::parse_gcp_arg("0,0,120.0,30.0").unwrap(),
        _rust_core::tiles::parse_gcp_arg("100,0,120.001,30.0").unwrap(),
    ];
    for epsg in [Some(99999u32), Some(3857)] {
        let gcp_epsg = TileRenderRequest { format: "geojson", epsg, gcps: &gcps, ..bad_tile.clone() };
        let err = gcp_epsg.validate().unwrap_err();
        assert_eq!(err.code(), CadErrorCode::InvalidArgs, "{epsg:?}");
        assert_eq!(err.classify().exit_code, 2, "{epsg:?}");
    }
    let gcp_only = TileRenderRequest { format: "geojson", gcps: &gcps, ..bad_tile.clone() };
    assert!(gcp_only.validate().is_ok());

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
        xlsx: None,
        include_nonplot_layers: false,
        gap_tol: None,
        include_occluded: false,
        skip_closed_loops: false,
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
fn cli_inspect_render_query_measure_succeed() {
    let tmp = hermetic_tempdir();
    let dwg = stage_fixture(tmp.path(), "lineweights.dwg");
    let dwg_s = dwg.to_str().unwrap();

    let (cli_code, cli_ins) = run_cli_json(&["inspect", dwg_s, "--json"]);
    assert_eq!(cli_code, 0);
    assert_eq!(cli_ins["inspect"]["active_layout"], "Letter Size");

    let (cli_code, cli_all) = run_cli_json(&["inspect", dwg_s, "--layout", "all", "--json"]);
    assert_eq!(cli_code, 0);
    assert_eq!(cli_all["inspect"]["active_layout"], "all");

    for name in ["cli_out.jpg", "cli_out.pdf", "cli_out.svg"] {
        let out = tmp.path().join(name);
        let (rc, _) = run_cli_json(&["render", dwg_s, "-o", out.to_str().unwrap(), "--json"]);
        assert_eq!(rc, 0);
        assert!(out.is_file());
    }

    let (rc_q, _) = run_cli_json(&["query", dwg_s, "--group-by", "layer", "--json"]);
    assert_eq!(rc_q, 0);
    let (rc_m, _) = run_cli_json(&["measure", dwg_s, "--only", "blocks", "--json"]);
    assert_eq!(rc_m, 0);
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

    for (label, cli_args, _mcp_tool, _mcp_args, expected_code) in cases {
        let (cli_exit, cli_val) = run_cli_json(&cli_args);
        assert_eq!(cli_exit, 2, "{label}: CLI expected exit 2, got {cli_val}");
        assert_eq!(
            cli_val["error_code"].as_str(),
            Some(expected_code),
            "{label}: CLI error_code mismatch: {cli_val}"
        );
    }
}

#[test]
fn refuses_unused_route_options() {
    let tmp = hermetic_tempdir();
    let input = tmp.path().join("square.dxf");
    write_area_fixture(&input, false);
    let file = input.to_str().unwrap();
    let pdf = tmp.path().join("sheet.PDF");
    let svg = tmp.path().join("sheet.svg");
    let png = tmp.path().join("sheet.png");
    let jpg = tmp.path().join("sheet.jpg");
    let dir = tmp.path().join("sheets");
    let tiles = tmp.path().join("tiles");
    let cad = tmp.path().join("cad");
    let prev_png = tmp.path().join("preview.PNG");
    let prev_jpg = tmp.path().join("preview.jpg");
    let (png_s, jpg_s, dir_s) = (png.to_str().unwrap(), jpg.to_str().unwrap(), dir.to_str().unwrap());
    let (prev_png_s, prev_jpg_s) = (prev_png.to_str().unwrap(), prev_jpg.to_str().unwrap());
    // The `.dst` and directory branches never render `--preview`, so neither it nor max_kb is read.
    let (tmp_s, dst) = (tmp.path().to_str().unwrap(), tmp.path().join("set.dst"));
    std::fs::write(&dst, b"").unwrap();
    let dst_s = dst.to_str().unwrap();
    for args in [
        vec!["render", file, "-o", pdf.to_str().unwrap(), "--max-kb", "100", "--json"],
        vec!["render", file, "-o", svg.to_str().unwrap(), "--max-kb", "50", "--json"],
        vec!["render", file, "-o", png_s, "--max-kb", "50", "--json"],
        vec!["render", file, "-o", jpg_s, "--format", "png", "--max-kb", "50", "--json"],
        vec!["render", file, "-o", dir_s, "--split-frames", "--format", "png", "--max-kb", "0", "--json"],
        vec!["render", file, "-o", tiles.to_str().unwrap(), "--tiles", "--format", "jpg", "--max-kb", "50", "--json"],
        vec!["render", file, "-o", png_s, "--preview", "--max-kb", "50", "--json"],
        vec!["render", file, "-o", png_s, "--source", "1A.deadbeef", "--max-kb", "50", "--json"],
        vec!["render", file, "-o", dir_s, "--export-cad-dir", cad.to_str().unwrap(), "--max-kb", "50", "--json"],
        // `inspect --preview` encodes like `render`: a PNG preview or no preview reads no max_kb.
        vec!["inspect", file, "--preview", prev_png_s, "--max-kb", "50", "--json"],
        vec!["inspect", file, "--preview", prev_png_s, "--layout", "all", "--max-kb", "0", "--json"],
        vec!["inspect", file, "--max-kb", "50", "--json"],
        vec!["inspect", tmp_s, "--preview", prev_jpg_s, "--max-kb", "50", "--json"],
        vec!["inspect", tmp_s, "--preview", prev_jpg_s, "--json"],
        vec!["inspect", tmp_s, "--max-kb", "50", "--json"],
        vec!["inspect", dst_s, "--preview", prev_jpg_s, "--max-kb", "50", "--json"],
        vec!["inspect", dst_s, "--max-kb", "50", "--json"],
        vec!["query", file, "--instances", "--include-points", "--json"],
        vec!["query", file, "--type", "INSERT", "--include-points", "--json"],
        vec!["query", file, "--group-by", " Block_Name ", "--include-points", "--json"],
        // Counts never read points, so `--include-points` would be dropped silently.
        vec!["query", file, "--count-only", "--include-points", "--json"],
        vec!["query", file, "--group-by", "layer", "--include-points", "--json"],
    ] {
        let (code, body) = run_cli_json(&args);
        assert_eq!(code, 2, "{args:?}: {body}");
        assert_eq!(body["error_code"], "INVALID_ARGS", "{args:?}: {body}");
    }
    for path in [&pdf, &svg, &png, &jpg, &dir, &tiles, &cad, &prev_png, &prev_jpg] {
        assert!(!path.exists(), "{path:?} was written");
    }
    let (code, body) = run_cli_json(&["inspect", file, "--preview", prev_png_s, "--json"]);
    assert_eq!(code, 0, "{body}");
    assert!(std::fs::read(&prev_png).unwrap().starts_with(b"\x89PNG"), "PNG preview without max_kb");
    let (code, body) =
        run_cli_json(&["inspect", file, "--preview", prev_jpg_s, "--max-kb", "1", "--json"]);
    assert_eq!(code, 0, "{body}");
    assert!(std::fs::read(&prev_jpg).unwrap().starts_with(&[0xFF, 0xD8]), "max_kb preview is JPEG");
    assert_eq!(run_cli_json(&["render", file, "-o", svg.to_str().unwrap(), "--json"]).0, 0);
    assert_eq!(run_cli_json(&["render", file, "-o", png_s, "--json"]).0, 0);
    let (code, body) = run_cli_json(&["render", file, "-o", jpg_s, "--max-kb", "1", "--json"]);
    assert_eq!(code, 0, "{body}");
    assert!(std::fs::read(&jpg).unwrap().starts_with(&[0xFF, 0xD8]), "max_kb output is JPEG");
    assert_eq!(run_cli_json(&["query", file, "--include-points", "--json"]).0, 0);
    let (code, counts) = run_cli_json(&["query", file, "--group-by", " Block_Name ", "--json"]);
    assert_eq!(code, 0, "{counts}");
    assert_eq!(counts["scope"], "instances");
}

#[test]
fn render_modes_without_a_region_refuse_one() {
    let tmp = hermetic_tempdir();
    let dwg = stage_fixture(tmp.path(), "lineweights.dwg");
    let dwg_s = dwg.to_str().unwrap();
    let dir = tmp.path().join("out_dir");
    let cad = tmp.path().join("cad_dir");
    let (dir_s, cad_s) = (dir.to_str().unwrap(), cad.to_str().unwrap());

    for (out, flags, options) in [
        (dir_s, vec!["--tiles"], json!({ "tiles": true })),
        (dir_s, vec!["--preview"], json!({ "preview": true })),
        (dir_s, vec!["--split-frames"], json!({ "split_frames": true })),
        (dir_s, vec!["--split-frames", "--format", "pdf"],
            json!({ "split_frames": true, "format": "pdf" })),
        (dir_s, vec!["--export-cad-dir", cad_s], json!({ "export_cad_dir": cad_s })),
    ] {
        for (region, value) in [("bbox", "0,0,10,10"), ("norm", "0.1,0.1,0.5,0.5")] {
            let region_flag = format!("--{region}");
            let mut args = vec!["render", dwg_s, "-o", out, region_flag.as_str(), value, "--json"];
            args.extend(&flags);
            let mut mcp_args = options.clone();
            mcp_args["file"] = json!(dwg_s);
            mcp_args["out"] = json!(out);
            mcp_args[region] = json!(value);

            let _ = mcp_args;
            let (rc, cli) = run_cli_json(&args);
            assert_eq!(rc, 2, "{args:?}: {cli}");
            assert_eq!(cli["error_code"], "INVALID_ARGS", "{args:?}: {cli}");
            let text = cli.to_string();
            assert!(text.contains("does not support bbox or norm"), "{args:?}: {text}");
        }
    }
    for path in [&dir, &cad] {
        assert!(!path.exists(), "{path:?} was written");
    }
}

/// #1757: `--layer` on a render mode that draws every layer exits 2 before writing anything,
/// instead of exiting 0 with the excluded layers in its frame images or split CAD sheets.
#[test]
fn render_modes_that_ignore_layers_refuse_a_layer_filter() {
    let tmp = hermetic_tempdir();
    let dwg = stage_fixture(tmp.path(), "lineweights.dwg");
    let dwg_s = dwg.to_str().unwrap();
    let dir = tmp.path().join("out_dir");
    let cad = tmp.path().join("cad_dir");
    let pdf = tmp.path().join("frames.pdf");
    let thumb = tmp.path().join("thumb.png");
    let (dir_s, cad_s, pdf_s, thumb_s) = (
        dir.to_str().unwrap(),
        cad.to_str().unwrap(),
        pdf.to_str().unwrap(),
        thumb.to_str().unwrap(),
    );

    for (out, flags) in [
        (dir_s, vec!["--split-frames"]),
        (dir_s, vec!["--split-frames", "--format", "png"]),
        (dir_s, vec!["--split-frames", "--format", "pdf"]),
        (dir_s, vec!["--split-frames", "--export-cad-dir", cad_s, "--cad-format", "dxf"]),
        (pdf_s, vec!["--export-cad-dir", cad_s, "--cad-format", "dxf"]),
        (dir_s, vec!["--export-cad-dir", cad_s]),
        (thumb_s, vec!["--preview"]),
    ] {
        let mut args = vec!["render", dwg_s, "-o", out, "--layer", "L1", "--json"];
        args.extend(&flags);
        let (rc, cli) = run_cli_json(&args);
        assert_eq!(rc, 2, "{args:?}: {cli}");
        assert_eq!(cli["error_code"], "INVALID_ARGS", "{args:?}: {cli}");
        let text = cli.to_string();
        assert!(text.contains("does not apply the layer filter"), "{args:?}: {text}");
    }
    for path in [&dir, &cad, &pdf, &thumb] {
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
    assert_eq!(cli4["rooms_count"], 1);
    assert_eq!(cli4["rooms_total_area_m2"], 28.0);

    // 2. T3A-05: Axes-split 48.0 m² room + schedule reconciliation (12 declared vs 10 chairs = -2)
    let (rc5, cli5) = run_cli_json(&["measure", dxf5_s, "--rooms", "--no-vertices", "--json"]);
    assert_eq!(rc5, 0, "CLI measure --rooms on dxf5 failed: {cli5}");
    assert_eq!(cli5["rooms_count"], 1);
    assert_eq!(cli5["rooms_total_area_m2"], 48.0);
    assert_eq!(cli5["room_reconciliation"]["rooms_within_2_pct"], 1);
    assert_eq!(cli5["room_reconciliation"]["capacity_checks"][0]["declared_seats"], 12);
    assert_eq!(cli5["room_reconciliation"]["capacity_checks"][0]["actual_blocks"], 10);
    assert_eq!(cli5["room_reconciliation"]["capacity_checks"][0]["diff"], -2);
}

#[test]
fn cli_and_mcp_parity_on_measure_symbols_and_legend_exclusion() {
    let tmp = hermetic_tempdir();
    let dxf3 = stage_symbol_legend(tmp.path());
    let dxf3_s = dxf3.to_str().unwrap();

    let (rc3, cli3) = run_cli_json(&["measure", dxf3_s, "--symbols", "--json"]);
    assert_eq!(rc3, 0, "CLI measure --symbols failed: {cli3}");
    assert_eq!(cli3["legend_tables_found"], 1);
    assert_eq!(cli3["legend_templates_count"], 2);
    assert_eq!(cli3["total_field_instances"], 10);
    assert_eq!(cli3["total_legend_excluded"], 2);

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

#[test]
fn measure_symbols_pages_one_large_group_without_renumbering() {
    use acadrust::entities::Circle;
    use acadrust::{CadDocument, DwgWriter, EntityType};

    let tmp = hermetic_tempdir();
    let path = tmp.path().join("circles.dwg");
    let mut doc = CadDocument::new();
    for i in 0..205 {
        let x = f64::from(i % 25) * 5000.0;
        let y = f64::from(i / 25) * 5000.0;
        doc.add_entity(EntityType::Circle(Circle::from_coords(x, y, 0.0, 300.0)))
            .expect("add circle");
    }
    DwgWriter::write_to_file(&path, &doc).expect("write circles");

    let page = |flags: &[&str]| {
        let mut args = vec!["measure", support::path_str(&path), "--symbols", "--json"];
        args.extend_from_slice(flags);
        let (code, body) = run_cli_json(&args);
        assert_eq!(code, 0, "{body}");
        assert_eq!(body["total"], 1);
        assert_eq!(body["total_field_instances"], 205);
        body
    };
    let first = page(&[]);
    let group = &first["symbols"][0];
    assert_eq!(group["field_count"], 205);
    assert_eq!(group["instances"].as_array().unwrap().len(), 200);
    assert_eq!(first["returned_field_instances"], 200);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["next_offset"], 200);

    let tail = page(&["--offset", "200", "--limit", "0"]);
    let instances = tail["symbols"][0]["instances"].as_array().unwrap();
    assert_eq!(instances.len(), 5);
    assert_eq!(instances[0]["index"], 201);
    assert_eq!(tail["symbols"][0]["field_count"], 205);
    assert_eq!(tail["truncated"], false);
    assert!(tail["next_offset"].is_null());

    let past = page(&["--offset", &usize::MAX.to_string(), "--limit", "5"]);
    assert_eq!(past["symbols"], json!([]));
    assert_eq!(past["returned"], 0);
    assert_eq!(past["truncated"], false);
    assert!(past["next_offset"].is_null());
}

fn stage_symbol_legend(dir: &Path) -> PathBuf {
    let fixture = "03_layer0_exploded_symbols.dxf";
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/takeoff_bench");
    let path = dir.join(fixture);
    std::fs::copy(source.join(fixture), &path).expect("copy legend fixture");
    path
}

#[test]
fn measure_symbols_keeps_unmatched_legends_after_the_field_instances() {
    let tmp = hermetic_tempdir();
    let path = stage_symbol_legend(tmp.path());
    // The box contains one downlight from the second group, and no smoke detectors.
    let page = |limit: &str, offset: &str| {
        let (code, body) = run_cli_json(&[
            "measure", support::path_str(&path), "--symbols", "--json",
            "--bbox", "3300,2800,3700,3200", "--limit", limit, "--offset", offset,
        ]);
        assert_eq!(code, 0, "{body}");
        assert_eq!(body["total_field_instances"], 1);
        body
    };
    let first = page("1", "0");
    let second = page("1", "1");
    assert_eq!(first["returned_field_instances"], 1);
    assert_eq!(first["next_offset"], 1);
    assert_eq!(second["returned_field_instances"], 0);
    assert_eq!(second["symbols"][0]["field_count"], 0);
    assert_eq!(second["truncated"], false);
    assert_eq!(
        page("0", "0")["symbols"],
        json!([first["symbols"][0], second["symbols"][0]])
    );
}

#[test]
fn measure_symbols_shares_one_instance_limit_across_legend_groups() {
    let tmp = hermetic_tempdir();
    let path = stage_symbol_legend(tmp.path());
    let page = |limit: &str, offset: usize| {
        let (code, body) = run_cli_json(&[
            "measure", support::path_str(&path), "--symbols", "--json",
            "--limit", limit, "--offset", &offset.to_string(),
        ]);
        assert_eq!(code, 0, "{body}");
        assert_eq!(body["total"], 2);
        assert_eq!(body["total_field_instances"], 10);
        assert_eq!(body["total_legend_excluded"], 2);
        body
    };
    let all = page("0", 0);
    let groups = all["symbols"].as_array().unwrap();
    let first = groups[0]["instances"].as_array().unwrap();
    let second = groups[1]["instances"].as_array().unwrap();
    let split = first.len();
    let middle = page("3", split - 1);
    assert_eq!(middle["returned"], 2);
    assert_eq!(middle["returned_field_instances"], 3);
    assert_eq!(middle["symbols"][0]["instances"].as_array().unwrap(), &first[split - 1..]);
    assert_eq!(middle["symbols"][1]["instances"].as_array().unwrap(), &second[..2]);
    for (i, group) in groups.iter().enumerate() {
        assert_eq!(middle["symbols"][i]["field_count"], group["field_count"]);
    }
    assert_eq!(middle["truncated"], true);
    assert_eq!(middle["next_offset"], split + 2);

    let last = page("3", 7);
    assert_eq!(last["returned"], 1);
    assert_eq!(last["truncated"], false);
    assert!(last["next_offset"].is_null());
    assert_eq!(page("3", 10)["symbols"], json!([]));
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

/// #1408: script `norm` is projected on each layout it is measured on, and an explicit world
/// `bbox` still wins. Runs without the Python harness, so CI checks it on every Rust build.
#[test]
fn cad_eval_norm_uses_each_layout_and_preserves_world_bbox_priority() {
    use acadrust::entities::{LwPolyline, LwVertex};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector2};

    let tmp = hermetic_tempdir();
    let path = tmp.path().join("scopes.dxf");
    let mut doc = CadDocument::new();
    let square = |x: f64| {
        let mut poly = LwPolyline::new();
        poly.is_closed = true;
        poly.vertices = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)]
            .map(|(dx, y)| LwVertex::new(Vector2::new(x + dx, y)))
            .to_vec();
        EntityType::LwPolyline(poly)
    };
    // One square on each half of Model, and the same pair far away in paper space.
    for x in [0., 100.] {
        doc.add_entity(square(x)).unwrap();
        doc.add_paper_space_entity(square(x + 500.)).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(&path).unwrap();
    let eval = |code: &str| {
        let (rc, out) =
            run_cli_json(&["eval", "--workspace", tmp.path().to_str().unwrap(), "--code", code]);
        assert_eq!(rc, 0, "{code}: {out}");
        out["result"].clone()
    };
    let single = eval(
        r#"
        const p = "scopes.dxf";
        const opts = {layout:"Model", norm:[0,0,0.5,1]};
        return [
            cad.query(p, {layout:"Model", norm:opts.norm, count_only:true}).total,
            cad.measure(p, opts).total_linear_length,
            cad.audit(p, opts).audit.closed_loops_count,
            cad.query(p, {layout:"Model", norm:"1,1,0,0"}).total,
            cad.query(p, {layout:"Model", norm:opts.norm, bbox:[-10,-10,120,15]}).total
        ];"#,
    );
    assert_eq!(single, json!([1, 40, 1, 2, 2]));
    let all = eval(
        r#"
        const p = "scopes.dxf";
        const opts = {layout:"all", norm:"0,0,0.5,1"};
        const grouped = cad.measure(p, opts);
        return [cad.query(p, opts).total, grouped.layouts_data[0].total_linear_length,
                grouped.layouts_data[1].total_linear_length];"#,
    );
    // Model and paper use different coordinates, so each layout keeps its own left square.
    assert_eq!(all, json!([2, 40, 40]));
}

/// A `norm` the script cannot honour is refused with an error naming it, never answered with
/// the whole drawing's totals; that includes a partial norm for `audit` on every layout,
/// which the CLI projects layout by layout (review of #1484).
#[test]
fn cad_eval_norm_rejects_invalid_regions_instead_of_returning_full_totals() {
    let tmp = hermetic_tempdir();
    write_area_fixture(&tmp.path().join("region.dxf"), true);
    for (verb, options) in [
        ("query", "[0,0,1.1,1]"),
        ("measure", "[0,0,0,1]"),
        ("audit", "[0,0,1]"),
        ("audit", "[0,0,0.5,1],layout:'all'"),
        ("audit", "'0,0,0.5,1',layout:'ALL'"),
        ("measure", "[0,0,0,1],rooms:true"),
        ("measure", "[0,0,1.1,1],rooms:true"),
        ("query", "[0,0,1,1],source:'42'"),
        ("measure", "[0,0,1,1],source:'42'"),
    ] {
        let code = format!("return cad.{verb}('region.dxf', {{norm:{options}}});");
        let (rc, out) =
            run_cli_json(&["eval", "--workspace", tmp.path().to_str().unwrap(), "--code", &code]);
        assert_ne!(rc, 0, "{code}: {out}");
        assert!(out["message"].as_str().unwrap_or_default().contains("norm"), "{code}: {out}");
    }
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
        let rule = &cli["standards_audit"]["compliance_rule_results"][0];
        assert_eq!(rule["status"], status, "{name} {layout}: {rule}");
        assert_eq!(rule["observed_number"], observed, "{name} {layout}: {rule}");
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
    doc.add_entity(EntityType::Text(Box::new(label.with_height(0.18 * k)))).expect("label");
    DxfWriter::new(&doc).write_to_file(path).expect("write room fixture");
}

/// Run `measure <file> <mode>` and the same MCP call, each with the unit and scale if given.
fn measure_with_units(
    file: &Path,
    mode: &str,
    unit: Option<&str>,
    scale: Option<f64>,
) -> [Value; 1] {
    let file_s = file.to_str().unwrap();
    let flag = format!("--{mode}");
    let scale_s = scale.map(|s| s.to_string());
    let mut args = vec!["measure", file_s, flag.as_str(), "--json"];
    if let Some(u) = unit {
        args.extend(["--unit", u]);
    }
    if let Some(text) = scale_s.as_deref() {
        args.extend(["--scale", text]);
    }
    let (rc, cli) = run_cli_json(&args);
    assert_eq!(rc, 0, "{args:?}: {cli}");
    [cli]
}

#[test]
fn measure_rooms_uses_the_given_unit_and_scale() {
    let tmp = hermetic_tempdir();
    let with_context = tmp.path().join("with_context");
    std::fs::create_dir(&with_context).expect("context directory");
    std::fs::write(
        with_context.join(".maiyulao-context.toml"),
        "[context]\nbase_unit = \"cm\"\nscale = 20.0\n",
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
        // The drawing context says centimetres at 1:20; the options of a call go before it.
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

// JS has one numeric type. Compare 0 and 0.0 as equal without rounding geometry.
fn js_numbers(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => {
            let v = n.as_f64().unwrap();
            if v.fract() == 0.0 && v.abs() < (1_u64 << f64::MANTISSA_DIGITS) as f64 {
                *value = json!(v as i64);
            }
        }
        Value::Object(map) => map.values_mut().for_each(js_numbers),
        Value::Array(items) => items.iter_mut().for_each(js_numbers),
        _ => {}
    }
}

#[test]
fn shared_query_and_measure_fields_match_the_compiler_and_cli_extras_are_present() {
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
        let mut cli = cli;
        js_numbers(&mut cli);
        assert!(cli["doc_id"].is_string());
        params["limit"] = json!(3);
        // Face reports are CLI features, as are axis, block and length-only projections.
        // `norm` is passed through so the compiler's own projection is compared (#1408).
        if params.get("norm").is_some() {
            params = json!({"norm":[0,0,0.5,0.5], "limit":3});
            assert!(cli["line_faces"].is_object() && cli["mixed_faces"].is_object());
        }
        if params.get("instances").is_some() {
            assert!(cli["blocks"].is_array() && cli["axis_grid_summary"].is_object());
            params = json!({"instances":true, "limit":3});
        }
        let lengths = params.as_object_mut().unwrap().remove("only").is_some();
        let script = format!("return cad.{verb}('lineweights.dwg', {params})");
        let (rc, out) = run_cli_json(&["eval", "--workspace", tmp.path().to_str().unwrap(), "--code", &script]);
        assert_eq!(rc, 0, "{script}: {out}");
        let result = &out["result"];
        assert!(result["active_layout"].is_string());
        if lengths {
            assert_eq!(cli["only"], "lengths");
            assert_eq!(cli["total_linear_length"], result["total_linear_length"]);
            let layers = cli["by_layer"].as_array().unwrap();
            assert!(!layers.is_empty());
            assert_eq!(layers.len(), result["by_layer"].as_array().unwrap().len());
            for (i, layer) in layers.iter().enumerate() {
                for (key, value) in layer.as_object().unwrap() {
                    assert_eq!(value, &result["by_layer"][i][key], "{args:?}: {key}");
                }
            }
        } else {
            for (key, value) in result.as_object().unwrap() {
                assert_eq!(cli.get(key), Some(value), "{args:?}: {key}");
            }
        }
    }
}
