use acadrust::classes::aec::{arch, civil};
use acadrust::classes::DxfClass;
use acadrust::document::FieldDef;
use acadrust::entities::{
    AttributeEntity, EntityType, Insert, Line, MText, Underlay, UnderlayDisplayFlags,
};
use acadrust::objects::{
    BlockElement, BlockEvalExpression, BlockEvaluationGraph, BlockEvaluationNode,
    BlockFlipParameter, BlockLinearParameter, BlockLookupAction, BlockLookupColumn,
    BlockLookupParameter, BlockOnePointParameter, BlockParameter, BlockPropertiesTable,
    BlockPropertiesTableField, BlockPropertiesTableValue, BlockRepresentationData,
    BlockTwoPointParameter, BlockVisibilityParameter, BlockVisibilityState, Dictionary,
    DynamicBlockData, DynamicBlockObject, GeoData, MTextContext, ObjectContextData,
    ObjectContextKind, ObjectDataField, ObjectDataTable, ObjectDataType, ObjectDataValue,
    ObjectType, Scale, UnderlayDefinition, XRecord, XRecordEntry,
};
use acadrust::sheet_set::SheetSetDatabase;
use acadrust::tables::BlockRecord;
use acadrust::types::{Handle, Vector2, Vector3};
use acadrust::CadDocument;

use cad_enablers::{
    evaluate_annotative_visibility_and_transform, evaluate_diesel_expression,
    evaluate_document_fields, extract_dynamic_block_instance,
    extract_dynamic_blocks_from_entities, extract_underlays_and_gis, group_dynamic_bom_variants,
    group_dynamic_bom_variants_from_entities, group_dynamic_bom_variants_from_instances,
    group_dynamic_bom_variants_from_placements, inspect_vertical_classes,
    merge_legacy_multiline_attribs, run_db_integrity_audit, run_smart_block_count,
    DynamicParamValue, EnablerFieldContext,
};

/// Build a dynamic block definition (`DOOR_DYN`) with:
/// - `DoorWidth` (`BlockLinearParameter`, node 10)
/// - `FlipState` (`BlockFlipParameter`, node 11)
/// - `Visibility` (`BlockVisibilityParameter`, node 12, states: `"Single"`, `"Double"`)
/// - `ModelLookup` (`BlockLookupParameter`, node 13 -> `BlockLookupAction`, node 14)
///   mapping `(DoorWidth=900 -> "D-0900", DoorWidth=1500 -> "D-1500")`
fn build_dynamic_door_doc() -> (CadDocument, Handle, Handle, Handle) {
    let mut doc = CadDocument::new();

    // Canonical dynamic block definition
    let def_handle = doc.allocate_handle();
    let mut def_rec = BlockRecord::new("DOOR_DYN");
    def_rec.handle = def_handle;
    doc.block_records.add(def_rec).unwrap();

    // Anonymous evaluated variants *U1 (900mm), *U2 (1500mm)
    let u1_handle = doc.allocate_handle();
    let mut u1_rec = BlockRecord::new("*U1");
    u1_rec.handle = u1_handle;
    u1_rec.flags.anonymous = true;
    doc.block_records.add(u1_rec).unwrap();

    let u2_handle = doc.allocate_handle();
    let mut u2_rec = BlockRecord::new("*U2");
    u2_rec.handle = u2_handle;
    u2_rec.flags.anonymous = true;
    doc.block_records.add(u2_rec).unwrap();

    // Build evaluation graph attached to DOOR_DYN xdict -> ACAD_ENHANCEDBLOCK
    let def_xdict_h = doc.allocate_handle();
    let graph_h = doc.allocate_handle();

    let lin_h = doc.allocate_handle();
    let flip_h = doc.allocate_handle();
    let vis_h = doc.allocate_handle();
    let lkp_param_h = doc.allocate_handle();
    let lkp_action_h = doc.allocate_handle();
    let grip_h = doc.allocate_handle();
    let size_h = doc.allocate_handle();

    let mut grip = acadrust::objects::BlockPointParameter::default();
    grip.parameter.parameter.element.eval.node_id = 15;
    grip.position_name = "Grip".into();
    let mut size = acadrust::objects::BlockXYParameter::default();
    size.parameter.parameter.element.eval.node_id = 16;
    size.parameter.definition_end_point = Vector3::new(40.0, 70.0, 0.0);
    size.x_label = "Size X".into();
    size.y_label = "Size Y".into();

    let mut lin = BlockLinearParameter::default();
    lin.parameter.parameter.element.eval.node_id = 10;
    lin.parameter.parameter.show_properties = true;
    lin.parameter.definition_base_point = Vector3::ZERO;
    lin.parameter.definition_end_point = Vector3::new(900.0, 0.0, 0.0);
    lin.distance_name = "DoorWidth".to_string();
    lin.distance = 900.0;

    let mut flip = BlockFlipParameter::default();
    flip.parameter.parameter.element.eval.node_id = 11;
    flip.parameter.parameter.show_properties = true;
    flip.flip_label = "FlipState".to_string();
    flip.base_state_label = "Not Flipped".to_string();
    flip.flipped_state_label = "Flipped".to_string();

    let mut vis = BlockVisibilityParameter::default();
    vis.handle = vis_h;
    vis.owner = graph_h;
    vis.eval_node_id = 12;
    vis.show_properties = true;
    vis.name = "Visibility".to_string();
    vis.states = vec![
        BlockVisibilityState {
            name: "Single".to_string(),
            visible_blocks: Vec::new(),
            visible_params: vec![lin_h, flip_h, lkp_param_h],
        },
        BlockVisibilityState {
            name: "Double".to_string(),
            visible_blocks: Vec::new(),
            visible_params: vec![lin_h, flip_h, lkp_param_h],
        },
    ];

    let mut lkp_param = BlockLookupParameter::default();
    lkp_param.parameter.parameter.element.eval.node_id = 13;
    lkp_param.parameter.parameter.show_properties = true;
    lkp_param.index = 14;
    lkp_param.lookup_name = "ModelLookup".to_string();

    let mut lkp_action = BlockLookupAction::default();
    lkp_action.action.element.eval.node_id = 14;
    lkp_action.row_count = 2;
    lkp_action.column_count = 2;
    lkp_action.columns = vec![
        BlockLookupColumn {
            node_id: 10,
            lookup_property: false,
            unmatched_name: String::new(),
            writable: true,
            connection_name: "DoorWidth".to_string(),
            ..Default::default()
        },
        BlockLookupColumn {
            node_id: 13,
            lookup_property: true,
            unmatched_name: "Custom".to_string(),
            writable: true,
            connection_name: "ModelLookup".to_string(),
            ..Default::default()
        },
    ];
    lkp_action.expressions = vec![
        "900".to_string(),
        "DN900-STD".to_string(),
        "1500".to_string(),
        "DN1500-WIDE".to_string(),
    ];

    let graph = BlockEvaluationGraph {
        first_node_id: 10,
        first_node_id_copy: 10,
        nodes: vec![
            BlockEvaluationNode {
                id: 10,
                expression: lin_h,
                ..Default::default()
            },
            BlockEvaluationNode {
                id: 11,
                expression: flip_h,
                ..Default::default()
            },
            BlockEvaluationNode {
                id: 12,
                expression: vis_h,
                ..Default::default()
            },
            BlockEvaluationNode {
                id: 13,
                expression: lkp_param_h,
                ..Default::default()
            },
            BlockEvaluationNode {
                id: 14,
                expression: lkp_action_h,
                ..Default::default()
            },
            BlockEvaluationNode {
                id: 15,
                expression: grip_h,
                ..Default::default()
            },
            BlockEvaluationNode {
                id: 16,
                expression: size_h,
                ..Default::default()
            },
        ],
        edges: Vec::new(),
    };

    let insert_dyn = |doc: &mut CadDocument, h: Handle, owner: Handle, name: &str, data: DynamicBlockData| {
        doc.objects.insert(
            h,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: h,
                owner,
                dxf_name: name.to_string(),
                cpp_class_name: name.to_string(),
                data,
                ..Default::default()
            }),
        );
    };

    insert_dyn(&mut doc, lin_h, graph_h, "BLOCKLINEARPARAMETER", DynamicBlockData::LinearParameter(Box::new(lin)));
    insert_dyn(&mut doc, flip_h, graph_h, "BLOCKFLIPPARAMETER", DynamicBlockData::FlipParameter(Box::new(flip)));
    doc.objects
        .insert(vis_h, ObjectType::BlockVisibilityParameter(Box::new(vis.clone())));
    doc.block_visibility_params.insert(vis_h, vis);
    insert_dyn(&mut doc, lkp_param_h, graph_h, "BLOCKLOOKUPPARAMETER", DynamicBlockData::LookupParameter(Box::new(lkp_param)));
    insert_dyn(&mut doc, lkp_action_h, graph_h, "BLOCKLOOKUPACTION", DynamicBlockData::LookupAction(Box::new(lkp_action)));
    insert_dyn(&mut doc, grip_h, graph_h, "BLOCKPOINTPARAMETER", DynamicBlockData::PointParameter(Box::new(grip)));
    insert_dyn(&mut doc, size_h, graph_h, "BLOCKXYPARAMETER", DynamicBlockData::XYParameter(Box::new(size)));
    insert_dyn(&mut doc, graph_h, def_xdict_h, "ACAD_EVALUATION_GRAPH", DynamicBlockData::EvaluationGraph(graph));

    let mut def_xdict = Dictionary::new();
    def_xdict.handle = def_xdict_h;
    def_xdict.owner = def_handle;
    def_xdict.add_entry("ACAD_ENHANCEDBLOCK", graph_h);
    doc.objects
        .insert(def_xdict_h, ObjectType::Dictionary(def_xdict));

    // Helper to attach AcDbBlockRepresentation + cached parameter XRecords (WITHOUT caching lookup node 13!)
    let attach_instance_cache = |doc: &mut CadDocument,
                                 ins_h: Handle,
                                 (width, grip_x): (f64, f64),
                                 flipped: bool,
                                 vis_state: &str| {
        let xdict_h = doc.allocate_handle();
        let rep_dict_h = doc.allocate_handle();
        let rep_obj_h = doc.allocate_handle();
        let app_cache_h = doc.allocate_handle();
        let enhanced_data_h = doc.allocate_handle();

        // Linear param cache (node 10): two 3D points -> distance = width
        let lin_xr_h = doc.allocate_handle();
        let mut lin_xr = XRecord::named("10");
        lin_xr.handle = lin_xr_h;
        lin_xr.owner = enhanced_data_h;
        lin_xr.entries = vec![
            XRecordEntry::point3d(10, 0.0, 0.0, 0.0),
            XRecordEntry::point3d(11, width, 0.0, 0.0),
        ];
        doc.objects.insert(lin_xr_h, ObjectType::XRecord(lin_xr));

        // Flip param cache (node 11)
        let flip_xr_h = doc.allocate_handle();
        let mut flip_xr = XRecord::named("11");
        flip_xr.handle = flip_xr_h;
        flip_xr.owner = enhanced_data_h;
        flip_xr.entries = vec![
            XRecordEntry::int16(90, 0),
            XRecordEntry::int16(90, 0),
            XRecordEntry::int16(90, 0),
            XRecordEntry::int16(90, 0),
            XRecordEntry::int16(93, if flipped { 1 } else { 0 }),
        ];
        doc.objects.insert(flip_xr_h, ObjectType::XRecord(flip_xr));

        // Visibility param cache (node 12)
        let vis_xr_h = doc.allocate_handle();
        let mut vis_xr = XRecord::named("12");
        vis_xr.handle = vis_xr_h;
        vis_xr.owner = enhanced_data_h;
        vis_xr.entries = vec![XRecordEntry::string(1, vis_state)];
        doc.objects.insert(vis_xr_h, ObjectType::XRecord(vis_xr));

        let grip_xr_h = doc.allocate_handle();
        let mut grip_xr = XRecord::named("15");
        grip_xr.handle = grip_xr_h;
        grip_xr.owner = enhanced_data_h;
        grip_xr.entries = vec![XRecordEntry::point3d(10, grip_x, -grip_x, 0.0)];
        doc.objects.insert(grip_xr_h, ObjectType::XRecord(grip_xr));

        // Intentionally NO cached XRecord for node 13 (lookup) -> tests acadrust #1134 resolution!

        let mut enhanced_dict = Dictionary::new();
        enhanced_dict.handle = enhanced_data_h;
        enhanced_dict.owner = app_cache_h;
        enhanced_dict.add_entry("10", lin_xr_h);
        enhanced_dict.add_entry("11", flip_xr_h);
        enhanced_dict.add_entry("12", vis_xr_h);
        enhanced_dict.add_entry("15", grip_xr_h);
        doc.objects
            .insert(enhanced_data_h, ObjectType::Dictionary(enhanced_dict));

        let mut app_cache = Dictionary::new();
        app_cache.handle = app_cache_h;
        app_cache.owner = rep_dict_h;
        app_cache.add_entry("ACAD_ENHANCEDBLOCKDATA", enhanced_data_h);
        doc.objects
            .insert(app_cache_h, ObjectType::Dictionary(app_cache));

        doc.objects.insert(
            rep_obj_h,
            ObjectType::DynamicBlock(DynamicBlockObject {
                handle: rep_obj_h,
                owner: rep_dict_h,
                dxf_name: "ACDB_BLOCKREPRESENTATION_DATA".to_string(),
                cpp_class_name: "AcDbBlockRepresentationData".to_string(),
                data: DynamicBlockData::Representation(BlockRepresentationData {
                    flags: 0,
                    block: def_handle,
                }),
                ..Default::default()
            }),
        );
        doc.block_representations.insert(rep_obj_h, def_handle);

        let mut rep_dict = Dictionary::new();
        rep_dict.handle = rep_dict_h;
        rep_dict.owner = xdict_h;
        rep_dict.add_entry("AppDataCache", app_cache_h);
        rep_dict.add_entry("AcDbBlockRepresentationData", rep_obj_h);
        doc.objects
            .insert(rep_dict_h, ObjectType::Dictionary(rep_dict));

        let mut xdict = Dictionary::new();
        xdict.handle = xdict_h;
        xdict.owner = ins_h;
        xdict.add_entry("AcDbBlockRepresentation", rep_dict_h);
        doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

        if let Some(EntityType::Insert(ins)) = doc.get_entity_mut(ins_h) {
            ins.common.xdictionary_handle = Some(xdict_h);
        }
    };

    // Place 2x 900mm doors and 1x 1500mm door
    let h_door_1 = doc
        .add_entity(EntityType::Insert(Box::new(Insert::new(
            "*U1",
            Vector3::new(0.0, 0.0, 0.0),
        ))))
        .unwrap();
    let h_door_2 = doc
        .add_entity(EntityType::Insert(Box::new(Insert::new(
            "*U1",
            Vector3::new(3000.0, 0.0, 0.0),
        ))))
        .unwrap();
    let h_door_3 = doc
        .add_entity(EntityType::Insert(Box::new(Insert::new(
            "*U2",
            Vector3::new(6000.0, 0.0, 0.0),
        ))))
        .unwrap();

    attach_instance_cache(&mut doc, h_door_1, (900.0, 10.0), false, "Single");
    attach_instance_cache(&mut doc, h_door_2, (900.0, 20.0), false, "Single");
    attach_instance_cache(&mut doc, h_door_3, (1500.0, 10.0), true, "Double");

    (doc, h_door_1, h_door_2, h_door_3)
}

