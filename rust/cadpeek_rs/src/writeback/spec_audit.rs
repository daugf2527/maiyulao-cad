//! Read-only Autodesk DXF/DWG specification compliance checks.
//!
//! Every rule here enforces an explicit constraint from the Autodesk DXF Reference
//! (group codes, ranges, symbol-table rules, AppID registration, and orphan checks)
//! with zero heuristic thresholds.

use crate::CadError;
use acadrust::entities::{
    hatch::{BoundaryEdge, Hatch},
    TextHorizontalAlignment, TextVerticalAlignment,
};
use acadrust::objects::ObjectType;
use acadrust::types::{LineWeight, Transparency};
use acadrust::xdata::ExtendedData;
use acadrust::{CadDocument, DxfVersion, EntityType, Handle};
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;

const MAX_SPEC_FINDINGS: usize = 256;
/// Characters Autodesk forbids in extended (EXTNAMES=1, R2000+) symbol-table names:
/// exactly the characters of the AutoLISP `snvalid` table, plus the control
/// characters that `is_illegal_symbol_char` adds. The apostrophe is legal (the ObjectARX
/// `DBDictionary` naming rules list it as allowed), so `Owner's` is a valid name.
/// Every writer that names a symbol record must sanitize against this set.
pub(crate) const ILLEGAL_SYMBOL_CHARS: &str = r#"<>/\":;?*|,=`"#;
/// Extended symbol-name length limit, counted in UTF-16 code units.
pub(crate) const SYMBOL_LEN_EXTNAMES: usize = 255;
/// Legacy (R14 and older, or `$EXTNAMES` off) symbol-name length limit.
pub(crate) const SYMBOL_LEN_LEGACY: usize = 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpecFinding {
    pub code: &'static str,
    pub severity: SpecSeverity,
    pub section: &'static str,
    pub handle: String,
    pub group_code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SpecAuditReport {
    pub error_count: usize,
    pub warning_count: usize,
    pub truncated: bool,
    pub findings: Vec<SpecFinding>,
}

impl SpecAuditReport {
    fn push(&mut self, finding: SpecFinding) {
        match finding.severity {
            SpecSeverity::Error => self.error_count += 1,
            SpecSeverity::Warning => self.warning_count += 1,
        }
        if self.findings.len() < MAX_SPEC_FINDINGS {
            self.findings.push(finding);
        } else {
            self.truncated = true;
        }
    }

    pub fn is_clean(&self) -> bool {
        self.error_count == 0 && self.warning_count == 0
    }
}

/// Audit an in-memory [`CadDocument`] against explicit Autodesk DXF Reference invariants.
pub fn audit_dxf_spec(doc: &CadDocument) -> SpecAuditReport {
    let mut report = SpecAuditReport::default();
    let app_ids: HashSet<String> = doc
        .app_ids
        .iter()
        .map(|a| a.name.to_ascii_lowercase())
        .collect();
    check_symbol_tables(doc, &mut report);
    check_entities(doc, &app_ids, &mut report);
    check_legacy_version_compat(doc, &mut report);
    check_object_owners(doc, &mut report);
    report
}

/// Load a drawing via the per-request document cache and run [`audit_dxf_spec`].
pub fn audit_dxf_spec_path(path: &Path) -> Result<SpecAuditReport, CadError> {
    let (doc, _probe, _hit) =
        crate::doc_loader::load_cached_doc(path).map_err(CadError::runtime)?;
    Ok(audit_dxf_spec(&doc))
}

fn is_valid_lineweight(lw: LineWeight) -> bool {
    matches!(
        lw,
        LineWeight::ByLayer | LineWeight::ByBlock | LineWeight::Default
    ) || LineWeight::from_dwg_index(lw.to_dwg_index()) == lw
}

fn is_reserved_block_name(name: &str, anonymous: bool) -> bool {
    if name.eq_ignore_ascii_case("*MODEL_SPACE") || name.eq_ignore_ascii_case("*PAPER_SPACE") {
        return true;
    }
    if anonymous && name.starts_with('*') {
        return true;
    }
    let bytes = name.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'*' && bytes[1].is_ascii_alphabetic()
}

/// The symbol-table naming rule `audit --spec` checks a record's name against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NameRule {
    legacy: bool,
    allow_pipe: bool,
}

/// The first reason `audit --spec` flags a symbol-table name under a [`NameRule`], in the
/// order `check_symbol_name` reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SymbolNameViolation {
    /// `symbol_name_control_or_empty`.
    ControlOrEmpty,
    /// `symbol_name_too_long`, with the limit in UTF-16 code units.
    TooLong(usize),
    /// `symbol_name_illegal_char`, with the first offending character.
    IllegalChar(char),
}

impl std::fmt::Display for SymbolNameViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ControlOrEmpty => f.write_str("it is empty or contains control characters"),
            Self::TooLong(max_len) => write!(f, "it exceeds {max_len} UTF-16 code units"),
            Self::IllegalChar(ch) => write!(f, "it contains illegal character '{ch}'"),
        }
    }
}

