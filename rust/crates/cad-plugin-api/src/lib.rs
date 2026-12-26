//! `cad-plugin-api` — Compile-time zero-copy dual plugin trait bus, MCP/CLI
//! bidirectional epistemic elicitation engine, `.maiyulao-context.toml` rule packs,
//! and single declarative `CommandSpec` generator for `maiyulao-cad`.

#![forbid(unsafe_code)]

pub mod analyzer;
pub mod command_spec;
pub mod elicitation;
pub mod enabler;
pub mod reason_codes;
pub mod rule_pack;

pub use analyzer::{
    AecAnalysisReport, AnalyzerRegistry, AnonymousBlockStat, CalibratedDimStats,
    CustomDomainReport, DomainAnalysisReport, DomainAnalyzer, EvidenceTier, FrameSummaryBrief,
    GapHistogramBucket, McadAnalysisReport, SceneSummaryView, TieredDetection,
    TitleblockAnalysisReport, ZeroLayerStyleCluster,
};
pub use command_spec::{
    find_command_spec, generate_cli_schema_json, generate_command_cli_schema_json,
    generate_mcp_tools_list, verify_cli_mcp_flag_parity, ArgSpec, ArgType, CommandSpec,
    McpProfile, COMMAND_SPECS, SPEC_VERSION,
};
pub use elicitation::{
    collect_scene_ambiguities_into, diagnose_scene_ambiguities,
    diagnose_scene_ambiguities_with_pack, infer_unit_posteriors, validate_mcp_flat_schema,
    ElicitationCollector, ElicitationEnvelope, ElicitationOption, ElicitationQuestion,
    ResolutionHint, UnitPosterior, UnitPosteriorReport, VerbKind, MAX_ELICITATION_QUESTIONS,
    MCP_ELICITATION_PROTOCOL,
};
pub use enabler::{
    BatchDecodeRecord, CanonicalPrimitiveDto, CustomEntityRawView, CustomObjectEnabler,
    EnablerOutput, EnablerRegistry, RichDecodeOutcome, ENABLER_RICH_RECORD_KEY,
};
pub use reason_codes::{classify, ReasonCode, ReasonFamily};
pub use rule_pack::{
    discover_context_for_drawing, discover_context_for_drawing_bounded, normalize_unit_name,
    save_or_merge_context_toml, unit_conversion_for, unit_conversion_from_insunits,
    ComplianceRule, CountingRule, ProjectContext, RoomClosureRules, RulePack, RulePackMeta,
    ScheduleSchemaRule, SemanticLayerRule, SymbolTakeoffRules, TakeoffRules, UnitConversion,
    CONFIDENCE_CONTEXT_VERIFIED, CONTEXT_FILE_NAME,
};
