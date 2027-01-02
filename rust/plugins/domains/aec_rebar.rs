//! Annotation-level Chinese structural rebar marks (22G101 flat-method "pingfa") for `measure`
//! (#1241).
//!
//! Each text entity in the measured scope is lexed for a member header (`KL4(3) 250×400`,
//! `KZ1 600×500`), stirrups (`Φ8@100/200(2)`) and longitudinal groups (`4Φ22;2Φ20`, `G4Φ12`,
//! `2Φ25+(2Φ12)`, `6Φ25 4/2`) with the GB 1499.2 nominal mass per metre of each bar. Every mark
//! carries its `handle` / `layer` / `bbox`; partly understood text keeps its raw tokens and is
//! marked `degraded`. Anchorage, laps, span lengths and tonnage are deliberately never derived.
//!
//! Column marks whose drawn outline reproduces the annotated `b × h` (always millimetres in
//! 22G101) also give an independent drawing-unit reading, reported against `$INSUNITS`.

use std::f64::consts::FRAC_PI_4;

use serde::Serialize;
use serde_json::Value;

use crate::plugin_host::RebarMarkScope;
use crate::scene_ir::{NormalizedScene, SceneEntity};

/// Annotation-level rebar statistics serialized as `measure.rebar_marks` (#1241). Every mark
/// points back to its text entity; no anchorage, lap, span length or tonnage is derived.
#[derive(Debug, Clone, Serialize)]
pub struct RebarMarksReport {
    pub basis: &'static str,
    pub mark_count: usize,
    pub degraded_count: usize,
    pub marks: Vec<RebarMark>,
    #[serde(skip_serializing_if = "Option::is_none")] pub unit_consistency: Option<RebarUnitConsistency>,
}

/// One parsed text entity with its `handle` / `layer` / `bbox` evidence.
#[derive(Debug, Clone, Serialize)]
pub struct RebarMark {
    pub handle: String,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub insert_handle_path: Vec<String>,
    pub layer: String,
    pub bbox: [f64; 4],
    pub raw: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub member: Option<RebarMember>,
    /// Handle of the member header line this continuation line is stacked under.
    #[serde(skip_serializing_if = "Option::is_none")] pub member_handle: Option<String>,
    /// Full instance path of the matched member header line (same instance as `insert_handle_path`).
    #[serde(skip_serializing_if = "Option::is_none")] pub member_handle_path: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub stirrups: Vec<RebarStirrup>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub longitudinal: Vec<RebarBarGroup>,
    pub degraded: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub degraded_reasons: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")] pub unparsed_tokens: Vec<String>,
}

/// Member header such as `KL4(3) 250x400` or `KZ1 600x500`.
#[derive(Debug, Clone, Serialize)]
pub struct RebarMember {
    pub code: String,
    pub kind: &'static str,
    pub family: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")] pub spans: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub cantilever: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub section_mm: Option<[u32; 2]>,
}

/// One bar specification: grade symbol, nominal diameter and nominal mass per metre.
#[derive(Debug, Clone, Serialize)]
pub struct RebarBar {
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub grade_class: Option<&'static str>,
    pub diameter_mm: u32,
    pub unit_weight_kg_per_m: f64,
}

/// Stirrup specification such as `Φ8@100/200(2)`.
#[derive(Debug, Clone, Serialize)]
pub struct RebarStirrup {
    #[serde(flatten)]
    pub bar: RebarBar,
    #[serde(skip_serializing_if = "Option::is_none")] pub count: Option<u32>,
    pub spacing_mm: u32,
    #[serde(skip_serializing_if = "Option::is_none")] pub spacing_non_dense_mm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")] pub legs: Option<u32>,
}

/// Longitudinal bar group such as `4Φ22`, `G4Φ12` or `6Φ25 4/2`.
#[derive(Debug, Clone, Serialize)]
pub struct RebarBarGroup {
    #[serde(flatten)]
    pub bar: RebarBar,
    pub count: u32,
    #[serde(skip_serializing_if = "Option::is_none")] pub position: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub role: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub rows: Option<Vec<u32>>,
}

/// `$INSUNITS` checked against drawn column outlines whose annotated `b x h` is in millimetres.
#[derive(Debug, Clone, Serialize)]
pub struct RebarUnitConsistency {
    pub status: &'static str,
    pub header_insunits: i16,
    #[serde(skip_serializing_if = "Option::is_none")] pub header_scale_to_m: Option<f64>,
    pub implied_scale_to_m: f64,
    #[serde(skip_serializing_if = "Option::is_none")] pub implied_unit: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub suggested_length_scale_to_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub suggested_area_scale_to_m2: Option<f64>,
    pub evidence_count: usize,
    pub evidence: Vec<RebarUnitEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")] pub message: Option<String>,
}

/// One column mark paired with the drawn outline that reproduces its section.
#[derive(Debug, Clone, Serialize)]
pub struct RebarUnitEvidence {
    pub mark_handle: String,
    pub outline_handle: String,
    pub section_mm: [u32; 2],
    pub drawn_size: [f64; 2],
    pub cad_units_per_mm: f64,
}

const BASIS: &str = "annotation_level_no_length_no_tonnage";
/// Density of reinforcing steel behind the GB/T 1499.1 / 1499.2 nominal-mass tables (kg/m³).
const STEEL_DENSITY_KG_PER_M3: f64 = 7850.0;
/// GB 1499.2-2024 Table 2 (unchanged from GB/T 1499.2-2018) nominal mass per metre, kg/m;
/// GB 1499.1 lists the same values for 6-22 mm plain bars.
const GB_1499_NOMINAL_MASS: &[(u32, f64)] = &[
    (6, 0.222), (8, 0.395), (10, 0.617), (12, 0.888), (14, 1.21), (16, 1.58), (18, 2.00), (20, 2.47),
    (22, 2.98), (25, 3.85), (28, 4.83), (32, 6.31), (36, 7.99), (40, 9.87), (50, 15.42),
];
/// Diameters outside that table use the table's own basis (7.85 g/cm³) at its precision.
const NOMINAL_MASS_SIG_DIGITS: i32 = 3;
/// Drafted column outlines reproduce the annotated integer-millimetre section; 1 % absorbs one
/// 1 mm rounding on any side of at least 100 mm, while the nearest pair of standard drawing units
/// (inch vs centimetre) still differ by 2.54x.
const SECTION_REL_TOL: f64 = 0.01;
/// AutoCAD's default line pitch is 5/3 of the text height; stacked lines of one mark may sit up
/// to 1.5x that default apart.
const LINE_PITCH_MAX_HEIGHTS: f64 = 2.5;
/// Stacked lines of one mark share the authored rotation; this only absorbs float round-trip.
const ROTATION_EQ_DEG: f64 = 0.01;
/// Rectangle corners: |cos| of the corner angle allowed by float round-trip of drafted geometry.
const RIGHT_ANGLE_COS_TOL: f64 = 1e-6;

