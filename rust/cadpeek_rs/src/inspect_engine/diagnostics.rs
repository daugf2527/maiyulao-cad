use acadrust::EntityType;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use super::context::{DocViewContext, ExtractionAccum};
use super::count_block_limits;
use crate::advanced_tables;
use crate::dimensions_scale::{
    append_doc_degraded_reasons, compute_calibrated_scale_from_dims,
    detect_unit_mismatch_from_texts, resolve_area_m2_calibration, CalibratedScale,
    DegradedReasonKind, DesignNoteBlock, DynamicFieldItem, GridTableItem, OtherLayoutHint,
    PaperLayoutSummary, UnitMismatchWarning,
};
use crate::doc_loader::{entity_is_visible, ProbeInfo};
use crate::fidelity_ext;
use crate::geometry_core::{LayoutSummary, TextItem};
use crate::text_decode::collect_dynamic_fields_rs;

/// Result of 3D-solid dominance evaluation (including PaperSpace VIEWPORT `*Model_Space` scan).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Solid3DDominance {
    pub solid_3d_count: usize,
    pub denom_3d: usize,
    pub dominant: bool,
    pub reason: Option<String>,
}

/// Pure threshold check shared between full `inspect` and doc-only Web fast open.
pub(crate) fn solid_3d_dominance_from_counts(
    solid_3d_count: usize,
    denom_3d: usize,
    texts_len: usize,
) -> Solid3DDominance {
    let denom_3d = denom_3d.max(1);
    let dominant = solid_3d_count >= 5
        && (solid_3d_count * 2 >= denom_3d || (solid_3d_count >= 20 && texts_len < 15));
    let reason = dominant.then(|| format!("3d_solid_dominant({solid_3d_count}/{denom_3d})"));
    Solid3DDominance {
        solid_3d_count,
        denom_3d,
        dominant,
        reason,
    }
}

/// Evaluate whether 3D solids dominate the drawing (optionally scanning `*Model_Space` when the
/// active layout is PaperSpace with at least one `VIEWPORT`).
pub(crate) fn compute_3d_solid_dominance(
    ctx: &DocViewContext<'_>,
    raw_layout: &str,
    visible_entities: usize,
    dedup_texts_len: usize,
    entity_types: &BTreeMap<String, usize>,
    has_3d: &mut BTreeMap<String, usize>,
) -> Solid3DDominance {
    let mut solid_3d_count: usize = *has_3d.get("3DSOLID").unwrap_or(&0)
        + *has_3d.get("SURFACE").unwrap_or(&0)
        + *has_3d.get("MESH").unwrap_or(&0)
        + *has_3d.get("POLYFACE").unwrap_or(&0)
        + *has_3d.get("POLYFACE_MESH").unwrap_or(&0)
        + *has_3d.get("POLYGONMESH").unwrap_or(&0);
    let mut denom_3d = visible_entities.max(1);

    if !raw_layout.eq_ignore_ascii_case("Model")
        && entity_types.get("VIEWPORT").copied().unwrap_or(0) > 0
    {
        if let Some(mbr) = ctx.doc.block_records.get("*Model_Space") {
            let mut m_vis = 0usize;
            let mut m_3d = 0usize;
            for &mh in &mbr.entity_handles {
                if let Some(me) = ctx.doc.get_entity(mh) {
                    if !entity_is_visible(me, &ctx.layer_states) {
                        continue;
                    }
                    m_vis += 1;
                    let k3d = match me {
                        EntityType::Solid3D(_) => Some("3DSOLID"),
                        EntityType::Surface(_) => Some("SURFACE"),
                        EntityType::Mesh(_) => Some("MESH"),
                        EntityType::PolyfaceMesh(_) => Some("POLYFACE"),
                        EntityType::PolygonMesh(_) => Some("POLYGONMESH"),
                        _ => None,
                    };
                    if let Some(k) = k3d {
                        m_3d += 1;
                        *has_3d.entry(k.to_string()).or_insert(0) += 1;
                    }
                }
            }
            if m_3d > solid_3d_count {
                solid_3d_count = m_3d;
                denom_3d = m_vis.max(1);
            }
        }
    }

    solid_3d_dominance_from_counts(solid_3d_count, denom_3d, dedup_texts_len)
}