impl NameRule {
    /// The extended (R2000+, `$EXTNAMES` on) rule for a record that is not xref-dependent.
    pub(crate) const EXTENDED: Self = Self {
        legacy: false,
        allow_pipe: false,
    };

    /// The rule `audit --spec` applies to `doc`'s records that are not xref-dependent.
    pub(crate) fn for_doc(doc: &CadDocument) -> Self {
        Self {
            legacy: uses_legacy_symbol_names(doc),
            allow_pipe: false,
        }
    }

    /// Whether this is the legacy rule: at most [`SYMBOL_LEN_LEGACY`] of `[A-Za-z0-9$_-]`.
    pub(crate) fn is_legacy(self) -> bool {
        self.legacy
    }

    fn max_len(self) -> usize {
        if self.legacy {
            SYMBOL_LEN_LEGACY
        } else {
            SYMBOL_LEN_EXTNAMES
        }
    }

    fn illegal_char(self, name: &str) -> Option<char> {
        name.chars().find(|&c| {
            if self.allow_pipe && c == '|' {
                return false;
            }
            if self.legacy {
                !(c.is_ascii_alphanumeric() || matches!(c, '$' | '_' | '-'))
            } else {
                ILLEGAL_SYMBOL_CHARS.contains(c)
            }
        })
    }

    /// The first finding `audit --spec` reports for a record named `name`, or `None` when it
    /// passes.
    pub(crate) fn violation(self, name: &str) -> Option<SymbolNameViolation> {
        if name.is_empty() || name.chars().any(char::is_control) {
            return Some(SymbolNameViolation::ControlOrEmpty);
        }
        let max_len = self.max_len();
        if name.encode_utf16().count() > max_len {
            return Some(SymbolNameViolation::TooLong(max_len));
        }
        self.illegal_char(name).map(SymbolNameViolation::IllegalChar)
    }
}

/// R14 and older drawings, and newer ones with `$EXTNAMES` off, keep legacy symbol names.
fn uses_legacy_symbol_names(doc: &CadDocument) -> bool {
    doc.version <= DxfVersion::AC1014 || !doc.header.extended_names
}

fn check_symbol_name(
    section: &'static str,
    name: &str,
    handle: Handle,
    rule: NameRule,
    report: &mut SpecAuditReport,
) {
    let max_len = rule.max_len();
    if name.is_empty() || name.chars().any(char::is_control) {
        report.push(SpecFinding {
            code: "symbol_name_control_or_empty",
            severity: SpecSeverity::Error,
            section,
            handle: handle.to_string(),
            group_code: "2",
            message: format!("{section} record name is empty or contains control characters"),
        });
        return;
    }
    if name.encode_utf16().count() > max_len {
        report.push(SpecFinding {
            code: "symbol_name_too_long",
            severity: SpecSeverity::Error,
            section,
            handle: handle.to_string(),
            group_code: "2",
            message: format!("{section} name '{name}' exceeds {max_len} UTF-16 code units"),
        });
    }
    if let Some(ch) = rule.illegal_char(name) {
        report.push(SpecFinding {
            code: "symbol_name_illegal_char",
            severity: SpecSeverity::Error,
            section,
            handle: handle.to_string(),
            group_code: "2",
            message: format!("{section} name '{name}' contains illegal character '{ch}'"),
        });
    }
}

/// True when `c` may not appear in an extended symbol-table name.
pub(crate) fn is_illegal_symbol_char(c: char) -> bool {
    c.is_control() || ILLEGAL_SYMBOL_CHARS.contains(c)
}

fn has_name_ci<'a>(mut iter: impl Iterator<Item = &'a str>, target: &str) -> bool {
    iter.any(|n| n.eq_ignore_ascii_case(target))
}