/// 22G101-1 member codes: `(prefix, family)`.
const MEMBER_PREFIXES: &[(&str, &str)] = &[
    ("WKL", "beam"), ("KZL", "beam"), ("JZL", "beam"), ("KL", "beam"), ("XL", "beam"), ("LL", "beam"),
    ("L", "beam"), ("KZZ", "column"), ("KZ", "column"), ("XZ", "column"), ("LZ", "column"), ("QZ", "column"),
];

/// Annotation-level rebar marks inside a ModelSpace `measure` scope.
pub fn measure_rebar_marks(scene: &NormalizedScene, scope: &RebarMarkScope<'_>) -> Option<Value> {
    if !scene.is_model_space || crate::domain_lexicons_disabled() {
        return None;
    }
    let ents: Vec<&SceneEntity> = scene.entities.iter().filter(|e| in_scope(scene, e, scope)).collect();
    report_from_entities(&ents, scene.units.insunits_code, scene.units.to_meters)
        .and_then(|report| serde_json::to_value(report).ok())
}

fn in_scope(scene: &NormalizedScene, e: &SceneEntity, scope: &RebarMarkScope<'_>) -> bool {
    let selected = !scope.layer_set.is_empty();
    (!selected || scope.layer_set.contains(&e.layer.to_ascii_lowercase()))
        && scope.bbox.is_none_or(|b| {
            e.bbox[2] >= b[0] && e.bbox[0] <= b[2] && e.bbox[3] >= b[1] && e.bbox[1] <= b[3]
        })
        && (scope.include_occluded || !e.occluded_by_wipeout)
        && scene.layers.measure_entity(e, scope.include_nonplot, selected)
}

fn report_from_entities(ents: &[&SceneEntity], insunits: i16, to_m: Option<f64>) -> Option<RebarMarksReport> {
    let parsed: Vec<(&SceneEntity, ParsedMark)> = ents
        .iter()
        .filter(|e| !matches!(e.etype.as_str(), "DIMENSION" | "ATTDEF"))
        .filter_map(|e| parse_mark_text(e.text.as_deref()?).map(|p| (*e, p)))
        .collect();
    if parsed.is_empty() {
        return None;
    }
    let headers = member_headers(&parsed);
    let marks: Vec<RebarMark> = parsed
        .iter()
        .zip(&headers)
        .map(|((e, p), &header)| {
            let family = p
                .member
                .as_ref()
                .or_else(|| header.and_then(|j| parsed[j].1.member.as_ref()))
                .map(|m| m.family);
            let member_handle = header.map(|j| parsed[j].0.handle_hex.clone());
            build_mark(e, p, family, member_handle)
        })
        .collect();
    Some(RebarMarksReport {
        basis: BASIS,
        mark_count: marks.len(),
        degraded_count: marks.iter().filter(|m| m.degraded).count(),
        marks,
        unit_consistency: unit_consistency(ents, &parsed, insunits, to_m),
    })
}

#[derive(Debug, Clone, Default)]
struct ParsedMark {
    member: Option<RebarMember>,
    stirrups: Vec<RebarStirrup>,
    /// `(segment, group)`: `segment` counts the `;` separators before the group.
    groups: Vec<(usize, RebarBarGroup)>,
    /// A stirrup sits before the first `;` (segment 0).
    lead_stirrup: bool,
    unparsed: Vec<String>,
    reasons: Vec<&'static str>,
}

impl ParsedMark {
    fn has_bars(&self) -> bool {
        !self.stirrups.is_empty() || !self.groups.is_empty()
    }

    fn all_bars(&self) -> impl Iterator<Item = &RebarBar> {
        self.stirrups.iter().map(|s| &s.bar).chain(self.groups.iter().map(|(_, g)| &g.bar))
    }
}

enum BarItem {
    Stirrup(RebarStirrup),
    Group(RebarBarGroup),
}

struct Cursor<'a> {
    s: &'a [char],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn new(s: &'a [char]) -> Self {
        Self { s, i: 0 }
    }
    fn peek(&self) -> Option<char> {
        self.peek_at(0)
    }
    fn peek_at(&self, k: usize) -> Option<char> {
        self.s.get(self.i + k).copied()
    }
    fn eat(&mut self, c: char) -> bool {
        let hit = self.peek() == Some(c);
        self.i += usize::from(hit);
        hit
    }
    fn done(&self) -> bool {
        self.i >= self.s.len()
    }

    fn uint(&mut self) -> Option<u32> {
        let start = self.i;
        let mut v: u32 = 0;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            v = v.checked_mul(10)?.checked_add(d)?;
            self.i += 1;
        }
        (self.i > start).then_some(v)
    }

    /// `(n)` with a positive integer.
    fn paren_uint(&mut self) -> Option<u32> {
        let save = self.i;
        if self.eat('(') {
            if let Some(n) = self.uint().filter(|&n| n > 0) {
                if self.eat(')') {
                    return Some(n);
                }
            }
        }
        self.i = save;
        None
    }
}