/// The CLI prefers an exact DXF name over a decoded alias. A display name can
/// point at a different sheet, including Model, even when it looks unambiguous.
///
/// The hint is printed inside double quotes with no escaping, so a name is only
/// shown literally when it means the same inside `"..."` in a POSIX shell,
/// PowerShell and cmd.exe. Anything else gets the same placeholder as budget
/// recovery (`cad_json_projection::inspect_recovery_layout_arg`).
///
/// The policies differ on purpose. Budget recovery only repeats an explicit
/// `--layout` (it emits nothing for auto selection), so the user's own command
/// already holds a name that reaches the sheet and a conservative allowlist costs
/// little. This hint
/// names tabs the user has not typed, and exists to reach a raw tab whose name
/// differs from its decoded alias. Those raw names carry DXF `%%nnn` / `%%d`
/// control codes, so `%%` pairs and other characters that are literal inside
/// `"..."` (`#`, `&`, `+`, CJK, ...) must stay literal: the same raw `Tab%%065` is
/// a placeholder there and literal here. Sharing one helper means choosing one of
/// the two policies.
///
/// `%%` is literal in POSIX shells and PowerShell, but not always in cmd.exe. An
/// interactive cmd.exe prompt still expands `%NAME%` when the text between two `%`
/// signs names a set variable, so a raw `%%OS%%` reaches the CLI as `%Windows_NT%`;
/// a batch file collapses every `%%` to `%`. The hint targets an interactive prompt
/// and keeps `%%` pairs anyway: DXF control codes put digits or one letter after
/// `%%`, which practically never spell a set variable, and hiding every raw name
/// with `%%` would defeat the hint.
///
/// Returns the hint and whether it spells `raw` out. When it does not (a selector
/// or a placeholder), the caller exposes the exact name as `raw_name`.
fn other_layout_hint(raw: &str) -> (String, bool) {
    if raw.is_empty() || raw.eq_ignore_ascii_case("auto") || raw.eq_ignore_ascii_case("all") {
        // These are selectors. Only enumeration can reach the literal tab.
        return ("Re-run with --layout all".to_owned(), false);
    }
    let separator = if raw.starts_with('-') { "=" } else { " " };
    if needs_manual_quoting(raw) {
        let hint = format!("Re-run with --layout{separator}\"REPLACE WITH EXACT LAYOUT NAME\"");
        return (hint, false);
    }
    (format!("Re-run with --layout{separator}\"{raw}\""), true)
}

/// Characters that change meaning inside double quotes in at least one shell:
/// `$` and `` ` `` (POSIX, PowerShell), `!` (bash history, cmd delayed
/// expansion), `"`, `\` (no escape is correct in every shell, and AutoCAD
/// forbids it in layout names anyway), PowerShell's typographic quotes, and
/// control characters. Invisible format characters (Unicode `Cf`, such as
/// U+200B or U+202E) are literal in every shell, but a printed hint hides or
/// reorders them, so what the user reads or retypes is not the raw name. A lone
/// `%` outside a DXF `%%` pair could start a cmd.exe `%VAR%` expansion. `%%`
/// pairs pass here; their remaining cmd.exe risk is described on
/// [`other_layout_hint`].
fn needs_manual_quoting(raw: &str) -> bool {
    raw.contains(['$', '`', '!', '"', '\\', '\u{201C}', '\u{201D}', '\u{201E}'])
        || raw.chars().any(|c| c.is_control() || is_format_char(c))
        || raw.split("%%").any(|part| part.contains('%'))
}