fn check_symbol_tables(doc: &CadDocument, report: &mut SpecAuditReport) {
    let legacy = uses_legacy_symbol_names(doc);
    if !has_name_ci(doc.app_ids.iter().map(|a| a.name.as_str()), "ACAD") {
        report.push(SpecFinding {
            code: "table_required_entry_missing",
            severity: SpecSeverity::Error,
            section: "APPID",
            handle: "0".to_owned(),
            group_code: "2",
            message: "APPID table is missing required 'ACAD' entry".to_owned(),
        });
    }
    if !has_name_ci(
        doc.dim_styles.iter().map(|d| d.name.as_str()),
        "STANDARD",
    ) {
        report.push(SpecFinding {
            code: "table_required_entry_missing",
            severity: SpecSeverity::Error,
            section: "DIMSTYLE",
            handle: "0".to_owned(),
            group_code: "2",
            message: "DIMSTYLE table is missing required 'STANDARD' entry".to_owned(),
        });
    }
    for req in ["*MODEL_SPACE", "*PAPER_SPACE"] {
        if !has_name_ci(doc.block_records.iter().map(|b| b.name.as_str()), req) {
            report.push(SpecFinding {
                code: "table_required_entry_missing",
                severity: SpecSeverity::Error,
                section: "BLOCK_RECORD",
                handle: "0".to_owned(),
                group_code: "2",
                message: format!("BLOCK_RECORD table is missing required '{req}' entry"),
            });
        }
    }
    for l in doc.layers.iter() {
        // AutoCAD's own dimensional-constraint system layers carry a reserved `*` name; the rest
        // of the record (lineweight) is still audited like any layer.
        if !cad_kernel::is_dynamic_constraint_layer(&l.name) {
            check_symbol_name("LAYER", &l.name, l.handle, NameRule { legacy, allow_pipe: l.flags.xref_dependent }, report);
        }
        if !is_valid_lineweight(l.line_weight) {
            report.push(SpecFinding {
                code: "layer_invalid_lineweight",
                severity: SpecSeverity::Error,
                section: "LAYER",
                handle: l.handle.to_string(),
                group_code: "370",
                message: format!("LAYER '{}' has invalid lineweight enum", l.name),
            });
        }
    }
    for lt in doc.line_types.iter() {
        check_symbol_name("LTYPE", &lt.name, lt.handle, NameRule { legacy, allow_pipe: false }, report);
    }
    for ts in doc.text_styles.iter() {
        if ts.name.is_empty() {
            continue;
        }
        check_symbol_name("STYLE", &ts.name, ts.handle, NameRule { legacy, allow_pipe: false }, report);
    }
    for ds in doc.dim_styles.iter() {
        check_symbol_name("DIMSTYLE", &ds.name, ds.handle, NameRule { legacy, allow_pipe: false }, report);
    }
    for app in doc.app_ids.iter() {
        check_symbol_name("APPID", &app.name, app.handle, NameRule { legacy, allow_pipe: false }, report);
    }
    for br in doc.block_records.iter() {
        let rule = NameRule { legacy, allow_pipe: br.flags.is_xref || br.flags.is_external };
        if is_reserved_block_name(&br.name, br.flags.anonymous) {
            if br.name.chars().any(char::is_control) {
                check_symbol_name("BLOCK_RECORD", &br.name, br.handle, rule, report);
            }
            continue;
        }
        check_symbol_name("BLOCK_RECORD", &br.name, br.handle, rule, report);
    }
}

fn check_xdata_appids(
    xdata: &ExtendedData,
    handle: Handle,
    section: &'static str,
    app_ids: &HashSet<String>,
    report: &mut SpecAuditReport,
) {
    for rec in xdata.records() {
        let name = rec.application_name.as_str();
        if name.is_empty() || !app_ids.contains(&name.to_ascii_lowercase()) {
            report.push(SpecFinding {
                code: "xdata_unregistered_appid",
                severity: SpecSeverity::Error,
                section,
                handle: handle.to_string(),
                group_code: "1001",
                message: format!("XDATA references unregistered APPID '{name}'"),
            });
        }
    }
}

fn check_hatch_spec(h: &Hatch, handle: Handle, report: &mut SpecAuditReport) {
    let g = &h.gradient_color;
    if g.enabled {
        if g.colors.len() != 2 {
            report.push(SpecFinding {
                code: "hatch_gradient_color_count",
                severity: SpecSeverity::Error,
                section: "HATCH",
                handle: handle.to_string(),
                group_code: "453",
                message: format!(
                    "HATCH gradient has {} colors; DXF 453 requires exactly 2",
                    g.colors.len()
                ),
            });
        }
        if !g.shift.is_finite() || !(0.0..=1.0).contains(&g.shift) {
            report.push(SpecFinding {
                code: "hatch_gradient_shift_range",
                severity: SpecSeverity::Error,
                section: "HATCH",
                handle: handle.to_string(),
                group_code: "461",
                message: format!("HATCH gradient shift {} outside [0.0, 1.0]", g.shift),
            });
        }
        if !g.color_tint.is_finite() || !(0.0..=1.0).contains(&g.color_tint) {
            report.push(SpecFinding {
                code: "hatch_gradient_tint_range",
                severity: SpecSeverity::Error,
                section: "HATCH",
                handle: handle.to_string(),
                group_code: "462",
                message: format!(
                    "HATCH gradient color_tint {} outside [0.0, 1.0]",
                    g.color_tint
                ),
            });
        }
        if !g.angle.is_finite() {
            report.push(SpecFinding {
                code: "hatch_gradient_angle_non_finite",
                severity: SpecSeverity::Error,
                section: "HATCH",
                handle: handle.to_string(),
                group_code: "460",
                message: "HATCH gradient angle (radians) is not finite".to_owned(),
            });
        }
    }
    for path in &h.paths {
        for edge in &path.edges {
            match edge {
                BoundaryEdge::Spline(se) => {
                    if se.knots.is_empty()
                        || cad_kernel::curves::eval_hatch_spline_edge_2d_checked(se).is_err()
                    {
                        report.push(SpecFinding {
                            code: "hatch_spline_edge_invalid",
                            severity: SpecSeverity::Error,
                            section: "HATCH",
                            handle: handle.to_string(),
                            group_code: "94/40",
                            message: "HATCH SplineEdge has missing or invalid knot/control data"
                                .to_owned(),
                        });
                    }
                }
                BoundaryEdge::EllipticArc(ee) => {
                    if !ee.minor_axis_ratio.is_finite()
                        || ee.minor_axis_ratio <= 0.0
                        || ee.minor_axis_ratio > 1.0
                    {
                        report.push(SpecFinding {
                            code: "hatch_ellipse_edge_ratio",
                            severity: SpecSeverity::Error,
                            section: "HATCH",
                            handle: handle.to_string(),
                            group_code: "40",
                            message: format!(
                                "HATCH EllipticArcEdge ratio {} outside (0.0, 1.0]",
                                ee.minor_axis_ratio
                            ),
                        });
                    }
                }
                _ => {}
            }
        }
    }
}