fn normalize_char(c: char) -> char {
    match c {
        '\u{FF08}' => '(',
        '\u{FF09}' => ')',
        '\u{FF1B}' => ';',
        '\u{FF20}' => '@',
        '\u{FF0B}' => '+',
        '\u{FF0F}' => '/',
        '\u{3000}' => ' ',
        '\u{FF10}'..='\u{FF19}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}

fn is_bar_symbol(c: char) -> bool {
    matches!(
        c,
        '\u{03A6}' | '\u{03C6}' | '\u{03D5}' | '\u{0424}' | '\u{0444}' | '\u{00D8}' | '\u{00F8}'
            | '\u{2205}' | '\u{2300}'
    )
}

/// Grade class written by the rebar SHX decoder (`Φ(Ⅰ)` .. `Φ(Ⅳ)`, `Φ(R)`).
fn grade_class(c: char) -> Option<&'static str> {
    Some(match c {
        '\u{2160}' => "I",
        '\u{2161}' => "II",
        '\u{2162}' => "III",
        '\u{2163}' => "IV",
        'R' => "R",
        _ => return None,
    })
}

/// GB/T 1499.1 (6-22 mm), GB/T 1499.2 (6-50 mm) and GB/T 13788 cold-rolled (4-12 mm) diameters.
fn is_standard_diameter(d: u32) -> bool {
    matches!(d, 4..=12 | 14 | 16 | 18 | 20 | 22 | 25 | 28 | 32 | 36 | 40 | 50)
}

fn round_sig(v: f64, digits: i32) -> f64 {
    if !v.is_finite() || v == 0.0 {
        return v;
    }
    let scale = 10f64.powi(digits - 1 - v.abs().log10().floor() as i32);
    (v * scale).round() / scale
}

/// Nominal mass per metre: the GB 1499.2 table value, else `ρ·π/4·d²` at the table's precision.
fn nominal_unit_weight(d_mm: u32) -> f64 {
    GB_1499_NOMINAL_MASS
        .iter()
        .find(|(d, _)| *d == d_mm)
        .map(|(_, kg)| *kg)
        .unwrap_or_else(|| {
            let d_m = f64::from(d_mm) / 1000.0;
            round_sig(STEEL_DENSITY_KG_PER_M3 * FRAC_PI_4 * d_m * d_m, NOMINAL_MASS_SIG_DIGITS)
        })
}

fn parse_bar(c: &mut Cursor<'_>) -> Option<RebarBar> {
    let start = c.i;
    if !c.peek().is_some_and(is_bar_symbol) {
        return None;
    }
    c.i += 1;
    let mut grade = None;
    if c.peek() == Some('(') && c.peek_at(2) == Some(')') {
        if let Some(g) = c.peek_at(1).and_then(grade_class) {
            grade = Some(g);
            c.i += 3;
        }
    }
    let symbol: String = c.s[start..c.i].iter().collect();
    let Some(d) = c.uint().filter(|&d| d > 0) else {
        c.i = start;
        return None;
    };
    Some(RebarBar { symbol, grade_class: grade, diameter_mm: d, unit_weight_kg_per_m: nominal_unit_weight(d) })
}

/// `[count] bar @ s1 [(legs)] [/ s2 [(legs)]]` after `bar` was read.
fn parse_stirrup_tail(c: &mut Cursor<'_>, bar: RebarBar, count: Option<u32>, reasons: &mut Vec<&'static str>) -> Option<RebarStirrup> {
    let spacing_mm = c.uint().filter(|&s| s > 0)?;
    let legs_dense = c.paren_uint();
    let spacing_non_dense_mm = if c.eat('/') { Some(c.uint().filter(|&s| s > 0)?) } else { None };
    let legs_normal = c.paren_uint();
    if matches!((legs_dense, legs_normal), (Some(a), Some(b)) if a != b) {
        reasons.push("mixed_stirrup_legs");
    }
    Some(RebarStirrup { bar, count, spacing_mm, spacing_non_dense_mm, legs: legs_dense.or(legs_normal) })
}

/// `count bar` or `(count bar)` inside a `+` chain.
fn parse_group_term(c: &mut Cursor<'_>) -> Option<RebarBarGroup> {
    let wrapped = c.eat('(');
    let count = c.uint().filter(|&n| n > 0)?;
    let bar = parse_bar(c)?;
    if wrapped && !c.eat(')') {
        return None;
    }
    Some(RebarBarGroup { bar, count, position: None, role: wrapped.then_some("erection"), rows: None })
}

/// One whitespace-separated token made only of bar specifications, or `None`.
fn parse_bar_token(tok: &[char], reasons: &mut Vec<&'static str>) -> Option<Vec<BarItem>> {
    let mut c = Cursor::new(tok);
    let role = match (c.peek(), c.peek_at(1)) {
        (Some('G'), Some(d)) if d.is_ascii_digit() => Some("side_construction"),
        (Some('N'), Some(d)) if d.is_ascii_digit() => Some("side_torsion"),
        _ => None,
    };
    if role.is_some() {
        c.i += 1;
    }
    let mut items = Vec::new();
    // A token may open with a parenthesised erection group, so a lone `(2Φ12)` is a complete
    // top-bar entry (22G101-1 `(2Φ12);4Φ22`). Like `(…)` inside a `+` chain, this applies
    // wherever the token sits: an erection group after `;` keeps its role and gets no
    // position (`build_mark` only positions plain groups), so it never counts as a bottom bar.
    // The reversed `(2Φ12)+2Φ20` is accepted on purpose as a lenient reading of the canonical
    // `2Φ20+(2Φ12)`; each term keeps its own role either way.
    let first = if role.is_none() && c.peek() == Some('(') {
        parse_group_term(&mut c)?
    } else {
        let count = c.uint().filter(|&n| n > 0);
        let bar = parse_bar(&mut c)?;
        if c.eat('@') {
            if role.is_some() {
                return None;
            }
            items.push(BarItem::Stirrup(parse_stirrup_tail(&mut c, bar, count, reasons)?));
            return c.done().then_some(items);
        }
        RebarBarGroup { bar, count: count?, position: None, role, rows: None }
    };
    items.push(BarItem::Group(first));
    while c.eat('+') {
        let mut g = parse_group_term(&mut c)?;
        g.role = g.role.or(role);
        items.push(BarItem::Group(g));
    }
    c.done().then_some(items)
}

/// Row split such as `4/2` after `6Φ25`, accepted only when the rows add up to the count.
fn parse_rows(tok: &[char], count: u32) -> Option<Vec<u32>> {
    let mut c = Cursor::new(tok);
    let mut rows = vec![c.uint().filter(|&n| n > 0)?];
    while c.eat('/') {
        rows.push(c.uint().filter(|&n| n > 0)?);
    }
    let total = rows.iter().try_fold(0u32, |acc, &n| acc.checked_add(n))?;
    (c.done() && rows.len() >= 2 && total == count).then_some(rows)
}

fn parse_section(c: &mut Cursor<'_>) -> Option<[u32; 2]> {
    let save = c.i;
    let b = c.uint().filter(|&v| v > 0);
    let sep = c.peek().is_some_and(|ch| matches!(ch, '\u{00D7}' | 'x' | 'X' | '*'));
    if let (Some(b), true) = (b, sep) {
        c.i += 1;
        if let Some(h) = c.uint().filter(|&v| v > 0) {
            return Some([b, h]);
        }
    }
    c.i = save;
    None
}

/// Member header at the start of `tok`: `CODE n [(spans[A|B])] [b×h]`.
fn parse_member(tok: &[char]) -> Option<(RebarMember, usize)> {
    let (prefix, family) = MEMBER_PREFIXES.iter().copied().find(|(p, _)| {
        let n = p.chars().count();
        tok.len() > n
            && tok.iter().zip(p.chars()).all(|(a, b)| *a == b)
            && tok[n].is_ascii_digit()
    })?;
    let mut c = Cursor::new(tok);
    c.i = prefix.chars().count();
    c.uint()?;
    let code: String = tok[..c.i].iter().collect();
    let mut spans = None;
    let mut cantilever = None;
    if family == "beam" && c.peek() == Some('(') {
        let save = c.i;
        c.i += 1;
        let n = c.uint().filter(|&n| n > 0);
        let cant = match c.peek() {
            Some('A') => Some("one_end"),
            Some('B') => Some("both_ends"),
            _ => None,
        };
        c.i += usize::from(cant.is_some());
        if n.is_some() && c.eat(')') {
            spans = n;
            cantilever = cant;
        } else {
            c.i = save;
        }
    }
    let section_mm = parse_section(&mut c);
    let member = RebarMember { code, kind: prefix, family, spans, cantilever, section_mm };
    Some((member, c.i))
}

fn parse_mark_text(text: &str) -> Option<ParsedMark> {
    let norm: String = text.chars().map(normalize_char).collect();
    let spaced = norm.replace(';', " ; ");
    let tokens: Vec<Vec<char>> = spaced.split_whitespace().map(|t| t.chars().collect()).collect();
    let mut out = ParsedMark::default();
    let mut rest = &tokens[..];
    if let Some((first, tail)) = rest.split_first() {
        if let Some((mut member, used)) = parse_member(first) {
            rest = tail;
            let leftover = &first[used..];
            if !leftover.is_empty() {
                out.unparsed.push(leftover.iter().collect());
            } else if member.section_mm.is_none() {
                if let Some((next, tail2)) = rest.split_first() {
                    let mut c = Cursor::new(next);
                    if let Some(sec) = parse_section(&mut c).filter(|_| c.done()) {
                        member.section_mm = Some(sec);
                        rest = tail2;
                    }
                }
            }
            out.member = Some(member);
        }
    }
    let mut segment = 0usize;
    for tok in rest {
        if tok.len() == 1 && tok[0] == ';' {
            segment += 1;
            continue;
        }
        if let Some(items) = parse_bar_token(tok, &mut out.reasons) {
            for item in items {
                match item {
                    BarItem::Stirrup(s) => {
                        out.lead_stirrup |= segment == 0;
                        out.stirrups.push(s);
                    }
                    BarItem::Group(g) => out.groups.push((segment, g)),
                }
            }
            continue;
        }
        let last = out.groups.last_mut().filter(|entry| entry.1.rows.is_none());
        if let Some((_, g)) = last {
            if let Some(rows) = parse_rows(tok, g.count) {
                g.rows = Some(rows);
                continue;
            }
        }
        out.unparsed.push(tok.iter().collect());
    }
    is_anchored(&out).then_some(out)
}

/// A mark needs a member header with a span, section or bars, or one standard-diameter bar.
/// Lone labels (`L2`), pipe sizes (`Φ100`) and prose never qualify.
fn is_anchored(p: &ParsedMark) -> bool {
    let member = p.member.as_ref().is_some_and(|m| {
        m.spans.is_some() || m.section_mm.is_some() || p.has_bars()
    });
    member || p.all_bars().any(|b| is_standard_diameter(b.diameter_mm))
}

fn anchor_point(e: &SceneEntity) -> [f64; 2] {
    e.points.first().copied().unwrap_or([e.bbox[0], e.bbox[1]])
}

fn same_rotation(a: f64, b: f64) -> bool {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d) <= ROTATION_EQ_DEG
}