/// Unicode general category `Cf` (Format), which `char::is_control` (`Cc`) leaves out.
/// Listed by hand from Unicode 15.1 to avoid a Unicode tables dependency.
fn is_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// Build `rich_other_layouts` and `other_layouts` hints from layout summaries and discovered
/// PaperSpace titles.
pub(crate) fn build_other_layout_hints(
    layouts: &[LayoutSummary],
    raw_layout: &str,
    paper_layouts_summary: &[PaperLayoutSummary],
) -> (Vec<LayoutSummary>, Vec<OtherLayoutHint>) {
    let rich_other_layouts: Vec<LayoutSummary> = layouts
        .iter()
        .filter(|l| {
            l.raw_name != raw_layout
                && (l.entities >= 20 || l.annotations >= 5 || l.direct_native_tables > 0)
        })
        .cloned()
        .collect();
    // Key by block handle: `hint` targets the exact raw tab, so the title must come from that
    // same sheet and not from another one whose decoded name happens to match.
    let paper_titles: HashMap<_, _> = paper_layouts_summary
        .iter()
        .filter_map(|p| {
            Some((
                p.block_handle,
                p.title_block.as_ref()?.drawing_title.as_ref()?,
            ))
        })
        .collect();
    let other_layouts: Vec<OtherLayoutHint> = layouts
        .iter()
        .filter(|l| l.raw_name != raw_layout && l.entities > 0)
        .map(|l| {
            let (hint, names_raw) = other_layout_hint(&l.raw_name);
            OtherLayoutHint {
                name: l.name.clone(),
                // `layouts[].raw_name` can be pruned by the budget while `other_layouts`
                // stays, so carry the exact name whenever neither `name` nor `hint` shows it.
                raw_name: (!names_raw || l.raw_name != l.name).then(|| l.raw_name.clone()),
                entities: l.entities,
                texts: l.direct_texts,
                direct_native_tables: l.direct_native_tables,
                drawing_title: paper_titles.get(&l.block_handle).copied().cloned(),
                hint,
            }
        })
        .collect();
    (rich_other_layouts, other_layouts)
}

/// Counts of custom/proxy entities actually resolved during active layout extraction.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DecodedCustomCounts {
    pub unknown_decoded: usize,
    pub tarch_decoded: usize,
    pub proxy_fallback_extracted: usize,
    pub unextracted_proxy: usize,
}

/// Discount already-decoded Tianzheng/proxy/unknown entities from raw `probe` flags
/// before emitting `needs_oda_fallback` and `degraded_reasons`, while leaving raw
/// `probe.tianzheng_suspected` / `probe.unknown_entities` untouched.
pub(crate) fn unresolved_custom_flags(
    tianzheng_suspected: bool,
    probe_unknown_entities: usize,
    counts: DecodedCustomCounts,
) -> (bool, usize) {
    let unresolved_unknown = probe_unknown_entities.saturating_sub(counts.unknown_decoded);
    let has_decoded_custom = counts.tarch_decoded > 0 || counts.proxy_fallback_extracted > 0;
    let unresolved_tianzheng = tianzheng_suspected
        && (unresolved_unknown > 0 || counts.unextracted_proxy > 0 || !has_decoded_custom);
    (unresolved_tianzheng, unresolved_unknown)
}

/// Custom objects that this layout shows without their real geometry.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct UnresolvedCounts {
    pub unrendered_ole: usize,
    pub unknown_entities: usize,
    pub unextracted_proxy: usize,
    /// Proxies that show a class banner and a box, which an application writes when it cannot
    /// draw its object.
    pub proxy_banners: usize,
}

impl UnresolvedCounts {
    fn new(unrendered_ole: usize, unknown_entities: usize, accum: &ExtractionAccum) -> Self {
        Self {
            unrendered_ole,
            unknown_entities,
            unextracted_proxy: accum.unextracted_proxy_count,
            proxy_banners: accum.proxy_banners_filtered.undecoded,
        }
    }
}

/// Pure priority decision for ODA fallback recommendation.
pub(crate) fn resolve_oda_fallback(
    solid_3d: &Solid3DDominance,
    tianzheng_suspected: bool,
    counts: UnresolvedCounts,
) -> (bool, Option<String>) {
    if solid_3d.dominant {
        return (true, solid_3d.reason.clone());
    }
    let reason = if counts.unrendered_ole > 0 {
        format!("ole2frame_unrendered({})", counts.unrendered_ole)
    } else if tianzheng_suspected {
        "tianzheng_suspected".to_string()
    } else if counts.unknown_entities > 0 {
        format!("unknown_entities({})", counts.unknown_entities)
    } else if counts.unextracted_proxy > 0 {
        format!("unextracted_proxy_entities({})", counts.unextracted_proxy)
    } else if counts.proxy_banners > 0 {
        format!("proxy_class_banners_filtered({})", counts.proxy_banners)
    } else {
        return (false, None);
    };
    (true, Some(reason))
}