fn check_spline_spec(sp: &acadrust::entities::Spline, handle: Handle, report: &mut SpecAuditReport) {
    if sp.control_points.is_empty() && sp.knots.is_empty() {
        return;
    }
    let degree_ok = sp.degree >= 1;
    let deg = usize::try_from(sp.degree).unwrap_or(usize::MAX);
    let expected_knots = sp
        .control_points
        .len()
        .checked_add(deg)
        .and_then(|v| v.checked_add(1));
    let knots_ok = degree_ok
        && expected_knots == Some(sp.knots.len())
        && sp.knots.iter().all(|k| k.is_finite())
        && sp.knots.windows(2).all(|w| w[0] <= w[1]);
    if !knots_ok {
        report.push(SpecFinding {
            code: "spline_invalid_knots",
            severity: SpecSeverity::Error,
            section: "SPLINE",
            handle: handle.to_string(),
            group_code: "71/72/73/40",
            message: format!(
                "SPLINE degree={} controls={} knots={} violates n+d+1 or monotonicity",
                sp.degree,
                sp.control_points.len(),
                sp.knots.len()
            ),
        });
    }
    if !sp.weights.is_empty()
        && (sp.weights.len() != sp.control_points.len()
            || sp.weights.iter().any(|w| !w.is_finite() || *w <= 0.0))
    {
        report.push(SpecFinding {
            code: "spline_invalid_weights",
            severity: SpecSeverity::Error,
            section: "SPLINE",
            handle: handle.to_string(),
            group_code: "41",
            message: "SPLINE weights length mismatch or non-positive weight".to_owned(),
        });
    }
}