/// `child` sits on the next line under `parent`: aligned within one text height along the
/// baseline and at most [`LINE_PITCH_MAX_HEIGHTS`] text heights below it.
fn stacked_below(parent: &SceneEntity, child: &SceneEntity) -> Option<f64> {
    let h = parent.height;
    if !(h.is_finite() && h > 0.0)
        || parent.text_frame_mirrored != child.text_frame_mirrored
        || !same_rotation(parent.rotation_deg, child.rotation_deg)
    {
        return None;
    }
    let (p, q) = (anchor_point(parent), anchor_point(child));
    let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
    let (sin, cos) = parent.rotation_deg.to_radians().sin_cos();
    let along = dx * cos + dy * sin;
    // A reflection swaps the two sides of the baseline without changing the authored row order.
    let right = dx * sin - dy * cos;
    let below = if parent.text_frame_mirrored { -right } else { right };
    (along.abs() <= h && below > 0.0 && below <= LINE_PITCH_MAX_HEIGHTS * h).then_some(below)
}

/// For every line without its own header, the header line its stack of lines hangs from.
fn member_headers(parsed: &[(&SceneEntity, ParsedMark)]) -> Vec<Option<usize>> {
    let above: Vec<Option<usize>> = parsed
        .iter()
        .enumerate()
        .map(|(i, (e, p))| {
            if p.member.is_some() || !p.has_bars() {
                return None;
            }
            parsed
                .iter()
                .enumerate()
                .filter(|(j, (o, _))| *j != i && o.insert_handle_path == e.insert_handle_path)
                .filter_map(|(j, (o, _))| stacked_below(o, e).map(|d| (j, d)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(j, _)| j)
        })
        .collect();
    (0..parsed.len())
        .map(|i| {
            let mut cur = above[i]?;
            for _ in 0..parsed.len() {
                if parsed[cur].1.member.is_some() {
                    return Some(cur);
                }
                cur = above[cur]?;
            }
            None
        })
        .collect()
}

fn build_mark(e: &SceneEntity, p: &ParsedMark, family: Option<&'static str>, member_handle: Option<String>) -> RebarMark {
    let mut reasons = p.reasons.clone();
    let plain_count = p.groups.iter().filter(|(_, g)| g.role.is_none()).count();
    // A stirrup split off by its own `;` with top and bottom bars in the next two segments
    // (non-standard `Φ10@100(4);2Φ25;4Φ25`) shifts the top/bottom split by one segment. A single
    // segment after it (`Φ8@200(2);3Φ18`) keeps the 22G101-1 `;3Φ18` reading: bottom bars.
    let max_plain_segment = p.groups.iter().filter(|(_, g)| g.role.is_none()).map(|(s, _)| *s).max();
    let lead = usize::from(
        family == Some("beam")
            && p.lead_stirrup
            && max_plain_segment == Some(2)
            && p.groups.iter().all(|(s, _)| *s > 0),
    );
    let longitudinal = p
        .groups
        .iter()
        .map(|(segment, g)| {
            let mut g = g.clone();
            let segment = segment - lead;
            // An erection group belongs with the top bars; after `;` it is not 22G101 notation,
            // so it keeps its role without a position and asks for review.
            if family == Some("beam") && g.role == Some("erection") && segment > 0 {
                reasons.push("erection_in_bottom_segment");
            }
            if g.role.is_none() {
                // 22G101-1: `;` splits top bars (segment 0) from bottom bars (segment 1), even
                // when segment 0 holds only erection/side bars or nothing at all (`;3Φ18`).
                g.position = match family {
                    Some("beam") => match segment {
                        0 => Some("top"),
                        1 => Some("bottom"),
                        _ => {
                            reasons.push("unpaired_segment");
                            None
                        }
                    },
                    Some("column") if plain_count == 1 => Some("all"),
                    _ => None,
                };
            }
            g
        })
        .collect();
    if !p.unparsed.is_empty() {
        reasons.push("unparsed_token");
    }
    if p.all_bars().any(|b| !is_standard_diameter(b.diameter_mm)) {
        reasons.push("nonstandard_diameter");
    }
    reasons.sort_unstable();
    reasons.dedup();
    let member_handle = member_handle.filter(|_| p.member.is_none());
    let member_handle_path = member_handle.as_ref().map(|_| e.insert_handle_path.to_vec());
    RebarMark {
        handle: e.handle_hex.clone(),
        insert_handle_path: e.insert_handle_path.to_vec(),
        layer: e.layer.clone(),
        bbox: e.bbox,
        raw: e.text.clone().unwrap_or_default(),
        member: p.member.clone(),
        member_handle,
        member_handle_path,
        stirrups: p.stirrups.clone(),
        longitudinal,
        degraded: !reasons.is_empty(),
        degraded_reasons: reasons,
        unparsed_tokens: p.unparsed.clone(),
    }
}

fn rel_close(a: f64, b: f64) -> bool {
    (a - b).abs() <= SECTION_REL_TOL * a.abs().max(b.abs())
}

/// Sorted side lengths of a closed four-corner rectangle (any rotation).
fn rectangle_sides(e: &SceneEntity) -> Option<[f64; 2]> {
    if !e.closed || !matches!(e.etype.as_str(), "LWPOLYLINE" | "POLYLINE") {
        return None;
    }
    let mut pts = e.points.as_slice();
    if pts.len() == 5 && pts[0] == pts[4] {
        pts = &pts[..4];
    }
    if pts.len() != 4 {
        return None;
    }
    let edge = |k: usize| {
        let (a, b) = (pts[k], pts[(k + 1) % 4]);
        [b[0] - a[0], b[1] - a[1]]
    };
    let len = |v: [f64; 2]| v[0].hypot(v[1]);
    for k in 0..4 {
        let (u, v) = (edge(k), edge((k + 1) % 4));
        let (lu, lv) = (len(u), len(v));
        if !(lu > 0.0 && lv > 0.0) || (u[0] * v[0] + u[1] * v[1]).abs() > RIGHT_ANGLE_COS_TOL * lu * lv {
            return None;
        }
    }
    let (a, b) = (len(edge(0)), len(edge(1)));
    Some([a.min(b), a.max(b)])
}

fn bbox_gap(a: [f64; 4], b: [f64; 4]) -> f64 {
    let dx = (a[0] - b[2]).max(b[0] - a[2]).max(0.0);
    let dy = (a[1] - b[3]).max(b[1] - a[3]).max(0.0);
    dx.hypot(dy)
}

/// The unique nearby outline in the same insert instance (gap within its own long side) whose
/// sides are one common multiple of the annotated section. Ambiguous multi-candidate matches
/// return `None` rather than guessing the smallest outline.
fn pair_outline(mark: &SceneEntity, section: [u32; 2], outlines: &[(&SceneEntity, [f64; 2])]) -> Option<RebarUnitEvidence> {
    let (b, h) = (f64::from(section[0].min(section[1])), f64::from(section[0].max(section[1])));
    let mut matches = outlines.iter().filter_map(|(o, s)| {
        if o.insert_handle_path != mark.insert_handle_path {
            return None;
        }
        let (k0, k1) = (s[0] / b, s[1] / h);
        (rel_close(k0, k1) && bbox_gap(mark.bbox, o.bbox) <= s[1])
            .then_some((*o, *s, 0.5 * (k0 + k1)))
    });
    let (outline, sides, k) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(RebarUnitEvidence {
        mark_handle: mark.handle_hex.clone(),
        outline_handle: outline.handle_hex.clone(),
        section_mm: section,
        drawn_size: [crate::round_sig12(sides[0]), crate::round_sig12(sides[1])],
        cad_units_per_mm: crate::round_sig12(k),
    })
}

fn implied_insunits(to_m: f64) -> Option<&'static str> {
    (1..=24)
        .filter_map(cad_plugin_api::rule_pack::insertion_unit)
        .find(|(_, _, m)| rel_close(*m, to_m))
        .map(|(name, _, _)| name)
}