/// Aggregated diagnostics, warnings, telemetry, and fallback recommendations for `InspectOutput`.
pub(crate) struct InspectDiagnostics {
    pub rich_other_layouts: Vec<LayoutSummary>,
    pub other_layouts: Vec<OtherLayoutHint>,
    pub geodata: Option<crate::tiles::GeoDataInfo>,
    pub diagonal_headers: Vec<advanced_tables::DiagonalHeaderInfo>,
    pub stitched_tables: Vec<advanced_tables::StitchedTableItem>,
    pub xref_status: Vec<fidelity_ext::XrefStatusItem>,
    pub needs_oda_fallback: bool,
    pub oda_fallback_reason: Option<String>,
    pub degraded: bool,
    pub degraded_reasons: Vec<String>,
    pub calibrated_scale: Option<CalibratedScale>,
    pub missing_shx_fonts: Vec<String>,
    pub rebar_font_inferred_by_name: bool,
    pub undecodable_percent_codes: usize,
    pub unit_mismatch_warning: Option<UnitMismatchWarning>,
    pub depth_truncated_count: usize,
    pub cycle_refs_count: usize,
    pub dynamic_fields: Vec<DynamicFieldItem>,
}

/// Read-only context bundle passed into `collect_inspect_diagnostics`.
pub(crate) struct DiagnosticsInput<'a> {
    pub path: &'a Path,
    pub probe: &'a ProbeInfo,
    pub raw_layout: &'a str,
    pub ents: &'a [&'a EntityType],
    pub layouts: &'a [LayoutSummary],
    pub paper_layouts_summary: &'a [PaperLayoutSummary],
    pub dedup_texts: &'a [TextItem],
    pub grid_tables: &'a [GridTableItem],
    pub grid_tables_skipped_reason: Option<&'a str>,
    pub design_notes: &'a [DesignNoteBlock],
    pub ole_tables: &'a [advanced_tables::OleTableItem],
    pub xref_cycle_cnt: usize,
    pub pslg_budget_capped: bool,
}