#[test]
fn bom_ignores_point_grips_but_retains_xy_dimensions() {
    let (doc, first, second, _) = build_dynamic_door_doc();
    for (handle, x) in [(first, 10.0), (second, 20.0)] {
        let EntityType::Insert(insert) = doc.get_entity(handle).unwrap() else {
            panic!("expected insert");
        };
        let info = extract_dynamic_block_instance(&doc, insert);
        assert_eq!(info.parameters["Grip X"], DynamicParamValue::Real(x));
        assert_eq!(info.parameters["Grip Y"], DynamicParamValue::Real(-x));
        // The instance itself records which keys are grips; Size X/Y are XY dimensions.
        let grips: Vec<&str> = info.point_grip_parameters.iter().map(String::as_str).collect();
        assert_eq!(grips, ["Grip X", "Grip Y"]);
    }

    let variants = group_dynamic_bom_variants(&doc);
    assert_eq!(variants.len(), 2);
    let pair = variants.iter().find(|v| v.count == 2).unwrap();
    let keys = &pair.key_dimensional_params;
    assert_eq!(keys["DoorWidth"], DynamicParamValue::Real(900.0));
    assert_eq!(keys["Size X"], DynamicParamValue::Real(40.0));
    assert_eq!(keys["Size Y"], DynamicParamValue::Real(70.0));
    assert!(!keys.contains_key("Grip X") && !keys.contains_key("Grip Y"));
    assert!(!pair.variant_signature.contains("Grip"));

    // `inspect` groups the instances it already extracted, without the document:
    // that path must split exactly as the document path does.
    let instances = cad_enablers::extract_all_dynamic_blocks(&doc);
    assert_eq!(group_dynamic_bom_variants_from_instances(&instances), variants);

    // Instances that went through JSON keep their grip names and group the same way.
    let json = serde_json::to_value(&instances).unwrap();
    assert_eq!(json[0]["point_grip_parameters"], serde_json::json!(["Grip X", "Grip Y"]));
    let decoded: Vec<cad_enablers::DynamicBlockInstanceInfo> =
        serde_json::from_value(json).unwrap();
    assert_eq!(group_dynamic_bom_variants_from_instances(&decoded), variants);
}