fn unit_consistency(
    ents: &[&SceneEntity],
    parsed: &[(&SceneEntity, ParsedMark)],
    header_insunits: i16,
    header_to_m: Option<f64>,
) -> Option<RebarUnitConsistency> {
    let columns: Vec<(&SceneEntity, [u32; 2])> = parsed
        .iter()
        .filter_map(|(e, p)| {
            let m = p.member.as_ref().filter(|m| m.family == "column")?;
            Some((*e, m.section_mm?))
        })
        .collect();
    if columns.is_empty() {
        return None;
    }
    let outlines: Vec<(&SceneEntity, [f64; 2])> =
        ents.iter().filter_map(|e| rectangle_sides(e).map(|s| (*e, s))).collect();
    let evidence: Vec<RebarUnitEvidence> = columns
        .iter()
        .filter_map(|(e, sec)| pair_outline(e, *sec, &outlines))
        .collect();
    let mut ks: Vec<f64> = evidence.iter().map(|ev| ev.cad_units_per_mm).collect();
    ks.sort_by(f64::total_cmp);
    let median = *ks.get(ks.len() / 2)?;
    let implied = crate::round_sig12(0.001 / median);
    let agree = ks.iter().all(|&k| rel_close(k, median));
    let status = match header_to_m {
        _ if !agree => "ambiguous_evidence",
        Some(h) if rel_close(h, implied) => "consistent",
        Some(_) => "conflict",
        None => "header_unitless",
    };
    let suggest = matches!(status, "conflict" | "header_unitless");
    let implied_unit = implied_insunits(implied);
    let message = match status {
        "conflict" => Some(format!(
            "Annotated column sections (b x h, mm) match drawn outlines at {median} drawing units per mm, i.e. {implied} m per unit ({}), conflicting with header $INSUNITS={header_insunits}; multiply lengths by {implied} and areas by {} for meters / m2.",
            implied_unit.unwrap_or("no standard unit"),
            crate::round_sig12(implied * implied),
        )),
        "ambiguous_evidence" => Some(
            "Column outlines imply different drawing units; no unit suggestion is made.".to_string(),
        ),
        _ => None,
    };
    Some(RebarUnitConsistency {
        status,
        header_insunits,
        header_scale_to_m: header_to_m,
        implied_scale_to_m: implied,
        implied_unit,
        suggested_length_scale_to_m: suggest.then_some(implied),
        suggested_area_scale_to_m2: suggest.then(|| crate::round_sig12(implied * implied)),
        evidence_count: evidence.len(),
        evidence,
        message,
    })
}