pub(crate) fn collect_inspect_diagnostics(
    ctx: &DocViewContext<'_>,
    input: &DiagnosticsInput<'_>,
    accum: &mut ExtractionAccum,
) -> InspectDiagnostics {
    let solid_3d = compute_3d_solid_dominance(
        ctx,
        input.raw_layout,
        accum.visible_entities,
        input.dedup_texts.len(),
        &accum.entity_types,
        &mut accum.has_3d,
    );

    let (rich_other_layouts, other_layouts) =
        build_other_layout_hints(input.layouts, input.raw_layout, input.paper_layouts_summary);

    let geodata = crate::tiles::extract_geodata_rs(
        ctx.doc,
        input.probe.dxf_has_geodata_marker.then_some(input.path),
    );
    let diagonal_headers: Vec<advanced_tables::DiagonalHeaderInfo> =
        advanced_tables::detect_all_diagonal_headers_rs(
            ctx.doc,
            input.ents,
            input.grid_tables,
            input.dedup_texts,
            ctx.rotation.do_rot,
            ctx.rotation.cos_a,
            ctx.rotation.sin_a,
        )
        .into_iter()
        .map(|(_, info)| info)
        .collect();
    let stitched_tables =
        advanced_tables::stitch_split_tables_rs(input.grid_tables, &accum.native_tables);

    if accum.proxy_fallback_extracted_count > 0 {
        accum.warning_counts.insert(
            "ACAD_PROXY_FALLBACK".to_string(),
            accum.proxy_fallback_extracted_count,
        );
    }
    if accum.unextracted_proxy_count > 0 {
        accum.warning_counts.insert(
            "ACAD_PROXY_UNEXTRACTED".to_string(),
            accum.unextracted_proxy_count,
        );
    }

    let unrendered_ole = input.ole_tables.iter().filter(|o| !o.extracted).count();
    let (unresolved_tianzheng, unresolved_unknown) = unresolved_custom_flags(
        input.probe.tianzheng_suspected,
        input.probe.unknown_entities,
        DecodedCustomCounts {
            unknown_decoded: accum.unknown_decoded_count,
            tarch_decoded: accum.tarch_decoded_count,
            proxy_fallback_extracted: accum.proxy_fallback_extracted_count,
            unextracted_proxy: accum.unextracted_proxy_count,
        },
    );
    let (needs_oda_fallback, oda_fallback_reason) = resolve_oda_fallback(
        &solid_3d,
        unresolved_tianzheng,
        UnresolvedCounts::new(unrendered_ole, unresolved_unknown, accum),
    );
    let xref_status = fidelity_ext::collect_xref_status_rs(ctx.doc, input.path);

    // The same rule as the `missing_shx_fonts(N)` reason of `render`.
    let missing_shx_fonts = crate::shx_font::find_missing_render_shx_fonts_with_registry(
        ctx.doc,
        &ctx.decode_ctx.shx_registry,
    );
    let calibrated_scale = compute_calibrated_scale_from_dims(&accum.dims);
    let raw_unit_mismatch = detect_unit_mismatch_from_texts(
        ctx.doc.header.insertion_units,
        input
            .design_notes
            .iter()
            .map(|n| n.text.as_str())
            .chain(input.dedup_texts.iter().map(|t| t.text.as_str())),
    );
    let (_, _, _, emit_unit_warn) = resolve_area_m2_calibration(
        None,
        None,
        ctx.doc.header.insertion_units,
        None,
        raw_unit_mismatch.as_ref(),
        calibrated_scale.as_ref(),
    );
    let unit_mismatch_warning = if emit_unit_warn {
        raw_unit_mismatch
    } else {
        None
    };

    let (depth_truncated_count, cycle_refs_count) =
        count_block_limits(ctx.doc, input.ents, &ctx.layer_states);
    if depth_truncated_count > 0 {
        accum
            .warning_counts
            .insert("block_depth_truncated".to_string(), depth_truncated_count);
    }
    if cycle_refs_count > 0 {
        accum
            .warning_counts
            .insert("block_cycle_refs".to_string(), cycle_refs_count);
    }
    if input.probe.invalid_entities > 0 {
        accum.warning_counts.insert(
            "invalid_coordinates".to_string(),
            input.probe.invalid_entities,
        );
        let invalid_samples = input.probe.clean_invalid_entity_samples();
        if !invalid_samples.is_empty() {
            accum
                .warning_samples
                .insert("invalid_coordinates".to_string(), invalid_samples);
        }
    }
    record_block_owner_warnings(&mut accum.warning_counts, input.probe);
    let degen_dropped = input.probe.degenerate_entities_dropped();
    if degen_dropped > 0 {
        accum
            .warning_counts
            .insert("degenerate_entities_dropped".to_string(), degen_dropped);
        let degen_samples = input.probe.degenerate_entity_samples();
        if !degen_samples.is_empty() {
            accum
                .warning_samples
                .insert("degenerate_entities_dropped".to_string(), degen_samples);
        }
    }
    let missing_xrefs_cnt = xref_status
        .iter()
        .filter(|x| !x.found && !x.blocked_by_sandbox)
        .count();
    if missing_xrefs_cnt > 0 {
        accum
            .warning_counts
            .insert("missing_xrefs".to_string(), missing_xrefs_cnt);
    }
    if input.xref_cycle_cnt > 0 {
        accum
            .warning_counts
            .insert("xref_cycle_truncated".to_string(), input.xref_cycle_cnt);
    }
    if input.probe.minsert_clamped_count > 0 {
        accum.warning_counts.insert(
            "minsert_grid_clamped".to_string(),
            input.probe.minsert_clamped_count,
        );
    }
    if accum.minsert_cells_truncated > 0 {
        accum.warning_counts.insert(
            "minsert_cells_truncated".to_string(),
            accum.minsert_cells_truncated,
        );
    }
    if accum.table_non_finite_bbox_count > 0 {
        accum.warning_counts.insert(
            "table_non_finite_bbox".to_string(),
            accum.table_non_finite_bbox_count,
        );
    }
    for (&err_code, &cnt) in &accum.spline_error_counts {
        *accum
            .warning_counts
            .entry(err_code.to_string())
            .or_insert(0) += cnt;
    }

    let mut degraded_reasons: Vec<String> = Vec::new();
    for (&err_code, &cnt) in &accum.spline_error_counts {
        let tag = if cnt > 1 {
            format!("{err_code}({cnt})")
        } else {
            err_code.to_string()
        };
        if !degraded_reasons.iter().any(|r| r == &tag) {
            degraded_reasons.push(tag);
        }
    }
    if input.grid_tables_skipped_reason == Some("segment_budget_exhausted") {
        degraded_reasons.push("grid_tables_segment_budget_exhausted".into());
    }
    if let Some(ref reason) = solid_3d.reason {
        degraded_reasons.push(reason.clone());
    }
    if unrendered_ole > 0 {
        degraded_reasons.push(format!("ole2frame_unrendered({unrendered_ole})"));
    }
    if unresolved_tianzheng {
        degraded_reasons.push("tianzheng_suspected".to_string());
    }
    if unresolved_unknown > 0 {
        degraded_reasons.push(format!("unknown_entities({unresolved_unknown})"));
    }
    if accum.unextracted_proxy_count > 0 {
        degraded_reasons.push(format!(
            "unextracted_proxy_entities({})",
            accum.unextracted_proxy_count
        ));
    }
    if accum.proxy_banners_filtered.total > 0 {
        accum.warning_counts.insert(
            "proxy_class_banners_filtered".to_string(),
            accum.proxy_banners_filtered.total,
        );
        degraded_reasons.push(format!(
            "proxy_class_banners_filtered({})",
            accum.proxy_banners_filtered.total
        ));
    }
    if accum.unexploded_acis_count > 0 {
        accum.warning_counts.insert(
            "acis_sab_3dsolid_unexploded".to_string(),
            accum.unexploded_acis_count,
        );
        degraded_reasons.push(format!(
            "acis_sab_3dsolid_unexploded({})",
            accum.unexploded_acis_count
        ));
    }
    if input.probe.invalid_entities > 0 {
        let tag =
            DegradedReasonKind::InvalidCoordinates.format_with_count(input.probe.invalid_entities);
        if !degraded_reasons.iter().any(|r| r == &tag) {
            degraded_reasons.push(tag);
        }
    }
    if degen_dropped > 0 {
        degraded_reasons.push(format!("degenerate_entities_dropped({degen_dropped})"));
    }
    if missing_xrefs_cnt > 0 {
        degraded_reasons
            .push(DegradedReasonKind::MissingXrefs.format_with_count(missing_xrefs_cnt));
    }
    if input.xref_cycle_cnt > 0 {
        degraded_reasons
            .push(DegradedReasonKind::XrefCycleTruncated.format_with_count(input.xref_cycle_cnt));
    }
    if depth_truncated_count > 0 {
        degraded_reasons.push(format!("block_depth_truncated({depth_truncated_count})"));
    }
    if accum.minsert_cells_truncated > 0 {
        degraded_reasons.push(format!(
            "minsert_cells_truncated({})",
            accum.minsert_cells_truncated
        ));
    }
    if accum.table_non_finite_bbox_count > 0 {
        degraded_reasons.push(format!(
            "table_non_finite_bbox({})",
            accum.table_non_finite_bbox_count
        ));
    }
    if cycle_refs_count > 0 {
        degraded_reasons.push(format!("block_cycle_refs({cycle_refs_count})"));
    }
    degraded_reasons.extend(accum.publish_unresolved_blocks());
    if !missing_shx_fonts.is_empty() {
        degraded_reasons.push(format!("missing_shx_fonts({})", missing_shx_fonts.len()));
    }
    if input.pslg_budget_capped {
        degraded_reasons.push("titleblock_pslg_budget_capped".to_string());
    }
    append_doc_degraded_reasons(&mut degraded_reasons, input.probe, &xref_status);
    let degraded = !degraded_reasons.is_empty();
    let dynamic_fields = collect_dynamic_fields_rs(ctx.doc);
    let (undecodable_percent_codes, rebar_font_inferred_by_name) =
        ctx.decode_ctx.snapshot_telemetry();
    if undecodable_percent_codes > 0 {
        *accum
            .warning_counts
            .entry("undecodable_percent_code".to_string())
            .or_insert(0) += undecodable_percent_codes;
    }

    InspectDiagnostics {
        rich_other_layouts,
        other_layouts,
        geodata,
        diagonal_headers,
        stitched_tables,
        xref_status,
        needs_oda_fallback,
        oda_fallback_reason,
        degraded,
        degraded_reasons,
        calibrated_scale,
        missing_shx_fonts,
        rebar_font_inferred_by_name,
        undecodable_percent_codes,
        unit_mismatch_warning,
        depth_truncated_count,
        cycle_refs_count,
        dynamic_fields,
    }
}