#[test]
fn bom_from_instances_reads_grip_names_from_the_instances() {
    let (doc, first, second, third) = build_dynamic_door_doc();
    let mut instances = cad_enablers::extract_all_dynamic_blocks(&doc);
    assert_eq!(instances.len(), 3);

    // Without the grip record the grip coordinates are ordinary keys again, so the
    // two 900 doors whose grips sit at X=10 and X=20 fall into separate variants.
    for info in &mut instances {
        info.point_grip_parameters.clear();
    }
    let variants = group_dynamic_bom_variants_from_instances(&instances);
    assert_eq!(variants.len(), 3);
    assert!(variants.iter().all(|v| v.count == 1));
    let handle_of = |h: Handle| format!("{:X}", h.value());
    for (handle, x) in [(first, 10.0), (second, 20.0), (third, 10.0)] {
        let variant = variants.iter().find(|v| v.insert_handles == [handle_of(handle)]).unwrap();
        assert_eq!(variant.key_dimensional_params["Grip X"], DynamicParamValue::Real(x));
    }

    // An empty grip record is left out of the JSON, so drawings without point
    // parameters keep their previous `dynamic_blocks` output.
    let json = serde_json::to_value(&instances[0]).unwrap();
    assert!(json.get("point_grip_parameters").is_none());
    let decoded: cad_enablers::DynamicBlockInstanceInfo = serde_json::from_value(json).unwrap();
    assert!(decoded.point_grip_parameters.is_empty());
    assert!(group_dynamic_bom_variants_from_instances(&[]).is_empty());
}

#[test]
fn bom_keeps_a_dimension_that_overwrites_a_same_named_grip() {
    let (mut doc, _, _, _) = build_dynamic_door_doc();
    for object in doc.objects.values_mut() {
        if let ObjectType::DynamicBlock(DynamicBlockObject {
            data: DynamicBlockData::XYParameter(size),
            ..
        }) = object
        {
            size.x_label = "Grip X".into();
        }
    }
    let instances = cad_enablers::extract_all_dynamic_blocks(&doc);
    for info in &instances {
        let grips: Vec<&str> = info.point_grip_parameters.iter().map(String::as_str).collect();
        assert_eq!(grips, ["Grip Y"]);
    }
    let variants = group_dynamic_bom_variants(&doc);
    assert_eq!(group_dynamic_bom_variants_from_instances(&instances), variants);
    assert_eq!(variants.len(), 2);
    for variant in variants {
        assert_eq!(variant.key_dimensional_params["Grip X"], DynamicParamValue::Real(40.0));
        assert!(!variant.key_dimensional_params.contains_key("Grip Y"));
    }
}

#[test]
fn dynamic_block_lookup_evaluates_uncached_rows_and_bom_variants_split_by_dimension() {
    let (doc, h_door_1, _h_door_2, h_door_3) = build_dynamic_door_doc();

    let EntityType::Insert(ins1) = doc.get_entity(h_door_1).unwrap() else {
        panic!("expected insert");
    };
    let info1 = extract_dynamic_block_instance(&doc, ins1);
    assert!(info1.is_dynamic);
    assert_eq!(info1.canonical_block_name, "DOOR_DYN");
    assert_eq!(info1.visibility_state.as_deref(), Some("Single"));
    assert_eq!(
        info1.parameters.get("DoorWidth"),
        Some(&DynamicParamValue::Real(900.0))
    );
    assert_eq!(
        info1.parameters.get("FlipState"),
        Some(&DynamicParamValue::Bool(false))
    );
    // Uncached lookup resolved from BlockLookupAction instead of "Custom"!
    assert_eq!(
        info1.parameters.get("ModelLookup"),
        Some(&DynamicParamValue::Text("DN900-STD".to_string()))
    );
    assert!(info1
        .lookup_matches
        .iter()
        .any(|m| m.parameter_name == "ModelLookup" && m.resolved_value == "DN900-STD" && m.matched_from_table));

    let EntityType::Insert(ins3) = doc.get_entity(h_door_3).unwrap() else {
        panic!("expected insert");
    };
    let info3 = extract_dynamic_block_instance(&doc, ins3);
    assert_eq!(info3.visibility_state.as_deref(), Some("Double"));
    assert_eq!(
        info3.parameters.get("DoorWidth"),
        Some(&DynamicParamValue::Real(1500.0))
    );
    assert_eq!(
        info3.parameters.get("FlipState"),
        Some(&DynamicParamValue::Bool(true))
    );
    assert_eq!(
        info3.parameters.get("ModelLookup"),
        Some(&DynamicParamValue::Text("DN1500-WIDE".to_string()))
    );

    // BOM variants must count 900mm (x2) and 1500mm (x1) as distinct variants!
    let variants = group_dynamic_bom_variants(&doc);
    assert_eq!(variants.len(), 2);
    let counts: Vec<usize> = variants.iter().map(|v| v.count).collect();
    assert!(counts.contains(&2));
    assert!(counts.contains(&1));
    // Source-level grouping counts INSERT entities, not expanded placements: it has no
    // placement path to report, and its wire shape stays exactly as before.
    for variant in &variants {
        assert!(variant.insert_handle_paths.is_empty());
        assert!(variant.insert_spaces.is_empty());
        let wire = serde_json::to_value(variant).unwrap();
        assert!(wire.get("insert_handle_paths").is_none(), "{wire}");
        assert!(wire.get("insert_spaces").is_none(), "{wire}");
        assert_eq!(wire["insert_handles"].as_array().unwrap().len(), variant.count);
    }
}

/// `measure` counts placements, and a nested or MINSERT placement repeats one INSERT (#1423).
#[test]
fn bom_variants_count_placement_multiplicity_and_skip_empty_or_static_rows() {
    let (doc, h_door_1, h_door_2, h_door_3) = build_dynamic_door_doc();
    let info = |h: Handle| {
        let EntityType::Insert(ins) = doc.get_entity(h).unwrap() else {
            panic!("expected insert");
        };
        extract_dynamic_block_instance(&doc, ins)
    };

    // 900 mm door placed 3 + 2 times; the 1500 mm door was not counted at all.
    let variants = group_dynamic_bom_variants_from_placements([
        (info(h_door_1), 3),
        (info(h_door_2), 2),
        (info(h_door_3), 0),
    ]);
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0].count, 5);
    assert_eq!(variants[0].insert_handles.len(), 2);

    // A static row never becomes a variant, whatever its multiplicity.
    let mut static_row = info(h_door_3);
    static_row.is_dynamic = false;
    assert!(group_dynamic_bom_variants_from_placements([(static_row, 4)]).is_empty());

    // One placement per INSERT reproduces the entity-based grouping exactly.
    let key = |v: &cad_enablers::DynamicBomVariant| (v.variant_signature.clone(), v.count);
    let from_placements = group_dynamic_bom_variants_from_placements(
        [h_door_1, h_door_2, h_door_3].map(|h| (info(h), 1)),
    );
    assert_eq!(
        group_dynamic_bom_variants(&doc).iter().map(key).collect::<Vec<_>>(),
        from_placements.iter().map(key).collect::<Vec<_>>()
    );
}

