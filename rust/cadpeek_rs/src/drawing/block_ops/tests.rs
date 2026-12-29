use super::*;
use acadrust::{
    entities::Insert,
    objects::{BlockEvaluationGraph, Dictionary, DynamicBlockData, DynamicBlockObject, ObjectType},
    DxfVersion, Vector3,
};

#[test]
fn owner_dictionary_dynamic_status_matches_guards_and_definitions() {
    for (dictionary, graph) in [(false, false), (true, false), (true, true)] {
        let mut doc = CadDocument::new();
        doc.dwg_source_version = Some(DxfVersion::AC1032);
        let def = crate::drawing::entities::block_record(&mut doc, "DOOR", false).unwrap();
        if dictionary {
            let mut dict = Dictionary::new();
            dict.handle = doc.allocate_handle();
            dict.owner = def;
            if graph {
                let node = doc.allocate_handle();
                dict.add_entry("ACAD_ENHANCEDBLOCK", node);
                doc.objects.insert(
                    node,
                    ObjectType::DynamicBlock(DynamicBlockObject {
                        handle: node,
                        owner: dict.handle,
                        data: DynamicBlockData::EvaluationGraph(BlockEvaluationGraph::default()),
                        ..Default::default()
                    }),
                );
            }
            doc.objects
                .insert(dict.handle, ObjectType::Dictionary(dict));
        }
        assert!(!doc.is_dynamic_block(def));
        let defs = crate::block_defs::extract_referenced_block_definitions(&doc, &["DOOR".into()]);
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].is_dynamic_block, graph);
        let mut ins = Insert::new("DOOR", Vector3::ZERO);
        let attached = crate::drawing::attributes::attach(&mut doc, &mut ins, Default::default());
        assert_eq!(attached.is_err(), graph);
        let h = doc.add_entity(EntityType::Insert(ins)).unwrap();
        let entity = doc.get_entity(h).unwrap();
        assert_eq!(ensure_blockifiable_entity(&doc, entity, h).is_err(), graph);
        let renamed = apply_rename_block(
            &mut doc,
            &mut Batch::new(),
            json!({
                "op": "rename_block", "old_name": "DOOR", "new_name": "GATE"
            }),
        );
        assert_eq!(renamed.is_err(), graph);
        assert_eq!(doc.block_records.contains("DOOR"), graph);
    }
}