/// Block-owner tallies from the loader. `unresolved_block_records` is a real ownership failure
/// (it also degrades the output). `superseded_block_geometry` — entities a live named block
/// still owns but its BLOCK_HEADER member chain excludes — is intentionally not drawn and not a
/// degradation, but it is surfaced here so that classifying geometry as superseded instead of
/// unresolved never hides it from `warning_counts`.
fn record_block_owner_warnings(warning_counts: &mut BTreeMap<String, usize>, probe: &ProbeInfo) {
    let unresolved_br = probe.unresolved_block_records();
    if unresolved_br > 0 {
        warning_counts.insert("unresolved_block_records".to_string(), unresolved_br);
    }
    let superseded = probe.superseded_block_geometry();
    if superseded > 0 {
        warning_counts.insert("superseded_block_geometry".to_string(), superseded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superseded_block_geometry_is_counted_not_hidden() {
        let mut counts = BTreeMap::new();
        record_block_owner_warnings(&mut counts, &ProbeInfo::default());
        assert!(counts.is_empty());

        let mut probe = ProbeInfo::default();
        probe.attach_extra(crate::doc_loader::ProbeExtra {
            unresolved_block_records: 1,
            superseded_block_geometry: 3,
            ..Default::default()
        });
        record_block_owner_warnings(&mut counts, &probe);
        assert_eq!(counts.get("unresolved_block_records"), Some(&1));
        assert_eq!(counts.get("superseded_block_geometry"), Some(&3));

        let mut only_superseded = ProbeInfo::default();
        only_superseded.attach_extra(crate::doc_loader::ProbeExtra {
            superseded_block_geometry: 2,
            ..Default::default()
        });
        let mut counts = BTreeMap::new();
        record_block_owner_warnings(&mut counts, &only_superseded);
        assert_eq!(counts.len(), 1);
        assert_eq!(counts.get("superseded_block_geometry"), Some(&2));
    }

    #[test]
    fn fully_decoded_tarch_clears_oda_fallback_and_degraded_flags() {
        let (tz, unk) = unresolved_custom_flags(
            true,
            500,
            DecodedCustomCounts {
                unknown_decoded: 500,
                tarch_decoded: 500,
                proxy_fallback_extracted: 0,
                unextracted_proxy: 0,
            },
        );
        assert_eq!((tz, unk), (false, 0));
    }

    #[test]
    fn partial_or_undecoded_tarch_keeps_exact_residual_counts() {
        let (tz, unk) = unresolved_custom_flags(
            true,
            500,
            DecodedCustomCounts {
                unknown_decoded: 480,
                tarch_decoded: 480,
                proxy_fallback_extracted: 0,
                unextracted_proxy: 0,
            },
        );
        assert_eq!((tz, unk), (true, 20));

        // Header marker with zero decoded custom entities stays fail-safe.
        let (tz_hdr, unk_hdr) = unresolved_custom_flags(true, 0, DecodedCustomCounts::default());
        assert_eq!((tz_hdr, unk_hdr), (true, 0));

        // Non-TArch drawing with zero unknowns stays clean.
        assert_eq!(
            unresolved_custom_flags(false, 0, DecodedCustomCounts::default()),
            (false, 0)
        );
    }
}