#[cfg(test)]
mod mirror_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn text(handle: &str, s: &str, at: [f64; 2], h: f64) -> SceneEntity {
        SceneEntity {
            handle_hex: handle.to_string(),
            etype: "TEXT".to_string(),
            layer: "BEAM-TAG".to_string(),
            text: Some(s.to_string()),
            points: vec![at],
            bbox: [at[0], at[1], at[0] + h * s.chars().count() as f64, at[1] + h],
            height: h,
            ..Default::default()
        }
    }

    fn rect(handle: &str, x0: f64, y0: f64, w: f64, h: f64) -> SceneEntity {
        SceneEntity {
            handle_hex: handle.to_string(),
            etype: "LWPOLYLINE".to_string(),
            layer: "COLU".to_string(),
            closed: true,
            points: vec![[x0, y0], [x0 + w, y0], [x0 + w, y0 + h], [x0, y0 + h]],
            bbox: [x0, y0, x0 + w, y0 + h],
            ..Default::default()
        }
    }

    #[test]
    fn beam_header_and_stirrup_line() {
        let p = parse_mark_text("KL4(3) 250×400").unwrap();
        let m = p.member.unwrap();
        assert_eq!((m.code.as_str(), m.kind, m.family), ("KL4", "KL", "beam"));
        assert_eq!((m.spans, m.cantilever, m.section_mm), (Some(3), None, Some([250, 400])));

        let p = parse_mark_text("Φ8@150/200(2) 4Φ22;2Φ20").unwrap();
        assert!(p.member.is_none() && p.unparsed.is_empty() && p.reasons.is_empty());
        let s = &p.stirrups[0];
        assert_eq!((s.bar.diameter_mm, s.spacing_mm, s.spacing_non_dense_mm, s.legs), (8, 150, Some(200), Some(2)));
        assert_eq!(s.bar.unit_weight_kg_per_m, 0.395);
        let g: Vec<(usize, u32, u32)> = p.groups.iter().map(|(seg, g)| (*seg, g.count, g.bar.diameter_mm)).collect();
        assert_eq!(g, vec![(0, 4, 22), (1, 2, 20)]);
        assert_eq!(p.groups[0].1.bar.unit_weight_kg_per_m, 2.98);
    }

    #[test]
    fn column_mark_and_cantilever_span() {
        let p = parse_mark_text("KZ1 600×500 23Φ22 Φ10@100/200(4)").unwrap();
        let m = p.member.as_ref().unwrap();
        assert_eq!((m.family, m.section_mm), ("column", Some([600, 500])));
        assert_eq!((p.groups[0].1.count, p.stirrups[0].legs), (23, Some(4)));
        let p = parse_mark_text("XL2(1A)250x500").unwrap();
        let m = p.member.unwrap();
        assert_eq!((m.kind, m.spans, m.cantilever, m.section_mm), ("XL", Some(1), Some("one_end"), Some([250, 500])));
        assert!(parse_mark_text("KZL1(2) 400×800").unwrap().member.is_some_and(|m| m.kind == "KZL"));
    }

    #[test]
    fn decoded_grade_side_bars_erection_and_rows() {
        let p = parse_mark_text("Φ(Ⅲ)10@100(4)/200(2) 2Φ(Ⅲ)25+(2Φ(Ⅰ)12) G4Φ12 6Φ25 4/2").unwrap();
        assert_eq!(p.stirrups[0].bar.grade_class, Some("III"));
        assert_eq!(p.reasons, vec!["mixed_stirrup_legs"]);
        let roles: Vec<Option<&str>> = p.groups.iter().map(|(_, g)| g.role).collect();
        assert_eq!(roles, vec![None, Some("erection"), Some("side_construction"), None]);
        assert_eq!(p.groups[1].1.bar.grade_class, Some("I"));
        assert_eq!(p.groups[3].1.rows, Some(vec![4, 2]));
        assert!(p.unparsed.is_empty());
    }

    #[test]
    fn fullwidth_punctuation_normalizes() {
        let p = parse_mark_text("Φ8@100/200\u{FF08}2\u{FF09} 2Φ25\u{FF1B}4Φ22").unwrap();
        assert_eq!(p.stirrups[0].legs, Some(2));
        assert_eq!(p.groups.iter().map(|(s, _)| *s).collect::<Vec<_>>(), vec![0, 1]);
    }

    #[test]
    fn prose_pipes_labels_and_grids_are_not_marks() {
        for s in [
            "C40 cover 15mm",
            "\u{6DF7}\u{51DD}\u{571F}C40",
            "Φ100 PVC",
            "DN100",
            "L2",
            "KZ1",
            "1:100",
            "A",
            "KL",
            "kl4(3) 250×400",
            "Φ@200",
            "4Φ",
        ] {
            assert!(parse_mark_text(s).is_none(), "false positive on {s:?}");
        }
    }

    #[test]
    fn lone_erection_group_is_anchored_like_a_bare_group() {
        // #1778: a header-less `(2Φ12)` is a mark on its standard diameter, exactly like `2Φ12`.
        for s in ["(2Φ12)", "2Φ12"] {
            let p = parse_mark_text(s).unwrap_or_else(|| panic!("{s:?} should be a mark"));
            assert!(p.member.is_none() && p.unparsed.is_empty(), "{s:?}");
            let got: Vec<_> = p.groups.iter().map(|(seg, g)| (*seg, g.count, g.bar.diameter_mm)).collect();
            assert_eq!(got, vec![(0, 2, 12)], "{s:?}");
        }
        assert_eq!(parse_mark_text("(2Φ12)").unwrap().groups[0].1.role, Some("erection"));
        // After `;` a parenthesised group stays an erection bar with no position, never `bottom`,
        // and the non-standard placement is flagged for review.
        let e = text("1", "", [0.0, 0.0], 1.0);
        let m = build_mark(&e, &parse_mark_text("KL1(2) 250x500 2Φ20;(2Φ12)").unwrap(), Some("beam"), None);
        let got: Vec<_> = m.longitudinal.iter().map(|g| (g.count, g.bar.diameter_mm, g.position, g.role)).collect();
        assert_eq!(got, vec![(2, 20, Some("top"), None), (2, 12, None, Some("erection"))]);
        assert_eq!(m.degraded_reasons, vec!["erection_in_bottom_segment"]);
        let m = build_mark(&e, &parse_mark_text("KL1(2) 250x500 2Φ20;4Φ22+(2Φ12)").unwrap(), Some("beam"), None);
        assert_eq!(m.degraded_reasons, vec!["erection_in_bottom_segment"]);
        // Non-standard diameters, missing counts or bars and unbalanced parentheses stay prose.
        for s in ["(2Φ100)", "(Φ12)", "(2)", "(2Φ12", "2Φ12)", "(DN100)", "(4Φ)"] {
            assert!(parse_mark_text(s).is_none(), "false positive on {s:?}");
        }
    }

    #[test]
    fn partially_understood_marks_stay_degraded() {
        let p = parse_mark_text("KL1(2) 300×700 Y500×250").unwrap();
        assert_eq!(p.unparsed, vec!["Y500×250".to_string()]);
        let e = text("1", "KL1(2) 300×700 Y500×250", [0.0, 0.0], 1.0);
        let m = build_mark(&e, &p, Some("beam"), None);
        assert!(m.degraded && m.degraded_reasons == vec!["unparsed_token"]);
        let p = parse_mark_text("KL1(2) 300×700 4Φ23").unwrap();
        let m = build_mark(&e, &p, Some("beam"), None);
        assert_eq!(m.degraded_reasons, vec!["nonstandard_diameter"]);
        let p = parse_mark_text("2Φ25;4Φ22;2Φ20").unwrap();
        assert!(build_mark(&e, &p, Some("beam"), None).degraded_reasons.contains(&"unpaired_segment"));
    }

    #[test]
    fn semicolon_fixes_top_and_bottom_without_plain_top_bars() {
        // #1770: a lone erection group, a leading `;` or side bars before `;` must not pull
        // the bottom bars after `;` up to `top`.
        let e = text("1", "", [0.0, 0.0], 1.0);
        let cases: [(&str, Vec<(u32, u32, Option<&str>, Option<&str>)>); 4] = [
            ("KL1(2) 250x500 Φ8@100/200(2) (2Φ12);4Φ22", vec![(2, 12, None, Some("erection")), (4, 22, Some("bottom"), None)]),
            ("L2(1) 200x400 Φ8@200(2) ;3Φ18", vec![(3, 18, Some("bottom"), None)]),
            ("KL5(2) 250x500 G4Φ12;4Φ22", vec![(4, 12, None, Some("side_construction")), (4, 22, Some("bottom"), None)]),
            ("KL9(2) 250x500 2Φ20+(2Φ12);4Φ22", vec![(2, 20, Some("top"), None), (2, 12, None, Some("erection")), (4, 22, Some("bottom"), None)]),
        ];
        for (s, want) in cases {
            let p = parse_mark_text(s).unwrap();
            let m = build_mark(&e, &p, Some("beam"), None);
            assert!(!m.degraded, "{s:?}: {:?} {:?}", m.degraded_reasons, m.unparsed_tokens);
            let got: Vec<_> = m.longitudinal.iter().map(|g| (g.count, g.bar.diameter_mm, g.position, g.role)).collect();
            assert_eq!(got, want, "{s:?}");
        }
        // A stirrup split off by its own `;` shifts the split only when two segments follow it.
        let shifted: [(&str, Vec<(u32, u32, Option<&str>, Option<&str>)>); 3] = [
            ("KL3(2) 300x700 Φ10@100(4);2Φ25;4Φ25", vec![(2, 25, Some("top"), None), (4, 25, Some("bottom"), None)]),
            ("KL3(2) 300x700 Φ10@100(4);(2Φ12);4Φ25", vec![(2, 12, None, Some("erection")), (4, 25, Some("bottom"), None)]),
            ("L2(1) 200x400 Φ8@200(2);3Φ18", vec![(3, 18, Some("bottom"), None)]),
        ];
        for (s, want) in shifted {
            let m = build_mark(&e, &parse_mark_text(s).unwrap(), Some("beam"), None);
            assert!(!m.degraded, "{s:?}: {:?}", m.degraded_reasons);
            let got: Vec<_> = m.longitudinal.iter().map(|g| (g.count, g.bar.diameter_mm, g.position, g.role)).collect();
            assert_eq!(got, want, "{s:?}");
        }
        // Without a lead stirrup, or with bars before the first `;`, a third segment stays unpaired.
        for s in ["KL3(2) 300x700 ;2Φ25;4Φ25", "KL3(2) 300x700 Φ10@100(4) 2Φ20;2Φ25;4Φ25", "KL3(2) 300x700 Φ10@100(4);2Φ25;4Φ25;2Φ20"] {
            let m = build_mark(&e, &parse_mark_text(s).unwrap(), Some("beam"), None);
            assert!(m.degraded_reasons.contains(&"unpaired_segment"), "{s:?}: {:?}", m.degraded_reasons);
        }
        // The reversed `(2Φ12)+2Φ20` is tolerated on purpose; canonical 22G101 is `2Φ20+(2Φ12)`.
        let p = parse_mark_text("(2Φ12)+2Φ20;4Φ22").unwrap();
        let roles: Vec<_> = p.groups.iter().map(|(seg, g)| (*seg, g.role)).collect();
        assert_eq!(roles, vec![(0, Some("erection")), (0, None), (1, None)]);
        // Malformed parentheses stay unparsed rather than turning into bars.
        for s in ["KL1(2) 250x500 (2Φ12", "KL1(2) 250x500 (Φ12)", "KL1(2) 250x500 (2Φ12)@100"] {
            assert_eq!(parse_mark_text(s).unwrap().unparsed.len(), 1, "{s:?}");
        }
    }

    #[test]
    fn nominal_mass_matches_gb_t_1499_2_table() {
        for (d, kg) in [(8, 0.395), (22, 2.98), (40, 9.87), (50, 15.42)] {
            assert_eq!(nominal_unit_weight(d), kg, "d={d}");
        }
        // GB/T 13788 cold-rolled 5 mm: 7850 * pi/4 * 0.005^2 = 0.1541 kg/m.
        assert_eq!(nominal_unit_weight(5), 0.154);
        assert_eq!(nominal_unit_weight(7), 0.302);
    }

    #[test]
    fn stacked_lines_inherit_beam_positions() {
        let h = text("AB", "KL4(3) 250×400", [680.0, 2101.2], 0.4);
        let l = text("AC", "Φ8@150/200(2) 4Φ22;2Φ20", [680.0, 2100.6], 0.4);
        let far = text("AD", "2Φ25", [680.0, 2090.0], 0.4);
        let ents = [&h, &l, &far];
        let r = report_from_entities(&ents, 4, Some(0.001)).unwrap();
        assert_eq!(r.mark_count, 3);
        let line = &r.marks[1];
        assert_eq!(line.member_handle.as_deref(), Some("AB"));
        let pos: Vec<Option<&str>> = line.longitudinal.iter().map(|g| g.position).collect();
        assert_eq!(pos, vec![Some("top"), Some("bottom")]);
        assert!(r.marks[2].member_handle.is_none() && r.marks[2].longitudinal[0].position.is_none());
        assert!(r.unit_consistency.is_none());
    }

    #[test]
    fn column_outlines_flag_meter_header_on_mm_geometry() {
        let kz1 = text("AE", "KZ1 600×500 23Φ22 Φ10@100/200(4)", [300.0, 851.0], 0.35);
        let kz2 = text("B0", "KZ2 500×700 19Φ16 Φ8@100/150(4)", [950.0, 951.0], 0.35);
        let o1 = rect("AD", 300.0, 350.0, 600.0, 500.0);
        let o2 = rect("AF", 950.0, 250.0, 500.0, 700.0);
        let ents = [&kz1, &kz2, &o1, &o2];
        let u = report_from_entities(&ents, 6, Some(1.0)).unwrap().unit_consistency.unwrap();
        assert_eq!((u.status, u.implied_unit, u.evidence_count), ("conflict", Some("Millimeters"), 2));
        assert_eq!(u.suggested_length_scale_to_m, Some(0.001));
        assert_eq!(u.suggested_area_scale_to_m2, Some(1e-6));
        assert_eq!(u.evidence[0].outline_handle, "AD");
        assert_eq!(u.evidence[1].outline_handle, "AF");
        let ok = report_from_entities(&ents, 4, Some(0.001)).unwrap().unit_consistency.unwrap();
        assert_eq!(ok.status, "consistent");
        assert!(ok.suggested_length_scale_to_m.is_none() && ok.message.is_none());
    }

    #[test]
    fn unit_check_rejects_mismatched_shapes_and_mixed_scales() {
        let kz1 = text("AE", "KZ1 600×500", [300.0, 851.0], 0.35);
        let wrong = rect("R1", 300.0, 350.0, 600.0, 600.0);
        assert!(report_from_entities(&[&kz1, &wrong], 6, Some(1.0)).unwrap().unit_consistency.is_none());
        let kz2 = text("B0", "KZ2 500×700", [950.0, 951.0], 0.35);
        let o1 = rect("AD", 300.0, 350.0, 600.0, 500.0);
        let scaled = rect("AF", 950.0, 880.0, 50.0, 70.0);
        let u = report_from_entities(&[&kz1, &kz2, &o1, &scaled], 6, Some(1.0))
            .unwrap()
            .unit_consistency
            .unwrap();
        assert_eq!(u.status, "ambiguous_evidence");
        assert!(u.suggested_length_scale_to_m.is_none());
    }

    #[test]
    fn no_marks_no_report() {
        let a = text("1", "\u{5DE5}\u{7A0B}\u{540D}\u{79F0} 1:100", [0.0, 0.0], 0.5);
        let g = text("2", "3", [0.0, 5.0], 0.35);
        assert!(report_from_entities(&[&a, &g], 6, Some(1.0)).is_none());
    }

    #[test]
    fn parse_rows_rejects_u32_overflow() {
        let tok: Vec<char> = "4294967295/1".chars().collect();
        assert_eq!(parse_rows(&tok, 0), None);
    }

    #[test]
    fn cross_instance_headers_and_outlines_do_not_pair() {
        let mut hdr = text("H1", "KL1(1) 250x400", [0.0, 10.0], 0.35);
        hdr.insert_handle_path = vec!["INS1".to_string()].into();
        let mut line = text("L1", "4Φ22", [0.0, 9.4], 0.35);
        line.insert_handle_path = vec!["INS2".to_string()].into();
        let rep = report_from_entities(&[&hdr, &line], 4, Some(0.001)).unwrap();
        let bar_mark = rep.marks.iter().find(|m| m.handle == "L1").unwrap();
        assert!(bar_mark.member_handle.is_none());
        assert!(bar_mark.member_handle_path.is_none());

        let mut kz = text("K1", "KZ1 600×500", [300.0, 851.0], 0.35);
        kz.insert_handle_path = vec!["INS1".to_string()].into();
        let mut foreign_outline = rect("O1", 300.0, 350.0, 600.0, 500.0);
        foreign_outline.insert_handle_path = vec!["INS2".to_string()].into();
        assert!(report_from_entities(&[&kz, &foreign_outline], 6, Some(1.0))
            .unwrap()
            .unit_consistency
            .is_none());

        // Ambiguous: two outlines in the same instance match KZ1's section -> no unit guess.
        let mut same_a = rect("OA", 300.0, 350.0, 600.0, 500.0);
        same_a.insert_handle_path = vec!["INS1".to_string()].into();
        let mut same_b = rect("OB", 300.0, 800.0, 60.0, 50.0);
        same_b.insert_handle_path = vec!["INS1".to_string()].into();
        assert!(report_from_entities(&[&kz, &same_a, &same_b], 6, Some(1.0))
            .unwrap()
            .unit_consistency
            .is_none());
    }
}