#[test]
fn dynamic_block_properties_table_matches_row_values() {
    let mut doc = CadDocument::new();

    let def_handle = doc.allocate_handle();
    let mut def_rec = BlockRecord::new("HEX_BOLT");
    def_rec.handle = def_handle;
    doc.block_records.add(def_rec).unwrap();

    let def_xdict_h = doc.allocate_handle();
    let graph_h = doc.allocate_handle();
    let lin_h = doc.allocate_handle();
    let table_h = doc.allocate_handle();

    let lin = BlockLinearParameter {
        parameter: BlockTwoPointParameter {
            parameter: BlockParameter {
                element: BlockElement {
                    eval: BlockEvalExpression {
                        node_id: 20,
                        ..Default::default()
                    },
                    name: "Diameter".to_string(),
                    ..Default::default()
                },
                show_properties: true,
                chain_actions: false,
            },
            definition_base_point: Vector3::ZERO,
            definition_end_point: Vector3::new(12.0, 0.0, 0.0),
            ..Default::default()
        },
        distance_name: "Diameter".to_string(),
        distance: 12.0,
        ..Default::default()
    };

    // Build BlockPropertiesTable fields in exact acadrust DWG schema order:
    // Col 0: Diameter (handle = lin_h), Col 1: PartSpec (output text)
    let mut fields = vec![
        BlockPropertiesTableField { code: 90, value: BlockPropertiesTableValue::Integer(0) },
        BlockPropertiesTableField { code: 300, value: BlockPropertiesTableValue::Text("BoltTable".into()) },
        BlockPropertiesTableField { code: 301, value: BlockPropertiesTableValue::Text("".into()) },
        BlockPropertiesTableField { code: 91, value: BlockPropertiesTableValue::Integer(2) },
    ];
    // Column 0: Diameter
    fields.extend([
        BlockPropertiesTableField { code: 340, value: BlockPropertiesTableValue::Handle(lin_h) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(0) },
        BlockPropertiesTableField { code: 171, value: BlockPropertiesTableValue::Integer(0) },
        BlockPropertiesTableField { code: 300, value: BlockPropertiesTableValue::Text("Diameter".into()) },
        BlockPropertiesTableField { code: 301, value: BlockPropertiesTableValue::Text("".into()) },
        BlockPropertiesTableField { code: 90, value: BlockPropertiesTableValue::Integer(20) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(-9999) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(-9999) },
        BlockPropertiesTableField { code: 290, value: BlockPropertiesTableValue::Boolean(true) },
        BlockPropertiesTableField { code: 291, value: BlockPropertiesTableValue::Boolean(true) },
        BlockPropertiesTableField { code: 292, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 293, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 294, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 302, value: BlockPropertiesTableValue::Text("".into()) },
        BlockPropertiesTableField { code: 340, value: BlockPropertiesTableValue::Handle(Handle::NULL) },
    ]);
    // Column 1: PartSpec
    fields.extend([
        BlockPropertiesTableField { code: 340, value: BlockPropertiesTableValue::Handle(Handle::NULL) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(0) },
        BlockPropertiesTableField { code: 171, value: BlockPropertiesTableValue::Integer(0) },
        BlockPropertiesTableField { code: 300, value: BlockPropertiesTableValue::Text("PartSpec".into()) },
        BlockPropertiesTableField { code: 301, value: BlockPropertiesTableValue::Text("".into()) },
        BlockPropertiesTableField { code: 90, value: BlockPropertiesTableValue::Integer(21) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(-9999) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(-9999) },
        BlockPropertiesTableField { code: 290, value: BlockPropertiesTableValue::Boolean(true) },
        BlockPropertiesTableField { code: 291, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 292, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 293, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 294, value: BlockPropertiesTableValue::Boolean(false) },
        BlockPropertiesTableField { code: 302, value: BlockPropertiesTableValue::Text("Custom".into()) },
        BlockPropertiesTableField { code: 340, value: BlockPropertiesTableValue::Handle(Handle::NULL) },
    ]);
    // 2 rows: (10.0 -> "M10x30"), (12.0 -> "M12x40")
    fields.extend([
        BlockPropertiesTableField { code: 92, value: BlockPropertiesTableValue::Integer(2) },
        BlockPropertiesTableField { code: 90, value: BlockPropertiesTableValue::Integer(0) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(40) },
        BlockPropertiesTableField { code: 140, value: BlockPropertiesTableValue::Real(10.0) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(1) },
        BlockPropertiesTableField { code: 300, value: BlockPropertiesTableValue::Text("M10x30".into()) },
        BlockPropertiesTableField { code: 90, value: BlockPropertiesTableValue::Integer(1) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(40) },
        BlockPropertiesTableField { code: 140, value: BlockPropertiesTableValue::Real(12.0) },
        BlockPropertiesTableField { code: 170, value: BlockPropertiesTableValue::Integer(1) },
        BlockPropertiesTableField { code: 300, value: BlockPropertiesTableValue::Text("M12x40".into()) },
    ]);

    let table = BlockPropertiesTable {
        parameter: BlockOnePointParameter::default(),
        fields,
    };

    let graph = BlockEvaluationGraph {
        first_node_id: 20,
        first_node_id_copy: 20,
        nodes: vec![
            BlockEvaluationNode { id: 20, expression: lin_h, ..Default::default() },
            BlockEvaluationNode { id: 21, expression: table_h, ..Default::default() },
        ],
        edges: Vec::new(),
    };

    doc.objects.insert(
        lin_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: lin_h,
            owner: graph_h,
            data: DynamicBlockData::LinearParameter(Box::new(lin)),
            ..Default::default()
        }),
    );
    doc.objects.insert(
        table_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: table_h,
            owner: graph_h,
            data: DynamicBlockData::PropertiesTable(Box::new(table)),
            ..Default::default()
        }),
    );
    doc.objects.insert(
        graph_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: graph_h,
            owner: def_xdict_h,
            data: DynamicBlockData::EvaluationGraph(graph),
            ..Default::default()
        }),
    );

    let mut def_xdict = Dictionary::new();
    def_xdict.handle = def_xdict_h;
    def_xdict.owner = def_handle;
    def_xdict.add_entry("ACAD_ENHANCEDBLOCK", graph_h);
    doc.objects
        .insert(def_xdict_h, ObjectType::Dictionary(def_xdict));

    let ins_h = doc
        .add_entity(EntityType::Insert(Box::new(Insert::new("HEX_BOLT", Vector3::ZERO))))
        .unwrap();
    let EntityType::Insert(ins) = doc.get_entity(ins_h).unwrap() else {
        panic!("expected insert");
    };

    let info = extract_dynamic_block_instance(&doc, ins);
    assert_eq!(
        info.parameters.get("PartSpec"),
        Some(&DynamicParamValue::Text("M12x40".to_string()))
    );
}

#[test]
fn merge_legacy_multiline_attribs_handles_acad_mlatt_and_sequential_tags() {
    let mut doc = CadDocument::new();

    // Case 1: Pre-R2018 ACAD_MLATT stored in extension dictionary
    let mut att_mlatt = AttributeEntity::simple("TITLE", "MAIN BUILDING");
    att_mlatt.common.handle = doc.allocate_handle();
    let xdict_h = doc.allocate_handle();
    let mlatt_xr_h = doc.allocate_handle();
    let mut mlatt_xr = XRecord::named("ACAD_MLATT");
    mlatt_xr.handle = mlatt_xr_h;
    mlatt_xr.owner = xdict_h;
    mlatt_xr.entries = vec![
        XRecordEntry::string(1, "FLOOR PLAN"),
        XRecordEntry::string(1, "LEVEL 02"),
    ];
    doc.objects
        .insert(mlatt_xr_h, ObjectType::XRecord(mlatt_xr));
    let mut xdict = Dictionary::new();
    xdict.handle = xdict_h;
    xdict.owner = att_mlatt.common.handle;
    xdict.add_entry("ACAD_MLATT", mlatt_xr_h);
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
    att_mlatt.common.xdictionary_handle = Some(xdict_h);

    // Case 2: Sequential split tags <TAG>, <TAG>_001, <TAG>_002
    let note_0 = AttributeEntity::simple("REMARK", "Line 1: Fire rated");
    let note_2 = AttributeEntity::simple("REMARK_002", "Line 3: Self-closing");
    let note_1 = AttributeEntity::simple("REMARK_001", "Line 2: Smoke seal");

    let merged = merge_legacy_multiline_attribs(&[att_mlatt, note_0, note_2, note_1], &doc);
    assert_eq!(
        merged.get("TITLE").map(String::as_str),
        Some("MAIN BUILDING\nFLOOR PLAN\nLEVEL 02")
    );
    assert_eq!(
        merged.get("REMARK").map(String::as_str),
        Some("Line 1: Fire rated\nLine 2: Smoke seal\nLine 3: Self-closing")
    );
}

