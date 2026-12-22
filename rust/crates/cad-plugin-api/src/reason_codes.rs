//! Closed vocabulary for `degraded_hints[].reason_code`.
//!
//! Every raw `degraded_reasons` string maps to exactly one [`ReasonCode`] through
//! [`classify`]; the raw strings themselves are never rewritten. Each code carries a
//! [`ReasonFamily`] and a static English [`ReasonCode::message`].
//!
//! The registry is append-only:
//! * a code is never removed, renamed or reused;
//! * a new code is only ever appended at the end of [`ALL`]; doing so increments
//!   [`REASON_CODES_VERSION`] and adds a new `FROZEN_V{n}` snapshot, while [`FROZEN_V1`]
//!   never changes;
//! * codes match `^[a-z0-9][a-z0-9_]{1,63}$` and never embed parameters such as counts,
//!   paths, layer names, coordinate system identifiers or frame indices;
//! * messages are static English sentences without paths, drawing content or runtime values.
//!
//! The last four codes of version 1 are reserved: `output_too_large`,
//! `max_files_truncated`, `project_graph_limit_reached` and the fallback `unclassified`.

/// Vocabulary version; incremented whenever codes are appended.
pub const REASON_CODES_VERSION: u32 = 4;

/// Coarse grouping of reason codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReasonFamily {
    Parse,
    Budget,
    Unsupported,
    Font,
    Xref,
    Pagination,
    Other,
    ScaleUnits,
    IdentityCache,
    Topology,
    Semantic,
    Geo,
}

impl ReasonFamily {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Budget => "budget",
            Self::Unsupported => "unsupported",
            Self::Font => "font",
            Self::Xref => "xref",
            Self::Pagination => "pagination",
            Self::Other => "other",
            Self::ScaleUnits => "scale_units",
            Self::IdentityCache => "identity_cache",
            Self::Topology => "topology",
            Self::Semantic => "semantic",
            Self::Geo => "geo",
        }
    }
}

/// One table row per code keeps the enum, the string, the family, the message and
/// [`ALL`] in the same order by construction.
macro_rules! reason_codes {
    ($($variant:ident => $code:literal, $family:ident, $message:literal;)+) => {
        /// Registry entry for one degradation cause. Variant order is the frozen order.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum ReasonCode {
            $($variant,)+
        }

        impl ReasonCode {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $code,)+
                }
            }

            pub const fn family(self) -> ReasonFamily {
                match self {
                    $(Self::$variant => ReasonFamily::$family,)+
                }
            }

            pub const fn message(self) -> &'static str {
                match self {
                    $(Self::$variant => $message,)+
                }
            }
        }

        /// Every code in registry order.
        pub const ALL: &[ReasonCode] = &[$(ReasonCode::$variant,)+];
    };
}

