//! Native AutoCAD engine enablers backed directly by `acadrust` 0.7.0.
//!
//! Exposes seven native AutoCAD capabilities without external runtimes:
//! 1. [`dynamic_blocks`]: Dynamic block parameters, visibility states, lookup &
//!    properties table evaluation, BOM variant grouping, and pre-R2018 `ACAD_MLATT`
//!    multiline attribute merging.
//! 2. [`annotative`]: Annotative multi-scale visibility and transform evaluation
//!    over `object_context_data` (`ACDB_ANNOTATIONSCALES`) and `ANNOALLVISIBLE`.
//! 3. [`native_engines`]: `acadrust::fields` (DIESEL / AcVar / AcSm / AcExpr),
//!    `acadrust::count` (smart block counts + overlapping duplicate anomalies),
//!    `acadrust::audit` (database handle/owner/table integrity), and
//!    `Underlay` / `GeoData` / Map 3D `ObjectData` extraction.
//! 4. [`vertical_classes`]: AutoCAD Architecture (`AEC_*`), Civil 3D (`AECC_*`),
//!    and Map 3D (`acadrust::classes::{arch, civil, map3d}`) ObjectDBX summaries.

pub mod annotative;
pub mod dynamic_blocks;
pub mod enablers_impl;
pub mod native_engines;
pub mod vertical_classes;

pub use enablers_impl::{
    decode_document_custom_entities, decode_document_custom_entities_with_registry,
    default_enabler_registry, is_tarch_class_name, AcadArchEnabler, Civil3dEnabler,
    CustomClassDecodeStats, DecodedCustomEntitySample, DocumentEnablersReport, Map3dEnabler,
    TarchEnabler, UnmatchedCustomEntitySample,
};

pub use annotative::{
    document_anno_all_visible, document_annotation_scale,
    evaluate_annotative_visibility_and_transform, list_document_scales, AnnotativeEval,
    AnnotativeScaleInfo, AnnotativeScaleTarget,
};
pub use dynamic_blocks::{
    extract_all_dynamic_blocks, extract_dynamic_block_instance, extract_dynamic_block_instance_in,
    extract_dynamic_blocks_from_entities, group_dynamic_bom_variants,
    group_dynamic_bom_variants_from_entities, group_dynamic_bom_variants_from_instances,
    group_dynamic_bom_variants_from_placements,
    merge_legacy_multiline_attribs,
    DynamicBlockInstanceInfo, DynamicBomVariant, DynamicInsertMemo, DynamicLookupMatch,
    DynamicParamValue,
};
pub use native_engines::{
    evaluate_diesel_expression, evaluate_document_fields,
    evaluate_document_fields_with_context, evaluate_field_handle,
    extract_document_upstream_metadata, extract_underlays_and_gis, overlapping_insert_duplicates,
    run_db_integrity_audit, run_smart_block_count, run_smart_block_count_in_area,
    AssocVariableSummary, BlockCountBucket, BlockCountSummary, DbAuditFinding, DbIntegrityAuditReport, DocumentUpstreamMetadata,
    DuplicateBlockAnomaly, EnablerFieldContext, EntityObjectDataSummary, EvaluatedFieldEntry,
    FileDependencySummary, GeoDataSummary, ObjectDataFieldSummary, ObjectDataTableSummary,
    SmartBlockCountReport, UnderlaySummary, UnderlaysAndGisReport, VbaModuleAudit,
    VbaProjectAuditSummary,
};
pub use vertical_classes::{
    inspect_vertical_classes, ArchEntitySummary, CivilEntitySummary, ContinuousWallChainSummary,
    MemberSizeSummary, MvBlockRefSummary, OpeningSizeSummary, RegisteredVerticalClass,
    StairSizeSummary, VerticalClassesReport, VerticalObjectSummary, WallGeometrySummary,
};