#[test]
fn annotative_multi_scale_visibility_and_annoallvisible_fallback() {
    let mut doc = CadDocument::new();
    doc.header.current_annotation_scale = "1:100".to_string();
    doc.header.annotation_scale_value = 0.01;

    // Register AcDbScale objects for 1:50 and 1:100
    let s50_h = doc.allocate_handle();
    let mut s50 = Scale::new("1:50", 1.0, 50.0);
    s50.handle = s50_h;
    doc.objects.insert(s50_h, ObjectType::Scale(s50));

    let s100_h = doc.allocate_handle();
    let mut s100 = Scale::new("1:100", 1.0, 100.0);
    s100.handle = s100_h;
    doc.objects.insert(s100_h, ObjectType::Scale(s100));

    // Create annotative MText with two ObjectContextData leaves
    let mt_h = doc
        .add_entity(EntityType::MText(Box::new(MText::new())))
        .unwrap();
    let xdict_h = doc.allocate_handle();
    let mgr_h = doc.allocate_handle();
    let scales_dict_h = doc.allocate_handle();
    let leaf50_h = doc.allocate_handle();
    let leaf100_h = doc.allocate_handle();

    let ctx50 = ObjectContextData {
        handle: leaf50_h,
        owner_handle: scales_dict_h,
        reactors: vec![scales_dict_h],
        xdictionary_handle: None,
        class_version: 4,
        has_file_to_extension_dictionary: true,
        uses_legacy_mleader_context_base: false,
        is_default: true,
        scale: s50_h,
        kind: ObjectContextKind::MText(MTextContext {
            attachment: 1,
            x_axis_dir: Vector3::new(1.0, 0.0, 0.0),
            insertion: Vector3::new(10.0, 20.0, 0.0),
            rect_width: 50.0,
            rect_height: 10.0,
            extents_width: 40.0,
            extents_height: 8.0,
            column_type: 0,
            columns: None,
        }),
    };
    let ctx100 = ObjectContextData {
        handle: leaf100_h,
        owner_handle: scales_dict_h,
        reactors: vec![scales_dict_h],
        xdictionary_handle: None,
        class_version: 4,
        has_file_to_extension_dictionary: true,
        uses_legacy_mleader_context_base: false,
        is_default: false,
        scale: s100_h,
        kind: ObjectContextKind::MText(MTextContext {
            attachment: 1,
            x_axis_dir: Vector3::new(0.0, 1.0, 0.0), // 90 deg rotation
            insertion: Vector3::new(100.0, 200.0, 0.0),
            rect_width: 100.0,
            rect_height: 20.0,
            extents_width: 80.0,
            extents_height: 16.0,
            column_type: 0,
            columns: None,
        }),
    };

    doc.objects
        .insert(leaf50_h, ObjectType::ObjectContextData(Box::new(ctx50)));
    doc.objects
        .insert(leaf100_h, ObjectType::ObjectContextData(Box::new(ctx100)));

    let mut scales_dict = Dictionary::new();
    scales_dict.handle = scales_dict_h;
    scales_dict.owner = mgr_h;
    scales_dict.add_entry("*A1", leaf50_h);
    scales_dict.add_entry("*A2", leaf100_h);
    doc.objects
        .insert(scales_dict_h, ObjectType::Dictionary(scales_dict));

    let mut mgr_dict = Dictionary::new();
    mgr_dict.handle = mgr_h;
    mgr_dict.owner = xdict_h;
    mgr_dict.add_entry("ACDB_ANNOTATIONSCALES", scales_dict_h);
    doc.objects
        .insert(mgr_h, ObjectType::Dictionary(mgr_dict));

    let mut xdict = Dictionary::new();
    xdict.handle = xdict_h;
    xdict.owner = mt_h;
    xdict.add_entry("AcDbContextDataManager", mgr_h);
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

    doc.get_entity_mut(mt_h).unwrap().common_mut().xdictionary_handle = Some(xdict_h);

    let common = doc.get_entity(mt_h).unwrap().common().clone();

    // Match by scale name "1:100"
    let ev100 = evaluate_annotative_visibility_and_transform(&doc, &common, "1:100");
    assert!(ev100.is_annotative);
    assert!(ev100.visible);
    assert_eq!(ev100.scale_matched.as_deref(), Some("1:100"));
    assert_eq!(ev100.override_location, Some([100.0, 200.0, 0.0]));
    assert!((ev100.override_rotation.unwrap() - std::f64::consts::FRAC_PI_2).abs() < 1e-9);

    // Match by numeric ratio 0.02 (1:50)
    let ev50 = evaluate_annotative_visibility_and_transform(&doc, &common, 0.02_f64);
    assert!(ev50.visible);
    assert_eq!(ev50.scale_matched.as_deref(), Some("1:50"));
    assert_eq!(ev50.override_location, Some([10.0, 20.0, 0.0]));

    // Unmatched scale "1:200" when ANNOALLVISIBLE is absent -> AutoCAD default 1 (visible + defaulted)
    let ev200_absent = evaluate_annotative_visibility_and_transform(&doc, &common, "1:200");
    assert!(ev200_absent.is_annotative);
    assert!(ev200_absent.visible);
    assert!(ev200_absent.anno_all_visible_fallback);
    assert!(ev200_absent.anno_all_visible_defaulted);

    // Explicit ANNOALLVISIBLE=0 -> hidden for unmatched scale "1:200"
    assert!(doc.set_drawing_variable("ANNOALLVISIBLE", "0"));
    let ev200_off = evaluate_annotative_visibility_and_transform(&doc, &common, "1:200");
    assert!(ev200_off.is_annotative);
    assert!(!ev200_off.visible);
    assert!(!ev200_off.anno_all_visible_defaulted);

    // Explicit ANNOALLVISIBLE=1 -> visible with fallback to default 1:50 representation (not defaulted)
    assert!(doc.set_drawing_variable("ANNOALLVISIBLE", "1"));
    let ev200_on = evaluate_annotative_visibility_and_transform(&doc, &common, "1:200");
    assert!(ev200_on.visible);
    assert!(ev200_on.anno_all_visible_fallback);
    assert!(!ev200_on.anno_all_visible_defaulted);
    assert_eq!(ev200_on.override_location, Some([10.0, 20.0, 0.0]));
}

#[test]
fn fields_diesel_and_sheet_set_evaluation_updates_stale_cached_mtext() {
    let mut doc = CadDocument::new();
    doc.summary_info.author = "Alice Structural".to_string();

    // Create a SheetSetDatabase in memory for AcSm evaluation
    let ss = SheetSetDatabase::new("TowerA-Package", "Structural set");
    let ctx = EnablerFieldContext::with_sheet_set(Some(&ss));

    // Direct DIESEL evaluations via acadrust::fields::evaluate_code
    assert_eq!(
        evaluate_diesel_expression(&doc, "$(upper,\"dn150\")", &ctx).as_deref(),
        Some("DN150")
    );
    assert_eq!(
        evaluate_diesel_expression(&doc, "$(+,18,24)", &ctx).as_deref(),
        Some("42")
    );

    // Attach an MTEXT entity hosting a container `_text` field + AcDiesel child field
    let mut mt = MText::new();
    mt.value = "STALE_CACHE".to_string();
    let mt_h = doc.add_entity(EntityType::MText(Box::new(mt))).unwrap();

    let xdict_h = doc.allocate_handle();
    let fdict_h = doc.allocate_handle();
    let container_h = doc.allocate_handle();
    let child_h = doc.allocate_handle();

    let mut xdict = Dictionary::new();
    xdict.handle = xdict_h;
    xdict.owner = mt_h;
    xdict.add_entry("ACAD_FIELD", fdict_h);
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));

    let mut fdict = Dictionary::new();
    fdict.handle = fdict_h;
    fdict.owner = xdict_h;
    fdict.add_entry("TEXT", container_h);
    doc.objects.insert(fdict_h, ObjectType::Dictionary(fdict));

    doc.get_entity_mut(mt_h).unwrap().common_mut().xdictionary_handle = Some(xdict_h);

    doc.fields.insert(
        container_h,
        FieldDef {
            handle: container_h,
            owner: fdict_h,
            evaluator: "_text".to_string(),
            code: "SPEC: %<\\_FldIdx 0>%".to_string(),
            objects: Vec::new(),
        },
    );
    doc.fields.insert(
        child_h,
        FieldDef {
            handle: child_h,
            owner: container_h,
            evaluator: "AcDiesel".to_string(),
            code: "\\AcDiesel $(upper,\"dn150-pn16\")".to_string(),
            objects: Vec::new(),
        },
    );

    let evaluated = evaluate_document_fields(&doc, Some(&ss));
    assert_eq!(evaluated.len(), 1);
    assert_eq!(evaluated[0].cached_text, "STALE_CACHE");
    assert_eq!(
        evaluated[0].evaluated_text.as_deref(),
        Some("SPEC: DN150-PN16")
    );
    assert!(evaluated[0].changed_from_cache);
}

#[test]
fn smart_block_count_detects_overlapping_duplicate_placements() {
    let mut doc = CadDocument::new();

    let b_handle = doc.allocate_handle();
    let mut br = BlockRecord::new("FIRE_HYDRANT");
    br.handle = b_handle;
    doc.block_records.add(br).unwrap();

    // Two identical fire hydrants stacked at exact same (100, 200, 0) + one valid at (500, 200, 0)
    doc.add_entity(EntityType::Insert(Box::new(Insert::new(
        "FIRE_HYDRANT",
        Vector3::new(100.0, 200.0, 0.0),
    ))))
    .unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new(
        "FIRE_HYDRANT",
        Vector3::new(100.0, 200.0, 0.0),
    ))))
    .unwrap();
    doc.add_entity(EntityType::Insert(Box::new(Insert::new(
        "FIRE_HYDRANT",
        Vector3::new(500.0, 200.0, 0.0),
    ))))
    .unwrap();

    let report = run_smart_block_count(&doc);
    assert_eq!(report.total_unique_instances, 2);
    assert_eq!(report.total_duplicate_anomalies, 1);
    assert_eq!(report.overlapping_duplicates.len(), 1);
    assert_eq!(report.overlapping_duplicates[0].block_name, "FIRE_HYDRANT");
    assert_eq!(
        report.overlapping_duplicates[0].insertion_point,
        [100.0, 200.0, 0.0]
    );
}

#[test]
fn db_integrity_audit_reports_clean_and_corrupted_handles() {
    let mut doc = CadDocument::new();
    let line_h = doc
        .add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 100.0, 0.0, 0.0,
        )))
        .unwrap();

    let clean = run_db_integrity_audit(&doc);
    assert!(clean.is_clean);
    assert!(clean.scanned_entities >= 1);

    // Corrupt the entity handle to NULL and verify acadrust::audit detects it
    doc.get_entity_mut(line_h).unwrap().common_mut().handle = Handle::NULL;
    let dirty = run_db_integrity_audit(&doc);
    assert!(!dirty.is_clean);
    assert!(dirty.error_count >= 1);
    assert!(dirty.findings.iter().any(|f| f.code == "NullHandle"));
}