reason_codes! {
    SplineNonfinite => "spline_nonfinite", Parse,
        "A spline produced non-finite values; its geometry was skipped or approximated.";
    SplinePointBudget => "spline_point_budget", Budget,
        "A spline exceeded the sampling point budget; its geometry is incomplete or approximated.";
    SplineWorkBudget => "spline_work_budget", Budget,
        "A spline exceeded the evaluation work budget; its geometry is incomplete or approximated.";
    SplineDepthBudget => "spline_depth_budget", Budget,
        "A spline exceeded the subdivision depth budget; its geometry is approximated.";
    MissingSplineControls => "missing_spline_controls", Parse,
        "A spline has no usable control or fit points; its geometry was skipped.";
    SplineDegreeExceedsLimit => "spline_degree_exceeds_limit", Unsupported,
        "A spline degree exceeds the supported maximum; its geometry was skipped.";
    SplineInvalidKnots => "spline_invalid_knots", Parse,
        "A spline has an invalid knot vector; its geometry was skipped or approximated.";
    SplineInvalidWeights => "spline_invalid_weights", Parse,
        "A spline has invalid weights; its geometry was skipped or approximated.";
    SplineInvalidFit => "spline_invalid_fit", Parse,
        "A spline has invalid fit data; its geometry was skipped or approximated.";
    SplineCustomParameterization => "spline_custom_parameterization", Unsupported,
        "A spline uses an unsupported custom parameterization; its geometry was approximated.";
    SplineMetricWorldFallback => "spline_metric_world_fallback", Other,
        "Spline measurement fell back to world-space sampling; lengths and areas are approximate.";
    GridTablesSegmentBudgetExhausted => "grid_tables_segment_budget_exhausted", Budget,
        "Grid table detection stopped at its segment budget; some tables may be missing.";
    ThreeDSolidDominant => "3d_solid_dominant", Unsupported,
        "Three-dimensional solids dominate the drawing; the plan view may be incomplete.";
    Ole2frameUnrendered => "ole2frame_unrendered", Unsupported,
        "Embedded OLE objects were not rendered.";
    TianzhengSuspected => "tianzheng_suspected", Unsupported,
        "The drawing appears to rely on Tianzheng custom objects, which may be incompletely decoded.";
    UnknownEntities => "unknown_entities", Unsupported,
        "The drawing contains unsupported entity types; they were skipped.";
    UnextractedProxyEntities => "unextracted_proxy_entities", Unsupported,
        "Proxy entities without extractable graphics were skipped.";
    ProxyClassBannersFiltered => "proxy_class_banners_filtered", Unsupported,
        "Proxy class banner texts were removed from the extracted texts.";
    AcisSab3dsolidUnexploded => "acis_sab_3dsolid_unexploded", Unsupported,
        "Binary ACIS solids could not be exploded; their geometry is missing.";
    InvalidCoordinates => "invalid_coordinates", Parse,
        "Entities with invalid coordinates were skipped.";
    BlockDepthTruncated => "block_depth_truncated", Budget,
        "Block nesting exceeded the maximum depth; deeper content was skipped.";
    MinsertCellsTruncated => "minsert_cells_truncated", Budget,
        "Array insert cells exceeded the expansion limit; the remaining cells were skipped.";
    TableNonFiniteBbox => "table_non_finite_bbox", Parse,
        "Some tables have non-finite bounds and were skipped.";
    BlockCycleRefs => "block_cycle_refs", Parse,
        "Cyclic block references were found; the cycles were not expanded.";
    MissingShxFonts => "missing_shx_fonts", Font,
        "Referenced SHX fonts are missing; see missing_shx_fonts and supply licensed copies via --shx-dir or CADPEEK_SHX_DIR.";
    TitleblockPslgBudgetCapped => "titleblock_pslg_budget_capped", Budget,
        "Title block analysis reached its geometry budget; some cells may be missing.";
    DwgSkippedUnknownObjects => "dwg_skipped_unknown_objects", Parse,
        "The DWG reader skipped unknown or damaged records; some content may be missing.";
    XrefBlockedBySandbox => "xref_blocked_by_sandbox", Xref,
        "Some external references were blocked by the sandbox policy; their geometry is missing.";
    MinsertGridClamped => "minsert_grid_clamped", Budget,
        "An array insert grid was clamped to the supported size; some cells are missing.";
    FramesTruncated => "frames_truncated", Pagination,
        "More frames were detected than can be returned; the frame list is truncated.";
    SubViewsTruncated => "sub_views_truncated", Pagination,
        "More sub-views were detected than can be returned; the sub-view list is truncated.";
    SubViewsGeomBudgetCapped => "sub_views_geom_budget_capped", Budget,
        "Sub-view detection reached its geometry budget; some sub-views may be missing.";
    SkippedUnreadableDirs => "skipped_unreadable_dirs", Other,
        "Some directories could not be read and were skipped.";
    FrameDetectionFailed => "frame_detection_failed", Other,
        "Frame detection failed for some drawings.";
    SearchFailedFiles => "search_failed_files", Other,
        "Some files could not be searched.";
    MissingXrefs => "missing_xrefs", Xref,
        "Some external references could not be resolved; their geometry is missing.";
    SceneEntityLimitTruncated => "scene_entity_limit_truncated", Budget,
        "The scene reached the expanded entity limit; the remaining entities were skipped.";
    InvalidPlotPaperUnits => "invalid_plot_paper_units", ScaleUnits,
        "Plot settings declare invalid paper units; the paper scale is unavailable.";
    MlineProjectionIncomplete => "mline_projection_incomplete", Unsupported,
        "Some multiline entities could not be fully projected; their geometry is incomplete.";
    AcisProjectionIncomplete => "acis_projection_incomplete", Unsupported,
        "Some solid, region, surface or body entities could not be fully projected.";
    ResourceLimitExceeded => "resource_limit_exceeded", Budget,
        "A memory or size safety limit was reached; the result is incomplete.";
    Cancelled => "cancelled", Other,
        "The request was cancelled before the computation finished.";
    LoopViewUnavailable => "loop_view_unavailable", IdentityCache,
        "Closed-loop results are unavailable for this view.";
    LoopNodingBudgetExceeded => "loop_noding_budget_exceeded", Budget,
        "Loop noding exceeded its budget; closed loops and areas are incomplete.";
    LoopCycleStepLimitReached => "loop_cycle_step_limit_reached", Budget,
        "Loop tracing reached its step limit; some closed loops may be missing.";
    ConicOverlayPointBudget => "conic_overlay_point_budget", Budget,
        "Curved boundary sampling reached its point budget; some curved regions are approximate.";
    LayerConicOverlayPointBudget => "layer_conic_overlay_point_budget", Budget,
        "Per-layer curved boundary sampling reached its point budget; some layer areas are omitted.";
    NonPlanViewport => "non_plan_viewport", Unsupported,
        "A viewport does not show a plan view; its model area is unavailable.";
    PerspectiveViewport => "perspective_viewport", Unsupported,
        "A viewport uses a perspective projection; its model area is unavailable.";
    ViewportModelClipUnavailable => "viewport_model_clip_unavailable", Topology,
        "A viewport boundary could not be mapped to model space; its model area is unavailable.";
    ViewportModelLoopsIncomplete => "viewport_model_loops_incomplete", Topology,
        "Model loops behind some viewports are incomplete; viewport areas are partial.";
    VirtualRoomsWallLayerFilterApplied => "virtual_rooms_wall_layer_filter_applied", Semantic,
        "Room detection used only wall-layer segments; other segments were ignored.";
    VirtualRoomsSegmentCapApplied => "virtual_rooms_segment_cap_applied", Budget,
        "Room detection kept only the longest segments; the rest were ignored.";
    VirtualRoomsDoorOpeningsTruncated => "virtual_rooms_door_openings_truncated", Pagination,
        "More door openings were found than can be returned; the list is truncated.";
    VirtualRoomsColumnFacesAborted => "virtual_rooms_column_faces_aborted", Topology,
        "Column face extraction for room detection was aborted; column islands may be missing.";
    VirtualRoomsIslandFacesAborted => "virtual_rooms_island_faces_aborted", Topology,
        "Island face extraction for room detection was aborted; some islands may be missing.";
    VirtualRoomsFaceExtractionAborted => "virtual_rooms_face_extraction_aborted", Topology,
        "Room face extraction was aborted; some rooms may be missing.";
    AxisLinesInferredFromBubbles => "axis_lines_inferred_from_bubbles", Semantic,
        "Grid axis lines were inferred from axis bubbles rather than drawn lines.";
    WithAxesUnavailable => "with_axes_unavailable", Semantic,
        "Grid axis enrichment is unavailable for this request.";
    WithAxesLayoutUnavailable => "with_axes_layout_unavailable", Semantic,
        "Grid axis enrichment is unavailable for some layouts.";
    ProjectGraphFailedFiles => "project_graph_failed_files", Parse,
        "Some project drawings could not be loaded into the project graph.";
    UnitlessOrUnknownInsunits => "unitless_or_unknown_insunits", ScaleUnits,
        "The drawing declares no or unknown insertion units; physical sizes are unavailable.";
    PmiHarvestedFromOtherLayout => "pmi_harvested_from_other_layout", Semantic,
        "Manufacturing annotations were collected from another layout.";
    CtbUnreadable => "ctb_unreadable", Other,
        "The plot style table could not be read; default colors were used.";
    FontUnavailable => "font_unavailable", Font,
        "The requested font could not be loaded; a fallback font was used.";
    SvgUnsupportedEntities => "svg_unsupported_entities", Unsupported,
        "Some entity kinds are not supported in SVG output and were omitted.";
    PdfLayersUnavailable => "pdf_layers_unavailable", Other,
        "PDF layers could not be written; the output has no optional content groups.";
    DatumTransformUnavailable => "datum_transform_unavailable", Geo,
        "No datum transformation is available; coordinates were used without a datum shift.";
    EpsgInferredFromDegBboxHeuristic => "epsg_inferred_from_deg_bbox_heuristic", Geo,
        "The coordinate reference system was inferred from degree-like extents.";
    GeojsonFeatureLimitReached => "geojson_feature_limit_reached", Budget,
        "GeoJSON output reached its feature limit; the remaining features were dropped.";
    GeojsonSegmentsTruncated => "geojson_segments_truncated", Budget,
        "Some GeoJSON features were truncated to the segment limit.";
    TileZoomGridBudgetCapped => "tile_zoom_grid_budget_capped", Budget,
        "The tile zoom range was reduced to fit the tile grid budget.";
    TileMaxTilesCapped => "tile_max_tiles_capped", Budget,
        "Tile generation stopped at the maximum tile count.";
    FrameJpgExportFailed => "frame_jpg_export_failed", Other,
        "A frame image could not be exported.";
    CurveGeometryUnresolved => "curve_geometry_unresolved", Topology,
        "Some curve geometry could not be resolved; the comparison may be incomplete.";
    OverlayAlignmentFailed => "overlay_alignment_failed", Semantic,
        "The overlay drawing could not be aligned with this drawing.";
    DwgVersionUpgrade => "dwg_version_upgrade", Other,
        "The DWG output was written in a newer format version.";
    DwgOmittedCustomRecords => "dwg_omitted_custom_records", Unsupported,
        "Custom records that the DWG writer does not support were omitted.";
    DxfProxyFormatSubstitutions => "dxf_proxy_format_substitutions", Unsupported,
        "Some proxy records were substituted when writing DXF.";
    DxfVersionUpgrade => "dxf_version_upgrade", Other,
        "The DXF output was written in a newer format version.";
    DxfOmittedCustomRecords => "dxf_omitted_custom_records", Unsupported,
        "Custom records that the DXF writer does not support were omitted.";
    DwgWriteDiagnostics => "dwg_write_diagnostics", Other,
        "The DWG writer reported diagnostics for the output.";
    WritebackXrefResolutionChanged => "writeback_xref_resolution_changed", Xref,
        "External reference resolution differs in the written drawing.";
    WritebackMetadataChanged => "writeback_metadata_changed", Other,
        "Drawing metadata differs after write-back.";
    EmptyDrawing => "empty_drawing", Other,
        "The drawing has no geometry to match against.";
    HypothesisCapReached => "hypothesis_cap_reached", Budget,
        "Symbol matching reached its candidate limit; some matches may be missing.";
    CanonicalInvalidClipParent => "canonical_invalid_clip_parent", Topology,
        "Some nested clip boundaries reference an invalid parent; that nesting was ignored.";
    CanonicalUnresolvedClip => "canonical_unresolved_clip", Topology,
        "Some entities reference an unresolved clip boundary; they were left unclipped.";
    OutputTooLarge => "output_too_large", Budget,
        "The result exceeds the output size limit; narrow the request.";
    MaxFilesTruncated => "max_files_truncated", Pagination,
        "The file count limit was reached; the remaining files were not processed.";
    ProjectGraphLimitReached => "project_graph_limit_reached", Budget,
        "The project graph reached its file or depth limit; the remaining drawings were skipped.";
    Unclassified => "unclassified", Other,
        "The degradation reason is not in the reason code registry.";
    XrefCycleTruncated => "xref_cycle_truncated", Xref,
        "Circular external reference chains were cut; nested content is incomplete.";
    RasterOnlyPdf => "raster_only_pdf", Unsupported,
        "Scanned raster PDF with no vector geometry or text; invoke a VLM vision model to read the drawing and scale.";
    PdfStrokedTextNoTextLayer => "pdf_stroked_text_no_text_layer", Font,
        "PDF text is outlined as vector strokes with no text layer; render a preview and invoke a VLM vision model.";
    PdfUncalibratedScale => "pdf_uncalibrated_scale", ScaleUnits,
        "No scale bar or printed scale found in PDF text; render the title block and invoke a VLM vision model.";
    PdfNtsAbstained => "pdf_nts_abstained", ScaleUnits,
        "PDF is marked not to scale so physical sizes were withheld; verify with a VLM vision model or scaled sheet.";
    PdfPagesTruncated => "pdf_pages_truncated", Budget,
        "PDF exceeded the page or total entity budget so remaining pages were skipped.";
    PdfEntitiesTruncated => "pdf_entities_truncated", Budget,
        "PDF exceeded the vector entity budget so remaining entities were skipped.";
    MissingFontGlyphs => "missing_font_glyphs", Font,
        "Some characters are not covered by the selected font and may render as boxes; install a covering font or pass --font.";
}

