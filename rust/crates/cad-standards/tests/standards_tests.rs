use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use acadrust::entities::{AttributeDefinition, EntityType, Line};
use acadrust::layer_state::{LayerState, LayerStateLayer, LayerStateMask};
use acadrust::sheet_set::{
    self, LayoutReference, SheetSetDatabase, CUSTOM_SHEET_PROP, CUSTOM_SHEET_SET_PROP,
};
use acadrust::tables::{BlockRecord, DimStyle, Layer, TextStyle};
use acadrust::types::{Color, Handle, LineWeight};
use acadrust::{CadDocument, DwgWriter, DxfWriter};

use cad_standards::{
    check_document_against_standards, check_document_against_standards_with_metrics,
    classify_entity_semantic_layers, extract_document_layer_states, import_las_into_document,
    load_standards_from_file, load_standards_from_toml_file, load_standards_from_toml_str,
    parse_las_str, read_dst_bytes, read_dst_file, read_las_file, serialize_las,
    validate_document_against_layer_state,
};

fn temp_file(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("cad_standards_test_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn build_standard_template_doc() -> CadDocument {
    let mut doc = CadDocument::new();

    let mut wall = Layer::new("A-WALL");
    wall.color = Color::RED;
    wall.line_weight = LineWeight::W0_35;
    wall.line_type = "Continuous".to_string();
    wall.is_plottable = true;
    doc.layers.add(wall).unwrap();

    let mut axis = Layer::new("A-AXIS");
    axis.color = Color::YELLOW;
    axis.line_weight = LineWeight::W0_15;
    axis.line_type = "Continuous".to_string();
    axis.is_plottable = true;
    doc.layers.add(axis).unwrap();

    let mut nplt = Layer::new("A-NOPLOT");
    nplt.color = Color::GRAY;
    nplt.line_weight = LineWeight::W0_09;
    nplt.line_type = "Continuous".to_string();
    nplt.is_plottable = false;
    doc.layers.add(nplt).unwrap();

    let mut ts = TextStyle::new("CN-NOTE");
    ts.font_file = "simplex.shx".to_string();
    ts.big_font_file = "gbcbig.shx".to_string();
    ts.height = 3.5;
    ts.width_factor = 0.7;
    doc.text_styles.add(ts).unwrap();

    let mut ds = DimStyle::new("ISO-100");
    ds.dimtxt = 2.5;
    ds.dimasz = 2.5;
    ds.dimlfac = 1.0;
    ds.dimscale = 100.0;
    ds.dimdec = 0;
    doc.dim_styles.add(ds).unwrap();

    // Add a title block definition with ordered ATTDEFs
    let tb_handle = doc.allocate_handle();
    let mut tb = BlockRecord::new("TITLE_BLOCK_A1");
    tb.handle = tb_handle;
    doc.block_records.add(tb).unwrap();

    let mut att1 = AttributeDefinition::new("DWG_NO".into(), "Drawing Number".into(), "A-001".into());
    att1.common.owner_handle = tb_handle;
    let mut att2 = AttributeDefinition::new("DWG_TITLE".into(), "Drawing Title".into(), "Plan".into());
    att2.common.owner_handle = tb_handle;
    doc.add_entity(EntityType::AttributeDefinition(Box::new(att1))).unwrap();
    doc.add_entity(EntityType::AttributeDefinition(Box::new(att2))).unwrap();

    doc
}

#[test]
fn dws_binary_dwg_importer_and_checkstandards_audit() {
    let std_doc = build_standard_template_doc();
    let dws_path = temp_file("institute_std.dws");
    DwgWriter::write_to_file(&dws_path, &std_doc).unwrap();

    // Load binary .dws via DwgReader::from_file_with_options(..., DwgReadOptions::failsafe())
    let profile = load_standards_from_file(&dws_path).unwrap();
    assert!(profile.layers.iter().any(|l| l.name == "A-WALL" && l.aci_color == 1));
    assert!(profile.text_styles.iter().any(|s| s.name == "CN-NOTE" && s.font_file == "simplex.shx"));
    assert!(profile.dim_styles.iter().any(|d| d.name == "ISO-100" && (d.dimscale - 100.0).abs() < 1e-6));
    assert_eq!(
        profile
            .titleblock_attdefs
            .get("TITLE_BLOCK_A1")
            .map(|v| v.len()),
        Some(2)
    );

    // 1. Clean target document matching the .dws -> 100.0 compliance score
    let clean_report = check_document_against_standards(&std_doc, &profile);
    assert_eq!(clean_report.total_violations, 0);
    assert_eq!(clean_report.compliance_score, 100.0);

    // 2. Non-compliant target document: extra rogue layer + wrong color/lineweight + wrong font + wrong dimscale
    let mut dirty = build_standard_template_doc();
    dirty.layers.add(Layer::new("ROGUE_TEMP_LAYER")).unwrap();
    let wall = dirty.layers.get_mut("A-WALL").unwrap();
    wall.color = Color::GREEN; // should be RED
    wall.line_weight = LineWeight::W0_13; // should be W0_35
    let ts = dirty.text_styles.get_mut("CN-NOTE").unwrap();
    ts.font_file = "arial.ttf".to_string(); // should be simplex.shx
    let ds = dirty.dim_styles.get_mut("ISO-100").unwrap();
    ds.dimscale = 50.0; // should be 100.0

    let dirty_report = check_document_against_standards(&dirty, &profile);
    assert_eq!(dirty_report.non_standard_layers, vec!["ROGUE_TEMP_LAYER"]);
    assert!(dirty_report
        .layer_property_violations
        .iter()
        .any(|v| v.layer_name == "A-WALL" && v.property == "color"));
    assert!(dirty_report
        .layer_property_violations
        .iter()
        .any(|v| v.layer_name == "A-WALL" && v.property == "lineweight"));
    assert!(dirty_report
        .text_style_violations
        .iter()
        .any(|v| v.style_name == "CN-NOTE" && v.property == "font_file"));
    assert!(dirty_report
        .dim_style_violations
        .iter()
        .any(|v| v.style_name == "ISO-100" && v.property == "dimscale"));
    assert!(dirty_report.compliance_score < 100.0 && dirty_report.compliance_score > 0.0);

    let _ = std::fs::remove_dir_all(dws_path.parent().unwrap());
}

#[test]
fn dwt_dxf_format_and_toml_pack_with_inherits_dws_and_virtual_zero_layer() {
    let std_doc = build_standard_template_doc();
    let dwt_path = temp_file("base_template.dwt");
    DxfWriter::new(&std_doc).write_to_file(&dwt_path).unwrap();

    // Write a .toml pack inheriting the ASCII DXF-formatted .dwt and defining virtual 0-layer rules
    let toml_path = dwt_path.parent().unwrap().join("grid_pack.toml");
    let toml_content = r#"
[meta]
pack_name = "Grid Distribution Standards v2"
inherits_dws = "./base_template.dwt"

[semantic_layers]
wall = [
  { layer_regex = "(?i)^(A-)?WALL$" },
  { layer = "0", aci_color = 7, min_lineweight_mm = 0.30 }
]
axis = [
  { layer = "0", aci_color = 1 }
]

[titleblock_aliases]
drawing_no = ["DWG_NO", "Sheet No."]

[[compliance_rules]]
id = "FIRE-DOOR-01"
target = "door_window"
assert_min_width_mm = 900.0
where_prop = { fire_rating = ["ClassA", "ClassB"] }
"#;
    std::fs::write(&toml_path, toml_content).unwrap();

    let profile = load_standards_from_toml_file(&toml_path).unwrap();
    assert_eq!(profile.profile_name, "Grid Distribution Standards v2");
    assert!(profile.layers.iter().any(|l| l.name == "A-WALL"));
    assert_eq!(profile.compliance_rules.len(), 1);
    assert_eq!(profile.compliance_rules[0].id, "FIRE-DOOR-01");

    // Create a "dirty" drawing where everything is drawn on layer "0" using color/lineweight
    let mut doc = CadDocument::new();
    let mut wall_line = Line::from_coords(0.0, 0.0, 0.0, 5000.0, 0.0, 0.0);
    wall_line.common.layer = "0".to_string();
    wall_line.common.color = Color::WHITE; // ACI 7
    wall_line.common.line_weight = LineWeight::W0_35; // 0.35mm >= 0.30mm
    doc.add_entity(EntityType::Line(wall_line)).unwrap();

    let mut axis_line = Line::from_coords(0.0, 1000.0, 0.0, 5000.0, 1000.0, 0.0);
    axis_line.common.layer = "0".to_string();
    axis_line.common.color = Color::RED; // ACI 1
    doc.add_entity(EntityType::Line(axis_line)).unwrap();

    let matches = classify_entity_semantic_layers(&doc, &profile);
    assert_eq!(matches.len(), 2);
    assert!(matches.iter().any(|m| m.semantic_class == "wall"));
    assert!(matches.iter().any(|m| m.semantic_class == "axis"));

    let _ = std::fs::remove_dir_all(dwt_path.parent().unwrap());
}

#[test]
fn dst_sheet_set_roundtrip_encrypt_decrypt_into_tree() {
    let mut db = SheetSetDatabase::new("TowerA_Civil_Set", "IFC Issue Package");
    let set_id = db.sheet_set().id().to_string();
    sheet_set::set_custom_property(
        db.sheet_set_mut(),
        "Client",
        "Metro Infra Corp",
        CUSTOM_SHEET_SET_PROP,
    );
    sheet_set::set_custom_property(
        db.sheet_set_mut(),
        "Discipline",
        "Architectural",
        CUSTOM_SHEET_PROP,
    );

    let sub_id = db
        .add_subset(&set_id, "01_Plans", "Floor plans subset")
        .unwrap();
    let s1_id = db
        .add_sheet(&sub_id, "A-101", "Level 01 Floor Plan", "Ground floor")
        .unwrap();
    db.set_layout_reference(
        &s1_id,
        "Layout",
        &LayoutReference {
            file_name: "A-101_Plan.dwg".to_string(),
            name: "ISO_A1".to_string(),
            handle: "1A4".to_string(),
        },
    );
    let s2_id = db
        .add_sheet(&sub_id, "A-102", "Level 02 Floor Plan", "Second floor")
        .unwrap();
    db.set_layout_reference(
        &s2_id,
        "Layout",
        &LayoutReference {
            file_name: "A-102_Plan.dwg".to_string(),
            name: "ISO_A1".to_string(),
            handle: "1B8".to_string(),
        },
    );

    // 1. In-memory encrypted byte round-trip
    let encrypted_bytes = db.to_bytes();
    assert!(!encrypted_bytes.starts_with(b"<?xml")); // genuinely byte-cipher encrypted!
    let tree_mem = read_dst_bytes(&encrypted_bytes).unwrap();
    assert_eq!(tree_mem.name, "TowerA_Civil_Set");
    assert_eq!(
        tree_mem.custom_properties.get("Client").map(String::as_str),
        Some("Metro Infra Corp")
    );
    assert_eq!(tree_mem.subsets.len(), 1);
    assert_eq!(tree_mem.subsets[0].name, "01_Plans");
    assert_eq!(tree_mem.all_sheets().len(), 2);
    assert_eq!(tree_mem.all_sheets()[0].number, "A-101");
    assert_eq!(
        tree_mem.all_sheets()[0].layout_name.as_deref(),
        Some("ISO_A1")
    );
    assert_eq!(
        tree_mem.all_sheets()[0].dwg_file_path.as_deref(),
        Some("A-101_Plan.dwg")
    );

    // 2. Disk file round-trip via SheetSetDatabase::write + read_dst_file
    let dst_path = temp_file("package.dst");
    db.write(dst_path.to_str().unwrap()).unwrap();
    let tree_disk = read_dst_file(&dst_path).unwrap();
    assert_eq!(tree_disk.name, "TowerA_Civil_Set");
    assert_eq!(tree_disk.all_sheets().len(), 2);
    assert_eq!(tree_disk.file_revision, 1);

    let _ = std::fs::remove_dir_all(dst_path.parent().unwrap());
}

#[test]
fn las_layer_state_parse_serialize_import_restore_and_validate() {
    let mut doc = CadDocument::new();

    let mut wall = Layer::new("A-WALL");
    wall.color = Color::RED;
    wall.line_weight = LineWeight::W0_35;
    wall.is_plottable = true;
    doc.layers.add(wall).unwrap();

    let mut furn = Layer::new("A-FURN");
    furn.color = Color::CYAN;
    furn.line_weight = LineWeight::W0_15;
    furn.flags.frozen = false;
    furn.flags.locked = false;
    doc.layers.add(furn).unwrap();

    // Capture native state in document, then serialize to .las file
    let target_state = LayerState {
        name: "PLOT_CONSTRUCTION".to_string(),
        description: "Freeze furniture for structural plot".to_string(),
        mask: LayerStateMask::ON
            | LayerStateMask::FROZEN
            | LayerStateMask::LOCKED
            | LayerStateMask::COLOR
            | LayerStateMask::LINE_WEIGHT,
        hidden: false,
        current_layer: "A-WALL".to_string(),
        layers: vec![
            LayerStateLayer {
                layer_handle: Handle::NULL,
                layer_name: "A-WALL".to_string(),
                off: false,
                frozen: false,
                locked: true,
                plottable: true,
                new_viewport_frozen: false,
                color: Color::RED,
                color_name: None,
                book_name: None,
                line_type: "Continuous".to_string(),
                line_weight: LineWeight::W0_35,
                plot_style: "Color_1".to_string(),
                transparency: None,
            },
            LayerStateLayer {
                layer_handle: Handle::NULL,
                layer_name: "A-FURN".to_string(),
                off: true,
                frozen: true,
                locked: false,
                plottable: false,
                new_viewport_frozen: false,
                color: Color::GRAY,
                color_name: None,
                book_name: None,
                line_type: "Continuous".to_string(),
                line_weight: LineWeight::W0_15,
                plot_style: "Color_8".to_string(),
                transparency: None,
            },
        ],
    };

    let las_text = serialize_las(&target_state);
    let las_path = temp_file("plot_construction.las");
    std::fs::write(&las_path, &las_text).unwrap();

    let parsed = read_las_file(&las_path).unwrap();
    assert_eq!(parsed.name, "PLOT_CONSTRUCTION");
    assert_eq!(parsed.layers.len(), 2);
    assert!(parsed.layers[1].frozen);
    assert!(parsed.layers[1].off);

    // Before restoring: document does not match target .las state
    let before = validate_document_against_layer_state(&doc, &parsed);
    assert!(!before.matches);
    assert!(!before.mismatches.is_empty());

    // Import into CadDocument + restore via acadrust::layer_state
    let (_handle, restored_count) = import_las_into_document(&mut doc, parsed.clone(), true);
    assert_eq!(restored_count, Some(2));

    // Verify stored states in doc (`ACAD_LAYERSTATES`) and post-restore validation
    let doc_states = extract_document_layer_states(&doc);
    assert_eq!(doc_states.len(), 1);
    assert_eq!(doc_states[0].name, "PLOT_CONSTRUCTION");

    let after = validate_document_against_layer_state(&doc, &parsed);
    assert!(after.matches, "mismatches: {:?}", after.mismatches);

    // Verify direct parse_las_str also handles AcDbLayerState banner
    let with_banner = format!("AcDbLayerState\n{las_text}");
    let reparsed = parse_las_str(&with_banner).unwrap();
    assert_eq!(reparsed.name, "PLOT_CONSTRUCTION");

    // Verify UTF-16LE BOM .las files decode identically
    let utf16_path = las_path.parent().unwrap().join("plot_utf16.las");
    let mut utf16_bytes = vec![0xFFu8, 0xFEu8];
    for unit in las_text.encode_utf16() {
        utf16_bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&utf16_path, utf16_bytes).unwrap();
    let parsed_u16 = read_las_file(&utf16_path).unwrap();
    assert_eq!(parsed_u16.name, "PLOT_CONSTRUCTION");
    assert_eq!(parsed_u16.layers.len(), 2);

    let _ = std::fs::remove_dir_all(las_path.parent().unwrap());
}

#[test]
fn compliance_rules_evaluate_builtin_domain_and_pending_metrics_in_audit_report() {
    let toml_src = r#"
[meta]
name = "fire-code-pack"

[[compliance_rules]]
id = "GB50016-DOOR-MIN"
target = "door_min_clear_width_mm"
min = 900.0
severity = "error"

[[compliance_rules]]
id = "ZERO-LAYER-BAN"
target = "zero_layer_entity_count"
max = 0.0
severity = "warning"

[[compliance_rules]]
id = "ROGUE-LAYERS-EQ-0"
target = "non_standard_layers_count"
equals = 0
severity = "error"
"#;

    let profile = load_standards_from_toml_str(toml_src, None).expect("parse compliance pack");
    assert_eq!(profile.profile_name, "fire-code-pack");
    assert_eq!(profile.compliance_rules.len(), 3);

    // 1. Empty document with no extra_metrics:
    //    - GB50016-DOOR-MIN -> pending_domain_metrics (accounted for in JSON, no score penalty)
    //    - ZERO-LAYER-BAN -> passed (0 <= 0)
    //    - ROGUE-LAYERS-EQ-0 -> passed (0 == 0)
    let clean_doc = CadDocument::new();
    let rep_pending = check_document_against_standards(&clean_doc, &profile);
    let rep_json = serde_json::to_string(&rep_pending).unwrap();
    assert!(rep_json.contains("GB50016-DOOR-MIN"));
    assert_eq!(rep_pending.compliance_rule_results.len(), 3);
    assert_eq!(
        rep_pending.compliance_rule_results[0].status,
        "pending_domain_metrics"
    );
    assert_eq!(rep_pending.compliance_rule_results[0].min, Some(900.0));
    assert_eq!(rep_pending.compliance_rule_results[1].status, "passed");
    assert_eq!(rep_pending.compliance_rule_results[2].status, "passed");
    assert_eq!(rep_pending.total_violations, 0);
    assert_eq!(rep_pending.compliance_score, 100.0);

    // 2. Supply violating domain metric (800mm < 900mm) + draw 1 line on layer "0" -> both violated!
    let mut dirty_doc = CadDocument::new();
    let mut line_on_zero = Line::from_coords(0.0, 0.0, 0.0, 100.0, 0.0, 0.0);
    line_on_zero.common.layer = "0".to_string();
    dirty_doc.add_entity(EntityType::Line(line_on_zero)).unwrap();

    let mut bad_metrics = BTreeMap::new();
    bad_metrics.insert("door_min_clear_width_mm".to_string(), 800.0);
    let rep_violated =
        check_document_against_standards_with_metrics(&dirty_doc, &profile, &bad_metrics);
    assert_eq!(rep_violated.compliance_rule_results[0].status, "violated");
    assert_eq!(
        rep_violated.compliance_rule_results[0].observed_number,
        Some(800.0)
    );
    assert_eq!(rep_violated.compliance_rule_results[1].status, "violated");
    assert_eq!(
        rep_violated.compliance_rule_results[1].observed_number,
        Some(1.0)
    );
    assert_eq!(rep_violated.compliance_rule_results[2].status, "passed");
    assert_eq!(rep_violated.total_violations, 2);
    assert!(rep_violated.compliance_score < 100.0);

    // 3. Supply passing domain metric (950mm >= 900mm) on clean_doc -> all 3 passed, score 100.0!
    let mut ok_metrics = BTreeMap::new();
    ok_metrics.insert("door_min_clear_width_mm".to_string(), 950.0);
    let rep_passed =
        check_document_against_standards_with_metrics(&clean_doc, &profile, &ok_metrics);
    assert!(rep_passed
        .compliance_rule_results
        .iter()
        .all(|r| r.status == "passed"));
    assert_eq!(rep_passed.total_violations, 0);
    assert_eq!(rep_passed.compliance_score, 100.0);
}