#[test]
fn underlays_geodata_and_map3d_object_data_extraction() {
    let mut doc = CadDocument::new();

    // 1. Add PDF UnderlayDefinition + Underlay entity
    let def_h = doc.allocate_handle();
    let mut udef = UnderlayDefinition::pdf("site_survey.pdf", "Sheet-1");
    udef.handle = def_h;
    udef.name = "SiteSurvey".to_string();
    doc.objects
        .insert(def_h, ObjectType::UnderlayDefinition(udef));

    let mut underlay = Underlay::pdf();
    underlay.definition_handle = def_h;
    underlay.insertion_point = Vector3::new(10.0, 20.0, 0.0);
    underlay.x_scale = 2.0;
    underlay.y_scale = 2.0;
    underlay.z_scale = 1.0;
    underlay.flags = UnderlayDisplayFlags::ON | UnderlayDisplayFlags::CLIPPING;
    underlay.clip_boundary_vertices = vec![
        Vector2::new(0.0, 0.0),
        Vector2::new(100.0, 0.0),
        Vector2::new(100.0, 80.0),
        Vector2::new(0.0, 80.0),
    ];
    doc.add_entity(EntityType::Underlay(Box::new(underlay))).unwrap();

    // 2. Add GeoData with EPSG:3857 definition
    let geo_h = doc.allocate_handle();
    let mut geo = GeoData::new();
    geo.handle = geo_h;
    geo.version = 3;
    geo.coordinate_type = 2;
    geo.design_point = Vector3::new(500.0, 600.0, 0.0);
    geo.reference_point = Vector3::new(121.4737, 31.2304, 0.0);
    geo.north_direction = Vector2::new(0.0, 1.0);
    geo.coordinate_system_definition =
        r#"PROJCS["WGS 84 / Pseudo-Mercator",AUTHORITY["EPSG","3857"]]"#.to_string();
    doc.objects.insert(geo_h, ObjectType::GeoData(Box::new(geo)));

    // 3. Add Map 3D ObjectData table + attach to a Line entity
    let pipe_line_h = doc
        .add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 50.0, 0.0, 0.0,
        )))
        .unwrap();
    let table_def = ObjectDataTable::new(
        "WATER_MAIN",
        vec![
            ObjectDataField::new("DIAMETER_MM", ObjectDataType::Real),
            ObjectDataField::new("MATERIAL", ObjectDataType::Character),
        ],
    );
    let table_h = doc.add_object_data_table(&table_def).unwrap();
    doc.attach_object_data(
        pipe_line_h,
        table_h,
        &[
            ObjectDataValue::Real(300.0),
            ObjectDataValue::Character("DUCTILE_IRON".to_string()),
        ],
    )
    .unwrap();

    let report = extract_underlays_and_gis(&doc);
    assert_eq!(report.underlays.len(), 1);
    assert_eq!(report.underlays[0].underlay_type, "PDFUNDERLAY");
    assert_eq!(report.underlays[0].file_path, "site_survey.pdf");
    assert_eq!(report.underlays[0].page_or_item_name, "Sheet-1");
    assert!(report.underlays[0].is_on);
    assert!(report.underlays[0].is_clipped);
    assert_eq!(report.underlays[0].clip_boundary.len(), 4);

    assert_eq!(report.geodata.len(), 1);
    assert_eq!(report.geodata[0].epsg_code, Some(3857));
    assert_eq!(report.geodata[0].design_point, [500.0, 600.0, 0.0]);

    assert_eq!(report.object_data_tables.len(), 1);
    assert_eq!(report.object_data_tables[0].name, "WATER_MAIN");
    assert_eq!(report.object_data_records.len(), 1);
    assert_eq!(
        report.object_data_records[0].values.get("MATERIAL"),
        Some(&serde_json::json!("DUCTILE_IRON"))
    );
}

#[test]
fn vertical_classes_inspects_arch_wall_door_civil_tin_and_map3d() {
    // 1. AutoCAD Architecture native wall document
    let mut wall_doc = arch::wall(
        Vector3::new(0.0, 0.0, 0.0),
        Vector3::new(4000.0, 0.0, 0.0),
        200.0,
        3000.0,
        None,
    )
    .unwrap();

    // Register an active Map 3D class (instance_count > 0) as well
    let mut map_cls = DxfClass::new("DMMAPMANAGER", "AcMapDMMapManager");
    map_cls.application_name = "AcMapDisplayManagement".to_string();
    map_cls.instance_count = 1;
    wall_doc.classes.add_or_update(map_cls);

    // Also verify decode_document_custom_entities surfaces real native wall geometry
    let enabler_rep = cad_enablers::decode_document_custom_entities(
        &wall_doc,
        &std::collections::HashMap::new(),
        100,
        16,
    );
    assert_eq!(enabler_rep.matched_total, 1);
    assert_eq!(enabler_rep.samples[0].enabler_id, "enabler-acad-arch");
    assert_eq!(
        enabler_rep.samples[0].semantic_props["native_decoded"],
        serde_json::json!(true)
    );
    assert_eq!(
        enabler_rep.samples[0].semantic_props["wall_geometry"]["length"],
        serde_json::json!(4000.0)
    );

    // Stale 0-instance class registration must NOT falsely set has_arch/has_civil3d/has_map3d
    let mut stale_doc = CadDocument::new();
    let mut stale_arch = DxfClass::new("AEC_WALL", "AecDbWall");
    stale_arch.instance_count = 0;
    stale_doc.classes.add_or_update(stale_arch);
    let stale_rep = inspect_vertical_classes(&stale_doc);
    assert!(!stale_rep.has_arch, "0-instance stale AEC class must not set has_arch");
    assert!(!stale_rep.registered_arch_classes.is_empty());

    let arch_report = inspect_vertical_classes(&wall_doc);
    assert!(arch_report.has_arch);
    assert!(arch_report.has_map3d);
    assert_eq!(arch_report.arch_entities.len(), 1);
    assert_eq!(arch_report.arch_entities[0].kind, "Wall");
    let wg = arch_report.arch_entities[0]
        .wall_geometry
        .as_ref()
        .expect("wall geometry decoded");
    assert!((wg.length - 4000.0).abs() < 1e-3);
    assert!((wg.width - 200.0).abs() < 1e-3);
    assert!((wg.height - 3000.0).abs() < 1e-3);
    assert_eq!(arch_report.registered_map3d_classes.len(), 1);

    // 2. Civil 3D native TIN surface document
    let mut civil_doc = CadDocument::new();
    let pts = [
        Vector3::new(0.0, 0.0, 10.0),
        Vector3::new(100.0, 0.0, 12.0),
        Vector3::new(50.0, 100.0, 15.0),
        Vector3::new(100.0, 100.0, 11.0),
    ];
    civil::add_tin_surface_from_triangles(
        &mut civil_doc,
        "EG_SURFACE",
        &pts,
        &[[0, 1, 2], [1, 3, 2]],
        &[false, false],
        None,
    )
    .unwrap();

    let civil_report = inspect_vertical_classes(&civil_doc);
    assert!(civil_report.has_civil3d);
    assert!(!civil_report.civil_entities.is_empty());
    let tin = civil_report
        .civil_entities
        .iter()
        .find(|e| e.kind == "TinSurface")
        .expect("TIN surface detected");
    assert!(tin.tin_vertex_count.unwrap_or(0) >= 4);
    assert!(tin.tin_triangle_count.unwrap_or(0) >= 2);
}

#[test]
fn vertical_classes_decodes_arch_door_and_window_opening_sizes() {
    let door_doc = arch::door(900.0, 2100.0, Some("A-DOOR")).unwrap();
    let door_report = inspect_vertical_classes(&door_doc);
    assert!(door_report.has_arch);
    assert_eq!(door_report.arch_entities.len(), 1);
    assert_eq!(door_report.arch_entities[0].kind, "Door");
    let dsz = door_report.arch_entities[0]
        .opening_size
        .as_ref()
        .expect("door opening size");
    assert!((dsz.width - 900.0).abs() < 1e-3);
    assert!((dsz.height - 2100.0).abs() < 1e-3);

    let win_doc = arch::window(1500.0, 1200.0, Some("A-GLAZ")).unwrap();
    let win_report = inspect_vertical_classes(&win_doc);
    assert_eq!(win_report.arch_entities.len(), 1);
    assert_eq!(win_report.arch_entities[0].kind, "Window");
    let wsz = win_report.arch_entities[0]
        .opening_size
        .as_ref()
        .expect("window opening size");
    assert!((wsz.width - 1500.0).abs() < 1e-3);
    assert!((wsz.height - 1200.0).abs() < 1e-3);
}