/// Version 1 snapshot of [`ALL`], written out separately so that a rename or reorder of
/// the table fails the registry tests instead of silently changing the vocabulary.
pub const FROZEN_V1: &[&str] = &[
    "spline_nonfinite",
    "spline_point_budget",
    "spline_work_budget",
    "spline_depth_budget",
    "missing_spline_controls",
    "spline_degree_exceeds_limit",
    "spline_invalid_knots",
    "spline_invalid_weights",
    "spline_invalid_fit",
    "spline_custom_parameterization",
    "spline_metric_world_fallback",
    "grid_tables_segment_budget_exhausted",
    "3d_solid_dominant",
    "ole2frame_unrendered",
    "tianzheng_suspected",
    "unknown_entities",
    "unextracted_proxy_entities",
    "proxy_class_banners_filtered",
    "acis_sab_3dsolid_unexploded",
    "invalid_coordinates",
    "block_depth_truncated",
    "minsert_cells_truncated",
    "table_non_finite_bbox",
    "block_cycle_refs",
    "missing_shx_fonts",
    "titleblock_pslg_budget_capped",
    "dwg_skipped_unknown_objects",
    "xref_blocked_by_sandbox",
    "minsert_grid_clamped",
    "frames_truncated",
    "sub_views_truncated",
    "sub_views_geom_budget_capped",
    "skipped_unreadable_dirs",
    "frame_detection_failed",
    "search_failed_files",
    "missing_xrefs",
    "scene_entity_limit_truncated",
    "invalid_plot_paper_units",
    "mline_projection_incomplete",
    "acis_projection_incomplete",
    "resource_limit_exceeded",
    "cancelled",
    "loop_view_unavailable",
    "loop_noding_budget_exceeded",
    "loop_cycle_step_limit_reached",
    "conic_overlay_point_budget",
    "layer_conic_overlay_point_budget",
    "non_plan_viewport",
    "perspective_viewport",
    "viewport_model_clip_unavailable",
    "viewport_model_loops_incomplete",
    "virtual_rooms_wall_layer_filter_applied",
    "virtual_rooms_segment_cap_applied",
    "virtual_rooms_door_openings_truncated",
    "virtual_rooms_column_faces_aborted",
    "virtual_rooms_island_faces_aborted",
    "virtual_rooms_face_extraction_aborted",
    "axis_lines_inferred_from_bubbles",
    "with_axes_unavailable",
    "with_axes_layout_unavailable",
    "project_graph_failed_files",
    "unitless_or_unknown_insunits",
    "pmi_harvested_from_other_layout",
    "ctb_unreadable",
    "font_unavailable",
    "svg_unsupported_entities",
    "pdf_layers_unavailable",
    "datum_transform_unavailable",
    "epsg_inferred_from_deg_bbox_heuristic",
    "geojson_feature_limit_reached",
    "geojson_segments_truncated",
    "tile_zoom_grid_budget_capped",
    "tile_max_tiles_capped",
    "frame_jpg_export_failed",
    "curve_geometry_unresolved",
    "overlay_alignment_failed",
    "dwg_version_upgrade",
    "dwg_omitted_custom_records",
    "dxf_proxy_format_substitutions",
    "dxf_version_upgrade",
    "dxf_omitted_custom_records",
    "dwg_write_diagnostics",
    "writeback_xref_resolution_changed",
    "writeback_metadata_changed",
    "empty_drawing",
    "hypothesis_cap_reached",
    "canonical_invalid_clip_parent",
    "canonical_unresolved_clip",
    "output_too_large",
    "max_files_truncated",
    "project_graph_limit_reached",
    "unclassified",
];