fn check_entities(doc: &CadDocument, app_ids: &HashSet<String>, report: &mut SpecAuditReport) {
    let mut seen_handles = HashSet::new();
    for e in doc.entities() {
        let c = e.common();
        let h = c.handle;
        if !h.is_null() && !seen_handles.insert(h) {
            report.push(SpecFinding {
                code: "entity_duplicate_handle",
                severity: SpecSeverity::Error,
                section: "ENTITIES",
                handle: h.to_string(),
                group_code: "5",
                message: format!("Duplicate entity handle {h}"),
            });
        }
        if !is_valid_lineweight(c.line_weight) {
            report.push(SpecFinding {
                code: "entity_invalid_lineweight",
                severity: SpecSeverity::Error,
                section: "ENTITIES",
                handle: h.to_string(),
                group_code: "370",
                message: "Entity has invalid lineweight enum value".to_owned(),
            });
        }
        check_xdata_appids(&c.extended_data, h, "ENTITIES", app_ids, report);
        if let Some(ins) = cad_kernel::as_insert(e) {
            for attr in &ins.attributes {
                check_xdata_appids(&attr.common.extended_data, attr.common.handle, "ATTRIB", app_ids, report);
            }
        }
        match e {
            EntityType::Hatch(hatch) => check_hatch_spec(hatch, h, report),
            EntityType::MText(m) => {
                if !m.height.is_finite() || m.height <= 0.0 {
                    report.push(SpecFinding {
                        code: "mtext_invalid_height",
                        severity: SpecSeverity::Error,
                        section: "MTEXT",
                        handle: h.to_string(),
                        group_code: "40",
                        message: format!("MTEXT height {} must be finite and > 0", m.height),
                    });
                }
                if !cad_kernel::is_valid_mtext_line_spacing_factor(m.line_spacing_factor) {
                    report.push(SpecFinding {
                        code: "mtext_line_spacing_out_of_range",
                        severity: SpecSeverity::Error,
                        section: "MTEXT",
                        handle: h.to_string(),
                        group_code: "44",
                        message: format!(
                            "MTEXT line_spacing_factor {} outside [0.25, 4.00]",
                            m.line_spacing_factor
                        ),
                    });
                }
            }
            EntityType::Ellipse(el) => {
                if !el.minor_axis_ratio.is_finite()
                    || el.minor_axis_ratio <= 0.0
                    || el.minor_axis_ratio > 1.0
                {
                    report.push(SpecFinding {
                        code: "ellipse_invalid_ratio",
                        severity: SpecSeverity::Error,
                        section: "ELLIPSE",
                        handle: h.to_string(),
                        group_code: "40",
                        message: format!(
                            "ELLIPSE minor_axis_ratio {} outside (0.0, 1.0]",
                            el.minor_axis_ratio
                        ),
                    });
                }
            }
            EntityType::LwPolyline(p) => {
                if !p.constant_width.is_finite() {
                    report.push(SpecFinding {
                        code: "lwpolyline_non_finite_width",
                        severity: SpecSeverity::Error,
                        section: "LWPOLYLINE",
                        handle: h.to_string(),
                        group_code: "43",
                        message: "LWPOLYLINE constant_width is not finite".to_owned(),
                    });
                } else if p.constant_width != 0.0
                    && p.vertices
                        .iter()
                        .any(|v| v.start_width != 0.0 || v.end_width != 0.0)
                {
                    report.push(SpecFinding {
                        code: "lwpolyline_conflicting_widths",
                        severity: SpecSeverity::Warning,
                        section: "LWPOLYLINE",
                        handle: h.to_string(),
                        group_code: "43/40/41",
                        message: "LWPOLYLINE sets both constant_width (43) and per-vertex widths (40/41)".to_owned(),
                    });
                }
            }
            EntityType::Spline(sp) => check_spline_spec(sp, h, report),
            EntityType::Text(t) => {
                if (t.horizontal_alignment != TextHorizontalAlignment::Left
                    || t.vertical_alignment != TextVerticalAlignment::Baseline)
                    && t.alignment_point.is_none()
                {
                    report.push(SpecFinding {
                        code: "text_missing_alignment_point",
                        severity: SpecSeverity::Error,
                        section: "TEXT",
                        handle: h.to_string(),
                        group_code: "11/72/73",
                        message: "Non-default TEXT justification requires alignment point (group 11)".to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
}

fn required_entity_version(e: &EntityType) -> Option<(&'static str, DxfVersion)> {
    match e {
        EntityType::MText(_) => Some(("MTEXT", DxfVersion::AC1012)),
        EntityType::Ellipse(_) => Some(("ELLIPSE", DxfVersion::AC1012)),
        EntityType::Spline(_) => Some(("SPLINE", DxfVersion::AC1012)),
        EntityType::Leader(_) => Some(("LEADER", DxfVersion::AC1012)),
        EntityType::Ray(_) => Some(("RAY", DxfVersion::AC1012)),
        EntityType::XLine(_) => Some(("XLINE", DxfVersion::AC1012)),
        EntityType::LwPolyline(_) => Some(("LWPOLYLINE", DxfVersion::AC1014)),
        EntityType::Hatch(_) => Some(("HATCH", DxfVersion::AC1014)),
        EntityType::Table(_) => Some(("TABLE", DxfVersion::AC1018)),
        EntityType::MultiLeader(_) => Some(("MULTILEADER", DxfVersion::AC1021)),
        _ => None,
    }
}

pub(crate) fn is_non_default_transparency(t: Transparency) -> bool {
    matches!(t, Transparency::Explicit(v) if v != 0)
}

fn check_legacy_version_compat(doc: &CadDocument, report: &mut SpecAuditReport) {
    let ver = doc.version;
    if ver == DxfVersion::Unknown {
        return;
    }
    if ver < DxfVersion::AC1021 && super::preflight::doc_has_non_ascii_text(doc) {
        report.push(SpecFinding {
            code: "legacy_non_ascii_requires_codepage",
            severity: SpecSeverity::Warning,
            section: "HEADER",
            handle: "0".to_owned(),
            group_code: "$DWGCODEPAGE",
            message: format!(
                "Drawing version {ver:?} predates UTF-8 (AC1021); non-ASCII text depends on $DWGCODEPAGE or upgrade to AC1032"
            ),
        });
    }
    for l in doc.layers.iter() {
        if ver < DxfVersion::AC1015
            && !matches!(l.line_weight, LineWeight::ByLayer | LineWeight::Default)
        {
            report.push(SpecFinding {
                code: "version_unsupported_lineweight",
                severity: SpecSeverity::Error,
                section: "LAYER",
                handle: l.handle.to_string(),
                group_code: "370",
                message: format!("LAYER '{}' lineweight requires AC1015+ (found {ver:?})", l.name),
            });
        }
        if ver < DxfVersion::AC1018 && l.color.is_true_color() {
            report.push(SpecFinding {
                code: "version_unsupported_truecolor",
                severity: SpecSeverity::Error,
                section: "LAYER",
                handle: l.handle.to_string(),
                group_code: "420",
                message: format!("LAYER '{}' TrueColor requires AC1018+ (found {ver:?})", l.name),
            });
        }
        if ver < DxfVersion::AC1024 && is_non_default_transparency(l.transparency) {
            report.push(SpecFinding {
                code: "version_unsupported_transparency",
                severity: SpecSeverity::Error,
                section: "LAYER",
                handle: l.handle.to_string(),
                group_code: "440",
                message: format!("LAYER '{}' transparency requires AC1024+ (found {ver:?})", l.name),
            });
        }
    }
    for e in doc.entities() {
        let c = e.common();
        let h = c.handle;
        if let Some((etype, min_ver)) = required_entity_version(e) {
            if ver < min_ver {
                report.push(SpecFinding {
                    code: "version_unsupported_entity",
                    severity: SpecSeverity::Error,
                    section: etype,
                    handle: h.to_string(),
                    group_code: "0",
                    message: format!("{etype} requires {min_ver:?}+ (found {ver:?})"),
                });
            }
        }
        if ver < DxfVersion::AC1015
            && !matches!(c.line_weight, LineWeight::ByLayer | LineWeight::Default)
        {
            report.push(SpecFinding {
                code: "version_unsupported_lineweight",
                severity: SpecSeverity::Error,
                section: "ENTITIES",
                handle: h.to_string(),
                group_code: "370",
                message: format!("Entity lineweight requires AC1015+ (found {ver:?})"),
            });
        }
        if ver < DxfVersion::AC1018 && c.color.is_true_color() {
            report.push(SpecFinding {
                code: "version_unsupported_truecolor",
                severity: SpecSeverity::Error,
                section: "ENTITIES",
                handle: h.to_string(),
                group_code: "420",
                message: format!("Entity TrueColor requires AC1018+ (found {ver:?})"),
            });
        }
        if ver < DxfVersion::AC1018 {
            if let EntityType::Hatch(hatch) = e {
                if hatch.gradient_color.enabled {
                    report.push(SpecFinding {
                        code: "version_unsupported_gradient",
                        severity: SpecSeverity::Error,
                        section: "HATCH",
                        handle: h.to_string(),
                        group_code: "450",
                        message: format!("HATCH gradient requires AC1018+ (found {ver:?})"),
                    });
                }
            }
        }
        if ver < DxfVersion::AC1024 && is_non_default_transparency(c.transparency) {
            report.push(SpecFinding {
                code: "version_unsupported_transparency",
                severity: SpecSeverity::Error,
                section: "ENTITIES",
                handle: h.to_string(),
                group_code: "440",
                message: format!("Entity transparency requires AC1024+ (found {ver:?})"),
            });
        }
    }
}

fn check_object_owners(doc: &CadDocument, report: &mut SpecAuditReport) {
    let root = doc.header.named_objects_dict_handle;
    for (id, obj) in crate::iter_object_entries_deterministic(doc) {
        if let ObjectType::Dictionary(d) = obj {
            if !id.is_null() && id != root && d.owner.is_null() {
                report.push(SpecFinding {
                    code: "object_orphan_null_owner",
                    severity: SpecSeverity::Warning,
                    section: "OBJECTS",
                    handle: id.to_string(),
                    group_code: "330",
                    message: "Non-root DICTIONARY has null owner handle".to_owned(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::hatch::{
        BoundaryPath, BoundaryPathFlags, GradientColorEntry, SplineEdge,
    };
    use acadrust::entities::{Ellipse, LwPolyline, LwVertex, MText, Spline};
    use acadrust::objects::Dictionary;
    use acadrust::tables::{BlockRecord, Layer};
    use acadrust::xdata::ExtendedDataRecord;
    use acadrust::{Color, Vector2, Vector3};

    #[test]
    fn clean_document_with_reserved_blocks_and_xref_layer_passes() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let mut anon = BlockRecord::new("*U1");
        anon.handle = doc.allocate_handle();
        anon.flags.anonymous = true;
        doc.block_records.add(anon).expect("add *U1");
        let mut xref_layer = Layer::new("REF|WALL");
        xref_layer.handle = doc.allocate_handle();
        xref_layer.flags.xref_dependent = true;
        doc.layers.add(xref_layer).expect("add REF|WALL");
        for name in ["*LayerNameForDynamicConstraint", "*ADSK_CONSTRAINTS", "*ADSK_CONSTRAINTS_1"] {
            let mut sys_layer = Layer::new(name);
            sys_layer.handle = doc.allocate_handle();
            doc.layers.add(sys_layer).expect("add AutoCAD system layer");
        }
        let report = audit_dxf_spec(&doc);
        assert!(report.is_clean(), "{report:?}");

        // Default opaque transparency (Explicit(0)) is valid on pre-AC1024 layers/entities.
        let ac2007 = CadDocument::with_version(DxfVersion::AC1021);
        let ac2007_report = audit_dxf_spec(&ac2007);
        assert!(ac2007_report.is_clean(), "{ac2007_report:?}");
    }

    #[test]
    fn only_exact_constraint_system_layer_names_skip_the_symbol_name_rule_1329() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let mut lookalike = Layer::new("*ADSK_CONSTRAINTS_OLD");
        lookalike.handle = doc.allocate_handle();
        doc.layers.add(lookalike).expect("add look-alike layer");
        let report = audit_dxf_spec(&doc);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.code == "symbol_name_illegal_char" && f.message.contains("*ADSK_CONSTRAINTS_OLD")),
            "{report:?}"
        );
    }

    #[test]
    fn detects_hatch_gradient_spline_edge_and_ellipse_violations() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let mut h = Hatch::new();
        h.common.handle = doc.allocate_handle();
        h.gradient_color.enabled = true;
        h.gradient_color.shift = 1.5;
        h.gradient_color.color_tint = -0.1;
        h.gradient_color.colors = vec![
            GradientColorEntry { value: 0.0, color: Color::from_index(1), book_name: None, color_name: None },
            GradientColorEntry { value: 0.5, color: Color::from_index(2), book_name: None, color_name: None },
            GradientColorEntry { value: 1.0, color: Color::from_index(3), book_name: None, color_name: None },
        ];
        h.paths.push(BoundaryPath {
            flags: BoundaryPathFlags::default(),
            edges: vec![BoundaryEdge::Spline(SplineEdge {
                degree: 3,
                rational: false,
                periodic: false,
                knots: Vec::new(),
                control_points: vec![Vector3::new(0.0, 0.0, 1.0); 4],
                fit_points: Vec::new(),
                start_tangent: Vector2::new(0.0, 0.0),
                end_tangent: Vector2::new(0.0, 0.0),
            })],
            boundary_handles: Vec::new(),
        });
        doc.add_entity(EntityType::Hatch(Box::new(h))).expect("add hatch");
        let mut el = Ellipse::new();
        el.common.handle = doc.allocate_handle();
        el.minor_axis_ratio = 1.5;
        doc.add_entity(EntityType::Ellipse(Box::new(el))).expect("add ellipse");

        let report = audit_dxf_spec(&doc);
        let codes: HashSet<&str> = report.findings.iter().map(|f| f.code).collect();
        for expected in [
            "hatch_gradient_color_count",
            "hatch_gradient_shift_range",
            "hatch_gradient_tint_range",
            "hatch_spline_edge_invalid",
            "ellipse_invalid_ratio",
        ] {
            assert!(codes.contains(expected), "missing {expected} in {codes:?}");
        }
    }

    #[test]
    fn detects_illegal_names_unregistered_appid_mtext_lwpoly_spline_and_orphan_dict() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1032);
        let mut bad_layer = Layer::new("WALL/BAD");
        bad_layer.handle = doc.allocate_handle();
        doc.layers.add(bad_layer).expect("add bad layer");

        let mut mt = MText::new();
        mt.common.handle = doc.allocate_handle();
        mt.height = 10.0;
        mt.line_spacing_factor = 8.0;
        mt.common.extended_data.add_record(ExtendedDataRecord::new("UNREGISTERED_APP"));
        doc.add_entity(EntityType::MText(Box::new(mt))).expect("add mtext");

        let mut pl = LwPolyline::new();
        pl.common.handle = doc.allocate_handle();
        pl.constant_width = 2.0;
        pl.vertices.push(LwVertex {
            location: Vector2::new(0.0, 0.0),
            start_width: 1.0,
            end_width: 1.0,
            bulge: 0.0,
            vertex_id: 0,
        });
        doc.add_entity(EntityType::LwPolyline(pl)).expect("add pl");

        let mut sp = Spline::new();
        sp.common.handle = doc.allocate_handle();
        sp.degree = 3;
        sp.control_points = vec![Vector3::ZERO; 4];
        sp.knots = vec![0.0, 1.0];
        sp.weights = vec![1.0, -1.0];
        doc.add_entity(EntityType::Spline(Box::new(sp))).expect("add spline");

        let mut orphan = Dictionary::new();
        orphan.handle = doc.allocate_handle();
        orphan.owner = Handle::NULL;
        doc.objects.insert(orphan.handle, ObjectType::Dictionary(orphan));

        let report = audit_dxf_spec(&doc);
        let codes: HashSet<&str> = report.findings.iter().map(|f| f.code).collect();
        for expected in [
            "symbol_name_illegal_char",
            "mtext_line_spacing_out_of_range",
            "xdata_unregistered_appid",
            "lwpolyline_conflicting_widths",
            "spline_invalid_knots",
            "spline_invalid_weights",
            "object_orphan_null_owner",
        ] {
            assert!(codes.contains(expected), "missing {expected} in {codes:?}");
        }
    }

    #[test]
    fn mtext_line_spacing_audit_accepts_both_range_ends_and_flags_one_step_beyond() {
        let flagged = |factor: f64| {
            let mut doc = CadDocument::with_version(DxfVersion::AC1032);
            let mut mt = MText::new();
            mt.common.handle = doc.allocate_handle();
            mt.height = 2.5;
            mt.line_spacing_factor = factor;
            doc.add_entity(EntityType::MText(Box::new(mt))).expect("add mtext");
            audit_dxf_spec(&doc).findings.iter().any(|f| f.code == "mtext_line_spacing_out_of_range")
        };
        let (lo, hi) = (cad_kernel::mtext::MTEXT_LINE_SPACING_FACTOR_MIN, cad_kernel::mtext::MTEXT_LINE_SPACING_FACTOR_MAX);
        for ok in [lo, 0.5, 1.0, 2.0, hi] {
            assert!(!flagged(ok), "{ok} is a valid DXF 44");
        }
        for bad in [lo.next_down(), hi.next_up(), 0.0, -1.0, 1e300, f64::NAN, f64::INFINITY] {
            assert!(flagged(bad), "{bad} is outside [0.25, 4.00]");
        }
    }

    /// `NameRule::for_doc(doc).violation` reports the first LAYER name finding `audit --spec`
    /// reports on `doc`, under both the extended and the legacy rule (#1730).
    #[test]
    fn name_rule_violation_agrees_with_the_layer_audit() {
        let (long_ext, long_legacy, max_legacy) = ("x".repeat(256), "L".repeat(32), "L".repeat(31));
        let names = [
            "AI_REVIEW_NOTES", "REV-2027", "$PLAN_01", "REV 2027", "Owner's notes", "REV.1", "墙 REV",
            "A/B", "A,B", "A\nB", long_ext.as_str(), long_legacy.as_str(), max_legacy.as_str(),
        ];
        for (version, extended_names) in [
            (DxfVersion::AC1032, true),
            (DxfVersion::AC1014, true),
            (DxfVersion::AC1032, false),
        ] {
            for name in names {
                let mut doc = CadDocument::with_version(version);
                doc.header.extended_names = extended_names;
                let rule = NameRule::for_doc(&doc);
                assert_eq!(rule.is_legacy(), version <= DxfVersion::AC1014 || !extended_names);
                let mut layer = Layer::new(name);
                layer.handle = doc.allocate_handle();
                doc.layers.add(layer).expect("add layer");
                let first = audit_dxf_spec(&doc)
                    .findings
                    .into_iter()
                    .find(|f| f.section == "LAYER" && f.code.starts_with("symbol_name_"))
                    .map(|f| f.code);
                let expected = rule.violation(name).map(|v| match v {
                    SymbolNameViolation::ControlOrEmpty => "symbol_name_control_or_empty",
                    SymbolNameViolation::TooLong(_) => "symbol_name_too_long",
                    SymbolNameViolation::IllegalChar(_) => "symbol_name_illegal_char",
                });
                assert_eq!(first, expected, "{name:?} {version:?} extnames={extended_names}");
            }
        }
    }

    #[test]
    fn detects_legacy_version_incompatibilities_and_text_alignment() {
        let mut doc = CadDocument::with_version(DxfVersion::AC1009);
        let mut long_layer = Layer::new("THIS_LAYER_NAME_IS_WAY_LONGER_THAN_31_CHARS");
        long_layer.handle = doc.allocate_handle();
        long_layer.color = Color::from_rgb(255, 0, 0);
        long_layer.line_weight = LineWeight::Value(35);
        long_layer.transparency = Transparency::Explicit(128);
        doc.layers.add(long_layer).expect("add layer");

        let mut pl = LwPolyline::new();
        pl.common.handle = doc.allocate_handle();
        doc.add_entity(EntityType::LwPolyline(pl)).expect("add pl");

        let mut h = Hatch::new();
        h.common.handle = doc.allocate_handle();
        h.gradient_color.enabled = true;
        h.gradient_color.colors = vec![
            GradientColorEntry { value: 0.0, color: Color::from_index(1), book_name: None, color_name: None },
            GradientColorEntry { value: 1.0, color: Color::from_index(2), book_name: None, color_name: None },
        ];
        doc.add_entity(EntityType::Hatch(Box::new(h))).expect("add hatch");

        let mut txt = acadrust::entities::Text::new();
        txt.common.handle = doc.allocate_handle();
        txt.value = "中文".to_owned();
        txt.horizontal_alignment = TextHorizontalAlignment::Center;
        txt.alignment_point = None;
        doc.add_entity(EntityType::Text(Box::new(txt))).expect("add text");

        let report = audit_dxf_spec(&doc);
        let codes: HashSet<&str> = report.findings.iter().map(|f| f.code).collect();
        for expected in [
            "symbol_name_too_long",
            "version_unsupported_entity",
            "version_unsupported_lineweight",
            "version_unsupported_truecolor",
            "version_unsupported_gradient",
            "version_unsupported_transparency",
            "legacy_non_ascii_requires_codepage",
            "text_missing_alignment_point",
        ] {
            assert!(codes.contains(expected), "missing {expected} in {codes:?}");
        }
    }
}