#[test]
fn fields_acsm_evaluates_sheet_set_properties_and_acvar_author() {
    let mut doc = CadDocument::new();
    doc.summary_info.author = "Chief Engineer".to_string();

    let mut ss = SheetSetDatabase::new("Substation-220kV", "Master package");
    ss.path = Some("substation.dst".to_string());
    let set_id = ss.sheet_set().id().to_string();
    let ctx = EnablerFieldContext::with_sheet_set(Some(&ss));

    let author = evaluate_diesel_expression(&doc, "%<\\AcVar Author>%", &ctx);
    assert_eq!(author.as_deref(), Some("Chief Engineer"));

    let nav_code = format!("%<\\AcSm Database(\"substation.dst\").SheetSet(\"{set_id}\").Name>%");
    let ss_name = evaluate_diesel_expression(&doc, &nav_code, &ctx);
    assert_eq!(ss_name.as_deref(), Some("Substation-220kV"));
}

#[test]
fn merge_legacy_multiline_attribs_preserves_independent_numeric_suffix_tags() {
    let mut doc = CadDocument::new();

    // 1. Independent suffixed tags without base tag, without ACAD_MLATT, and without _001+_002 chain
    let sensor_01 = AttributeEntity::simple("SENSOR_01", "25C");
    let sensor_02 = AttributeEntity::simple("SENSOR_02", "80C");
    let pin_01 = AttributeEntity::simple("PIN_01", "VCC");
    let pin_02 = AttributeEntity::simple("PIN_02", "GND");
    let rev_2026 = AttributeEntity::simple("REV_2026", "2026-12-11");
    let standalone_001 = AttributeEntity::simple("ROOM_001", "Lobby");

    let preserved = merge_legacy_multiline_attribs(
        &[sensor_01, sensor_02, pin_01, pin_02, rev_2026, standalone_001],
        &doc,
    );
    assert!(!preserved.contains_key("SENSOR"));
    assert_eq!(preserved.get("SENSOR_01").map(String::as_str), Some("25C"));
    assert_eq!(preserved.get("SENSOR_02").map(String::as_str), Some("80C"));
    assert_eq!(preserved.get("PIN_01").map(String::as_str), Some("VCC"));
    assert_eq!(preserved.get("PIN_02").map(String::as_str), Some("GND"));
    assert_eq!(
        preserved.get("REV_2026").map(String::as_str),
        Some("2026-12-11")
    );
    assert_eq!(
        preserved.get("ROOM_001").map(String::as_str),
        Some("Lobby")
    );

    // 2. 3-digit zero-padded _001, _002 chain starting at 001 merges even without unsuffixed base tag
    let n1 = AttributeEntity::simple("NOTE_001", "First line");
    let n2 = AttributeEntity::simple("NOTE_002", "Second line");
    let merged_chain = merge_legacy_multiline_attribs(&[n2, n1], &doc);
    assert_eq!(
        merged_chain.get("NOTE").map(String::as_str),
        Some("First line\nSecond line")
    );

    // 3. 2-digit _01, _02 WITH an ACAD_MLATT marker in xdictionary merges into base tag
    let mut d1 = AttributeEntity::simple("DESC_01", "Line A");
    d1.common.handle = doc.allocate_handle();
    let xdict_h = doc.allocate_handle();
    let xr_h = doc.allocate_handle();
    let mut xr = XRecord::named("ACAD_MLATT");
    xr.handle = xr_h;
    xr.owner = xdict_h;
    xr.entries = vec![XRecordEntry::int16(70, 1)];
    doc.objects.insert(xr_h, ObjectType::XRecord(xr));
    let mut xdict = Dictionary::new();
    xdict.handle = xdict_h;
    xdict.owner = d1.common.handle;
    xdict.add_entry("ACAD_MLATT", xr_h);
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
    d1.common.xdictionary_handle = Some(xdict_h);

    let d2 = AttributeEntity::simple("DESC_02", "Line B");
    let merged_mlatt = merge_legacy_multiline_attribs(&[d1, d2], &doc);
    assert_eq!(
        merged_mlatt.get("DESC").map(String::as_str),
        Some("Line A\nLine B")
    );
}