/// Version 2 snapshot: version one plus `xref_cycle_truncated` appended at the end.
pub const FROZEN_V2: &[&str] = &[
    "spline_nonfinite",
    "spline_point_budget",
    "spline_work_budget",
    "spline_depth_budget",
    "missing_spline_controls",
    "spline_degree_exceeds_limit",
    "spline_invalid_knots",
    "spline_invalid_weights",
    "spline_invalid_fit",
    "spline_custom_parameterization",
    "spline_metric_world_fallback",
    "grid_tables_segment_budget_exhausted",
    "3d_solid_dominant",
    "ole2frame_unrendered",
    "tianzheng_suspected",
    "unknown_entities",
    "unextracted_proxy_entities",
    "proxy_class_banners_filtered",
    "acis_sab_3dsolid_unexploded",
    "invalid_coordinates",
    "block_depth_truncated",
    "minsert_cells_truncated",
    "table_non_finite_bbox",
    "block_cycle_refs",
    "missing_shx_fonts",
    "titleblock_pslg_budget_capped",
    "dwg_skipped_unknown_objects",
    "xref_blocked_by_sandbox",
    "minsert_grid_clamped",
    "frames_truncated",
    "sub_views_truncated",
    "sub_views_geom_budget_capped",
    "skipped_unreadable_dirs",
    "frame_detection_failed",
    "search_failed_files",
    "missing_xrefs",
    "scene_entity_limit_truncated",
    "invalid_plot_paper_units",
    "mline_projection_incomplete",
    "acis_projection_incomplete",
    "resource_limit_exceeded",
    "cancelled",
    "loop_view_unavailable",
    "loop_noding_budget_exceeded",
    "loop_cycle_step_limit_reached",
    "conic_overlay_point_budget",
    "layer_conic_overlay_point_budget",
    "non_plan_viewport",
    "perspective_viewport",
    "viewport_model_clip_unavailable",
    "viewport_model_loops_incomplete",
    "virtual_rooms_wall_layer_filter_applied",
    "virtual_rooms_segment_cap_applied",
    "virtual_rooms_door_openings_truncated",
    "virtual_rooms_column_faces_aborted",
    "virtual_rooms_island_faces_aborted",
    "virtual_rooms_face_extraction_aborted",
    "axis_lines_inferred_from_bubbles",
    "with_axes_unavailable",
    "with_axes_layout_unavailable",
    "project_graph_failed_files",
    "unitless_or_unknown_insunits",
    "pmi_harvested_from_other_layout",
    "ctb_unreadable",
    "font_unavailable",
    "svg_unsupported_entities",
    "pdf_layers_unavailable",
    "datum_transform_unavailable",
    "epsg_inferred_from_deg_bbox_heuristic",
    "geojson_feature_limit_reached",
    "geojson_segments_truncated",
    "tile_zoom_grid_budget_capped",
    "tile_max_tiles_capped",
    "frame_jpg_export_failed",
    "curve_geometry_unresolved",
    "overlay_alignment_failed",
    "dwg_version_upgrade",
    "dwg_omitted_custom_records",
    "dxf_proxy_format_substitutions",
    "dxf_version_upgrade",
    "dxf_omitted_custom_records",
    "dwg_write_diagnostics",
    "writeback_xref_resolution_changed",
    "writeback_metadata_changed",
    "empty_drawing",
    "hypothesis_cap_reached",
    "canonical_invalid_clip_parent",
    "canonical_unresolved_clip",
    "output_too_large",
    "max_files_truncated",
    "project_graph_limit_reached",
    "unclassified",
    "xref_cycle_truncated",
];

/// Version 3 snapshot: version two plus vector PDF ingestion and VLM escalation codes appended at the end.
pub const FROZEN_V3: &[&str] = &[
    "spline_nonfinite",
    "spline_point_budget",
    "spline_work_budget",
    "spline_depth_budget",
    "missing_spline_controls",
    "spline_degree_exceeds_limit",
    "spline_invalid_knots",
    "spline_invalid_weights",
    "spline_invalid_fit",
    "spline_custom_parameterization",
    "spline_metric_world_fallback",
    "grid_tables_segment_budget_exhausted",
    "3d_solid_dominant",
    "ole2frame_unrendered",
    "tianzheng_suspected",
    "unknown_entities",
    "unextracted_proxy_entities",
    "proxy_class_banners_filtered",
    "acis_sab_3dsolid_unexploded",
    "invalid_coordinates",
    "block_depth_truncated",
    "minsert_cells_truncated",
    "table_non_finite_bbox",
    "block_cycle_refs",
    "missing_shx_fonts",
    "titleblock_pslg_budget_capped",
    "dwg_skipped_unknown_objects",
    "xref_blocked_by_sandbox",
    "minsert_grid_clamped",
    "frames_truncated",
    "sub_views_truncated",
    "sub_views_geom_budget_capped",
    "skipped_unreadable_dirs",
    "frame_detection_failed",
    "search_failed_files",
    "missing_xrefs",
    "scene_entity_limit_truncated",
    "invalid_plot_paper_units",
    "mline_projection_incomplete",
    "acis_projection_incomplete",
    "resource_limit_exceeded",
    "cancelled",
    "loop_view_unavailable",
    "loop_noding_budget_exceeded",
    "loop_cycle_step_limit_reached",
    "conic_overlay_point_budget",
    "layer_conic_overlay_point_budget",
    "non_plan_viewport",
    "perspective_viewport",
    "viewport_model_clip_unavailable",
    "viewport_model_loops_incomplete",
    "virtual_rooms_wall_layer_filter_applied",
    "virtual_rooms_segment_cap_applied",
    "virtual_rooms_door_openings_truncated",
    "virtual_rooms_column_faces_aborted",
    "virtual_rooms_island_faces_aborted",
    "virtual_rooms_face_extraction_aborted",
    "axis_lines_inferred_from_bubbles",
    "with_axes_unavailable",
    "with_axes_layout_unavailable",
    "project_graph_failed_files",
    "unitless_or_unknown_insunits",
    "pmi_harvested_from_other_layout",
    "ctb_unreadable",
    "font_unavailable",
    "svg_unsupported_entities",
    "pdf_layers_unavailable",
    "datum_transform_unavailable",
    "epsg_inferred_from_deg_bbox_heuristic",
    "geojson_feature_limit_reached",
    "geojson_segments_truncated",
    "tile_zoom_grid_budget_capped",
    "tile_max_tiles_capped",
    "frame_jpg_export_failed",
    "curve_geometry_unresolved",
    "overlay_alignment_failed",
    "dwg_version_upgrade",
    "dwg_omitted_custom_records",
    "dxf_proxy_format_substitutions",
    "dxf_version_upgrade",
    "dxf_omitted_custom_records",
    "dwg_write_diagnostics",
    "writeback_xref_resolution_changed",
    "writeback_metadata_changed",
    "empty_drawing",
    "hypothesis_cap_reached",
    "canonical_invalid_clip_parent",
    "canonical_unresolved_clip",
    "output_too_large",
    "max_files_truncated",
    "project_graph_limit_reached",
    "unclassified",
    "xref_cycle_truncated",
    "raster_only_pdf",
    "pdf_stroked_text_no_text_layer",
    "pdf_uncalibrated_scale",
    "pdf_nts_abstained",
    "pdf_pages_truncated",
    "pdf_entities_truncated",
];