#[test]
fn dynamic_block_lookup_comma_choice_lists_and_paperspace_entity_iterators() {
    let mut doc = CadDocument::new();

    let def_handle = doc.allocate_handle();
    let mut def_rec = BlockRecord::new("VALVE_DYN");
    def_rec.handle = def_handle;
    doc.block_records.add(def_rec).unwrap();

    let def_xdict_h = doc.allocate_handle();
    let graph_h = doc.allocate_handle();
    let lin_h = doc.allocate_handle();
    let vis_h = doc.allocate_handle();
    let lkp_param_h = doc.allocate_handle();
    let lkp_action_h = doc.allocate_handle();

    let mut lin = BlockLinearParameter::default();
    lin.parameter.parameter.element.eval.node_id = 30;
    lin.parameter.parameter.show_properties = true;
    lin.parameter.definition_base_point = Vector3::ZERO;
    lin.parameter.definition_end_point = Vector3::new(1000.0, 0.0, 0.0);
    lin.distance_name = "Width".to_string();
    lin.distance = 1000.0;

    let mut vis = BlockVisibilityParameter::default();
    vis.handle = vis_h;
    vis.owner = graph_h;
    vis.eval_node_id = 31;
    vis.show_properties = true;
    vis.name = "NominalSize".to_string();
    vis.states = vec![
        BlockVisibilityState {
            name: "DN80".to_string(),
            visible_blocks: Vec::new(),
            visible_params: vec![lin_h, lkp_param_h],
        },
        BlockVisibilityState {
            name: "DN125".to_string(),
            visible_blocks: Vec::new(),
            visible_params: vec![lin_h, lkp_param_h],
        },
    ];

    let mut lkp_param = BlockLookupParameter::default();
    lkp_param.parameter.parameter.element.eval.node_id = 32;
    lkp_param.parameter.parameter.show_properties = true;
    lkp_param.index = 33;
    lkp_param.lookup_name = "CatalogCode".to_string();

    // Row 0 uses unbracketed discrete comma choice lists: Width="900,1000", NominalSize="DN50, DN80, DN100"
    // Row 1 uses exact Width="950" -> verifies "900,1000" does NOT match 950 like an interval [900,1000]!
    let mut lkp_action = BlockLookupAction::default();
    lkp_action.action.element.eval.node_id = 33;
    lkp_action.row_count = 2;
    lkp_action.column_count = 3;
    lkp_action.columns = vec![
        BlockLookupColumn {
            node_id: 30,
            lookup_property: false,
            writable: true,
            connection_name: "Width".to_string(),
            ..Default::default()
        },
        BlockLookupColumn {
            node_id: 31,
            lookup_property: false,
            writable: true,
            connection_name: "NominalSize".to_string(),
            ..Default::default()
        },
        BlockLookupColumn {
            node_id: 32,
            lookup_property: true,
            unmatched_name: "Custom".to_string(),
            writable: true,
            connection_name: "CatalogCode".to_string(),
            ..Default::default()
        },
    ];
    lkp_action.expressions = vec![
        "900,1000".to_string(),
        "DN50, DN80, DN100".to_string(),
        "VLV-STD-PAIR".to_string(),
        "950".to_string(),
        "DN50, DN80, DN100".to_string(),
        "VLV-MID-950".to_string(),
    ];

    let graph = BlockEvaluationGraph {
        first_node_id: 30,
        first_node_id_copy: 30,
        nodes: vec![
            BlockEvaluationNode { id: 30, expression: lin_h, ..Default::default() },
            BlockEvaluationNode { id: 31, expression: vis_h, ..Default::default() },
            BlockEvaluationNode { id: 32, expression: lkp_param_h, ..Default::default() },
            BlockEvaluationNode { id: 33, expression: lkp_action_h, ..Default::default() },
        ],
        edges: Vec::new(),
    };

    doc.objects.insert(
        lin_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: lin_h,
            owner: graph_h,
            dxf_name: "BLOCKLINEARPARAMETER".to_string(),
            data: DynamicBlockData::LinearParameter(Box::new(lin)),
            ..Default::default()
        }),
    );
    doc.objects
        .insert(vis_h, ObjectType::BlockVisibilityParameter(Box::new(vis.clone())));
    doc.block_visibility_params.insert(vis_h, vis);
    doc.objects.insert(
        lkp_param_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: lkp_param_h,
            owner: graph_h,
            dxf_name: "BLOCKLOOKUPPARAMETER".to_string(),
            data: DynamicBlockData::LookupParameter(Box::new(lkp_param)),
            ..Default::default()
        }),
    );
    doc.objects.insert(
        lkp_action_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: lkp_action_h,
            owner: graph_h,
            dxf_name: "BLOCKLOOKUPACTION".to_string(),
            data: DynamicBlockData::LookupAction(Box::new(lkp_action)),
            ..Default::default()
        }),
    );
    doc.objects.insert(
        graph_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: graph_h,
            owner: def_xdict_h,
            dxf_name: "ACAD_EVALUATION_GRAPH".to_string(),
            data: DynamicBlockData::EvaluationGraph(graph),
            ..Default::default()
        }),
    );

    let mut def_xdict = Dictionary::new();
    def_xdict.handle = def_xdict_h;
    def_xdict.owner = def_handle;
    def_xdict.add_entry("ACAD_ENHANCEDBLOCK", graph_h);
    doc.objects
        .insert(def_xdict_h, ObjectType::Dictionary(def_xdict));

    // Place INSERT inside *Paper_Space rather than *Model_Space!
    let ps_handle = doc
        .block_records
        .get("*Paper_Space")
        .map(|b| b.handle)
        .expect("Paper_Space block record exists");
    let mut ps_ins = Insert::new("VALVE_DYN", Vector3::new(50.0, 50.0, 0.0));
    ps_ins.common.owner_handle = ps_handle;
    let ps_ins_h = doc.add_entity(EntityType::Insert(Box::new(ps_ins))).unwrap();

    // Also add a second instance with Width=950 in PaperSpace to test non-interval comma semantics
    let mut ps_ins_mid = Insert::new("VALVE_DYN", Vector3::new(150.0, 50.0, 0.0));
    ps_ins_mid.common.owner_handle = ps_handle;
    let ps_ins_mid_h = doc.add_entity(EntityType::Insert(Box::new(ps_ins_mid))).unwrap();

    // Attach Width=950 override to ps_ins_mid_h
    let xdict_h = doc.allocate_handle();
    let rep_dict_h = doc.allocate_handle();
    let rep_obj_h = doc.allocate_handle();
    let app_cache_h = doc.allocate_handle();
    let enhanced_data_h = doc.allocate_handle();
    let lin_xr_h = doc.allocate_handle();
    let mut lin_xr = XRecord::named("30");
    lin_xr.handle = lin_xr_h;
    lin_xr.owner = enhanced_data_h;
    lin_xr.entries = vec![
        XRecordEntry::point3d(10, 0.0, 0.0, 0.0),
        XRecordEntry::point3d(11, 950.0, 0.0, 0.0),
    ];
    doc.objects.insert(lin_xr_h, ObjectType::XRecord(lin_xr));
    let mut enhanced_dict = Dictionary::new();
    enhanced_dict.handle = enhanced_data_h;
    enhanced_dict.owner = app_cache_h;
    enhanced_dict.add_entry("30", lin_xr_h);
    doc.objects
        .insert(enhanced_data_h, ObjectType::Dictionary(enhanced_dict));
    let mut app_cache = Dictionary::new();
    app_cache.handle = app_cache_h;
    app_cache.owner = rep_dict_h;
    app_cache.add_entry("ACAD_ENHANCEDBLOCKDATA", enhanced_data_h);
    doc.objects
        .insert(app_cache_h, ObjectType::Dictionary(app_cache));
    doc.objects.insert(
        rep_obj_h,
        ObjectType::DynamicBlock(DynamicBlockObject {
            handle: rep_obj_h,
            owner: rep_dict_h,
            dxf_name: "ACDB_BLOCKREPRESENTATION_DATA".to_string(),
            data: DynamicBlockData::Representation(BlockRepresentationData {
                flags: 0,
                block: def_handle,
            }),
            ..Default::default()
        }),
    );
    doc.block_representations.insert(rep_obj_h, def_handle);
    let mut rep_dict = Dictionary::new();
    rep_dict.handle = rep_dict_h;
    rep_dict.owner = xdict_h;
    rep_dict.add_entry("AppDataCache", app_cache_h);
    rep_dict.add_entry("AcDbBlockRepresentationData", rep_obj_h);
    doc.objects
        .insert(rep_dict_h, ObjectType::Dictionary(rep_dict));
    let mut xdict = Dictionary::new();
    xdict.handle = xdict_h;
    xdict.owner = ps_ins_mid_h;
    xdict.add_entry("AcDbBlockRepresentation", rep_dict_h);
    doc.objects.insert(xdict_h, ObjectType::Dictionary(xdict));
    doc.get_entity_mut(ps_ins_mid_h)
        .unwrap()
        .common_mut()
        .xdictionary_handle = Some(xdict_h);

    // ModelSpace has 0 inserts; PaperSpace has 2 inserts!
    assert_eq!(cad_enablers::extract_all_dynamic_blocks(&doc).len(), 0);
    let ps_infos = extract_dynamic_blocks_from_entities(&doc, doc.entities_in_block("*Paper_Space"));
    assert_eq!(ps_infos.len(), 2);

    let first = ps_infos
        .iter()
        .find(|i| i.insert_handle == format!("{:X}", ps_ins_h.value()))
        .unwrap();
    assert_eq!(
        first.parameters.get("CatalogCode"),
        Some(&DynamicParamValue::Text("VLV-STD-PAIR".to_string()))
    );

    let second = ps_infos
        .iter()
        .find(|i| i.insert_handle == format!("{:X}", ps_ins_mid_h.value()))
        .unwrap();
    assert_eq!(
        second.parameters.get("CatalogCode"),
        Some(&DynamicParamValue::Text("VLV-MID-950".to_string()))
    );

    let ps_bom =
        group_dynamic_bom_variants_from_entities(&doc, doc.entities_in_block("*Paper_Space"));
    assert_eq!(ps_bom.len(), 2);
}

/// #1752: duplicates are found in the space a caller names, paper sheets included, and a
/// stack of one evaluated dynamic variant (`*U1`) counts; other anonymous blocks stay out.
#[test]
fn overlapping_insert_duplicates_checks_each_space_and_dynamic_variants() {
    let (mut doc, first, second, third) = build_dynamic_door_doc();
    // The second 900 mm door moved onto the first: the same `*U1` at the same transform.
    if let Some(EntityType::Insert(door)) = doc.get_entity_mut(second) {
        door.insert_point = Vector3::new(0.0, 0.0, 0.0);
    }
    for name in ["VALVE", "*X9"] {
        let mut record = BlockRecord::new(name);
        record.handle = doc.allocate_handle();
        record.flags.anonymous = name.starts_with('*');
        doc.block_records.add(record).unwrap();
    }
    let place = |doc: &mut CadDocument, name: &str, x: f64, paper: bool| -> Handle {
        let insert = EntityType::Insert(Box::new(Insert::new(name, Vector3::new(x, x, 0.0))));
        if paper {
            doc.add_entity_to_layout(insert, "Layout1").unwrap()
        } else {
            doc.add_entity(insert).unwrap()
        }
    };
    let hex = |h: Handle| format!("{:X}", h.value());
    let model_valves = [10.0, 10.0].map(|x| place(&mut doc, "VALVE", x, false));
    let paper_valves = [20.0, 20.0].map(|x| place(&mut doc, "VALVE", x, true));
    // A stacked anonymous block that is no dynamic variant, and a lone VALVE on the sheet.
    place(&mut doc, "*X9", 70.0, false);
    place(&mut doc, "*X9", 70.0, false);
    place(&mut doc, "VALVE", 10.0, true);

    let model = cad_enablers::overlapping_insert_duplicates(&doc, doc.model_space_entities());
    let pairs: Vec<(&str, String, String)> = model
        .iter()
        .map(|d| (d.block_name.as_str(), d.original_handle.clone(), d.duplicate_handle.clone()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("DOOR_DYN", hex(first), hex(second)),
            ("VALVE", hex(model_valves[0]), hex(model_valves[1])),
        ],
        "{model:?}"
    );
    // The third door is another variant (`*U2`) elsewhere: never a copy of the pair.
    assert!(model.iter().all(|d| d.duplicate_handle != hex(third)));
    // acadrust's Model scan agrees on the named block and never sees the `*U1` pair.
    let acad = run_smart_block_count(&doc).overlapping_duplicates;
    assert_eq!(acad.len(), 1);
    assert_eq!(acad[0].duplicate_handle, hex(model_valves[1]));
    assert_eq!(acad[0].original_handle, hex(model_valves[0]));

    // The sheet's own pair, and nothing paired with the Model copies at (10, 10).
    let paper = cad_enablers::overlapping_insert_duplicates(
        &doc,
        doc.entities_in_block("*Paper_Space"),
    );
    assert_eq!(paper.len(), 1, "{paper:?}");
    assert_eq!(paper[0].block_name, "VALVE");
    assert_eq!(paper[0].original_handle, hex(paper_valves[0]));
    assert_eq!(paper[0].duplicate_handle, hex(paper_valves[1]));
    assert_eq!(paper[0].insertion_point, [20.0, 20.0, 0.0]);
    assert!(cad_enablers::overlapping_insert_duplicates(&doc, std::iter::empty()).is_empty());
}