pub const FROZEN_V4: &[&str] = &[
    "spline_nonfinite",
    "spline_point_budget",
    "spline_work_budget",
    "spline_depth_budget",
    "missing_spline_controls",
    "spline_degree_exceeds_limit",
    "spline_invalid_knots",
    "spline_invalid_weights",
    "spline_invalid_fit",
    "spline_custom_parameterization",
    "spline_metric_world_fallback",
    "grid_tables_segment_budget_exhausted",
    "3d_solid_dominant",
    "ole2frame_unrendered",
    "tianzheng_suspected",
    "unknown_entities",
    "unextracted_proxy_entities",
    "proxy_class_banners_filtered",
    "acis_sab_3dsolid_unexploded",
    "invalid_coordinates",
    "block_depth_truncated",
    "minsert_cells_truncated",
    "table_non_finite_bbox",
    "block_cycle_refs",
    "missing_shx_fonts",
    "titleblock_pslg_budget_capped",
    "dwg_skipped_unknown_objects",
    "xref_blocked_by_sandbox",
    "minsert_grid_clamped",
    "frames_truncated",
    "sub_views_truncated",
    "sub_views_geom_budget_capped",
    "skipped_unreadable_dirs",
    "frame_detection_failed",
    "search_failed_files",
    "missing_xrefs",
    "scene_entity_limit_truncated",
    "invalid_plot_paper_units",
    "mline_projection_incomplete",
    "acis_projection_incomplete",
    "resource_limit_exceeded",
    "cancelled",
    "loop_view_unavailable",
    "loop_noding_budget_exceeded",
    "loop_cycle_step_limit_reached",
    "conic_overlay_point_budget",
    "layer_conic_overlay_point_budget",
    "non_plan_viewport",
    "perspective_viewport",
    "viewport_model_clip_unavailable",
    "viewport_model_loops_incomplete",
    "virtual_rooms_wall_layer_filter_applied",
    "virtual_rooms_segment_cap_applied",
    "virtual_rooms_door_openings_truncated",
    "virtual_rooms_column_faces_aborted",
    "virtual_rooms_island_faces_aborted",
    "virtual_rooms_face_extraction_aborted",
    "axis_lines_inferred_from_bubbles",
    "with_axes_unavailable",
    "with_axes_layout_unavailable",
    "project_graph_failed_files",
    "unitless_or_unknown_insunits",
    "pmi_harvested_from_other_layout",
    "ctb_unreadable",
    "font_unavailable",
    "svg_unsupported_entities",
    "pdf_layers_unavailable",
    "datum_transform_unavailable",
    "epsg_inferred_from_deg_bbox_heuristic",
    "geojson_feature_limit_reached",
    "geojson_segments_truncated",
    "tile_zoom_grid_budget_capped",
    "tile_max_tiles_capped",
    "frame_jpg_export_failed",
    "curve_geometry_unresolved",
    "overlay_alignment_failed",
    "dwg_version_upgrade",
    "dwg_omitted_custom_records",
    "dxf_proxy_format_substitutions",
    "dxf_version_upgrade",
    "dxf_omitted_custom_records",
    "dwg_write_diagnostics",
    "writeback_xref_resolution_changed",
    "writeback_metadata_changed",
    "empty_drawing",
    "hypothesis_cap_reached",
    "canonical_invalid_clip_parent",
    "canonical_unresolved_clip",
    "output_too_large",
    "max_files_truncated",
    "project_graph_limit_reached",
    "unclassified",
    "xref_cycle_truncated",
    "raster_only_pdf",
    "pdf_stroked_text_no_text_layer",
    "pdf_uncalibrated_scale",
    "pdf_nts_abstained",
    "pdf_pages_truncated",
    "pdf_entities_truncated",
    "missing_font_glyphs",
];

/// Map a raw `degraded_reasons` entry to its code. Irregular families are matched
/// explicitly; everything else uses the stem before the first `(`, `:`, `=` or
/// whitespace. Unknown input yields [`ReasonCode::Unclassified`].
pub fn classify(raw: &str) -> ReasonCode {
    let t = raw.trim();
    if t.starts_with("ResourceLimitExceeded") {
        return ReasonCode::ResourceLimitExceeded;
    }
    if t.starts_with("Cancelled:") || t == "cancelled" {
        return ReasonCode::Cancelled;
    }
    if t.starts_with("datum_transform_unavailable") {
        return ReasonCode::DatumTransformUnavailable;
    }
    if is_frame_jpg_export_failure(t) {
        return ReasonCode::FrameJpgExportFailed;
    }
    let stem = t
        .split(|c: char| matches!(c, '(' | ':' | '=') || c.is_whitespace())
        .next()
        .unwrap_or_default();
    if stem == "segment_budget_exhausted" {
        return ReasonCode::GridTablesSegmentBudgetExhausted;
    }
    from_str(stem).unwrap_or(ReasonCode::Unclassified)
}

/// `frame_<index>_jpg_export_failed...`: the frame index is part of the raw identifier.
fn is_frame_jpg_export_failure(t: &str) -> bool {
    t.strip_prefix("frame_").is_some_and(|rest| {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with("_jpg_export_failed")
    })
}

/// Look up a code by its exact string.
pub fn from_str(code: &str) -> Option<ReasonCode> {
    ALL.iter().copied().find(|c| c.as_str() == code)
}
