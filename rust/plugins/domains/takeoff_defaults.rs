//! Ablatable default AEC takeoff rules & 4-tier entity role classification.
//!
//! Governance contract (`docs/heuristic_governance.md`):
//! 1. **Tier 1 (`RulePack`)** — User/project/industry `.toml`/`.json` rules (`semantic_layers`,
//!    `takeoff.room_closure`, `takeoff.schedule_schemas`, `takeoff.counting_rules`) ALWAYS win.
//! 2. **Tier 2 (`CustomObjectEnabler`)** — Native decoded vendor objects (TArch / AcadArch)
//!    carry authoritative semantic types directly.
//! 3. **Tier 3 (Pure Geometry & CAD Structure)** — `AxisGrid` geometric lines, `grid_tables` /
//!    `native_tables` bounding boxes, `CENTER`/`DASHDOT` linetypes, parallel wall pairs, and
//!    door swing arcs operate with ZERO lexicons even when `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`.
//! 4. **Tier 4 (Ablatable Default Lexicons)** — Multilingual fallback keywords gated strictly
//!    by `!crate::domain_lexicons_disabled()` with `rule_telemetry::record_hit` instrumentation.

use crate::domains::aec::AxisGrid;
use cad_plugin_api::{
    CountingRule, RoomClosureRules, RulePack, ScheduleSchemaRule, SymbolTakeoffRules,
};

/// Semantic role assigned to a CAD scene entity during room-topology extraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityRole {
    /// Confirmed structural/partition wall stroke (RulePack or explicit wall layer).
    ExplicitWall,
    /// Door leaf / window frame / opening geometry (provides bridge corroboration, not wall).
    OpeningHint,
    /// Structural column / shaft obstacle (forms subtracted interior islands + column-pocket hints).
    ColumnObstacle,
    /// Structural axis / construction gridline (excluded from wall topology).
    AxisGridline,
    /// Non-wall annotation / furniture / border / schedule geometry (excluded from wall topology).
    NonWall,
    /// Unclassified candidate geometry (may participate in geometric double-line wall pair detection).
    Candidate,
}

/// Resolve effective [`RoomClosureRules`] from `pack.takeoff.room_closure`, falling back
/// to physically-anchored ISO/GB defaults (`wall 60..500mm`, `door 500..2600mm`, etc.).
pub fn effective_room_closure_rules(pack: Option<&RulePack>) -> RoomClosureRules {
    pack.and_then(|p| p.takeoff.room_closure.clone())
        .unwrap_or_default()
}

/// Resolve effective [`SymbolTakeoffRules`] from `pack.takeoff.symbol_takeoff`.
pub fn effective_symbol_takeoff_rules(pack: Option<&RulePack>) -> SymbolTakeoffRules {
    pack.and_then(|p| p.takeoff.symbol_takeoff.clone())
        .unwrap_or_default()
}

/// Built-in default multilingual room-area & capacity schedule schema (Tier 4, ablatable).
pub fn default_schedule_schemas() -> Vec<ScheduleSchemaRule> {
    if crate::domain_lexicons_disabled() {
        return Vec::new();
    }
    vec![ScheduleSchemaRule {
        id: Some("default_aec_room_schedule".to_string()),
        code_headers: vec![
            "room",
            "rooms",
            "no",
            "no.",
            "num",
            "room no",
            "room no.",
            "room id",
            "space",
            "code",
            "explication",
            "房间",
            "室号",
            "房号",
            "编号",
            "空间",
            "功能",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        name_headers: vec![
            "name", "desc", "title", "use", "function", "名称", "用途", "说明",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        area_headers: vec!["area", "m²", "m2", "sqm", "sq.m", "㎡", "面积"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        capacity_headers: vec![
            "seat", "person", "occupan", "capacity", "chair", "座位", "座数", "人数", "定员",
            "容量",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        summary_row_tokens: vec![
            "total", "subtotal", "sum", "合计", "总计", "小计", "汇总",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        inline_capacity_suffixes: vec![
            "person", "people", "seat", "chair", "pax", "guest", "diner", "座", "个座", "人",
            "位座", "席",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        inline_capacity_prefixes: vec![
            "定员",
            "座位数",
            "座位数:",
            "座位数：",
            "容纳",
            "人数",
            "人数:",
            "人数：",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
    }]
}

/// Resolve active schedule schemas: RulePack schemas first, supplemented by ablatable defaults.
pub fn effective_schedule_schemas(pack: Option<&RulePack>) -> Vec<ScheduleSchemaRule> {
    let mut schemas = pack
        .map(|p| p.takeoff.schedule_schemas.clone())
        .unwrap_or_default();
    if schemas.is_empty() {
        schemas = default_schedule_schemas();
    }
    schemas
}

/// Built-in default seat/chair block counting rule (Tier 4, ablatable).
pub fn default_seat_counting_rules() -> Vec<CountingRule> {
    if crate::domain_lexicons_disabled() {
        return Vec::new();
    }
    vec![CountingRule {
        category: "seat".to_string(),
        include_block_tokens: vec!["chair", "stool", "seat", "bench", "椅", "座位"]
            .into_iter()
            .map(str::to_string)
            .collect(),
        exclude_block_tokens: vec![
            "wheelchair",
            "插座",
            "底座",
            "支座",
            "基座",
            "井座",
            "管座",
        ]
        .into_iter()
        .map(str::to_string)
        .collect(),
        block_regex: None,
        layer_regex: None,
    }]
}

/// Resolve active counting rules for a given semantic category (e.g. `"seat"`):
/// `RulePack.takeoff.counting_rules` takes full precedence over ablatable defaults.
pub fn effective_counting_rules(pack: Option<&RulePack>, category: &str) -> Vec<CountingRule> {
    let from_pack: Vec<CountingRule> = pack
        .map(|p| {
            p.takeoff
                .counting_rules
                .iter()
                .filter(|r| r.category.eq_ignore_ascii_case(category))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !from_pack.is_empty() {
        return from_pack;
    }
    if category.eq_ignore_ascii_case("seat") {
        default_seat_counting_rules()
    } else {
        Vec::new()
    }
}

/// Pure CAD-property check (Tier 3, zero lexicon): returns `true` for standard CAD axis/center
/// linetypes (`CENTER*`, `DASHDOT*`, `AXIS*`, `ISO08W*`, `ISO04W*`).
pub fn is_axis_cad_linetype(linetype: Option<&str>) -> bool {
    let Some(lt) = linetype.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let up = lt.to_ascii_uppercase();
    up.contains("CENTER")
        || up.contains("DASHDOT")
        || up.starts_with("ACAD_ISO04")
        || up.starts_with("ACAD_ISO08")
        || up.starts_with("ISO04")
        || up.starts_with("ISO08")
}

/// Pure geometric check (Tier 3, zero lexicon): returns `true` if segment `(a, b)` lies
/// collinearly along any detected structural gridline in `AxisGrid`.
pub fn is_segment_on_axis_grid(a: [f64; 2], b: [f64; 2], grid: &AxisGrid, tol: f64) -> bool {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len <= tol {
        return false;
    }
    let ux = dx / len;
    let uy = dy / len;
    // Vertical axes (`x = coord`, span `[y0, y1]`)
    if ux.abs() <= 0.05 {
        let mid_x = 0.5 * (a[0] + b[0]);
        let y_lo = a[1].min(b[1]);
        let y_hi = a[1].max(b[1]);
        for ax in &grid.x_axes {
            if (mid_x - ax.coord).abs() <= tol
                && (a[0] - ax.coord).abs() <= tol
                && (b[0] - ax.coord).abs() <= tol
                && y_hi >= ax.span[0] - tol
                && y_lo <= ax.span[1] + tol
            {
                return true;
            }
        }
    }
    // Horizontal axes (`y = coord`, span `[x0, x1]`)
    if uy.abs() <= 0.05 {
        let mid_y = 0.5 * (a[1] + b[1]);
        let x_lo = a[0].min(b[0]);
        let x_hi = a[0].max(b[0]);
        for ax in &grid.y_axes {
            if (mid_y - ax.coord).abs() <= tol
                && (a[1] - ax.coord).abs() <= tol
                && (b[1] - ax.coord).abs() <= tol
                && x_hi >= ax.span[0] - tol
                && x_lo <= ax.span[1] + tol
            {
                return true;
            }
        }
    }
    // Oblique axes
    for oa in &grid.oblique_axes {
        let rad = oa.angle_deg.to_radians();
        let ox = rad.cos();
        let oy = rad.sin();
        if (ux * ox + uy * oy).abs() >= 0.995 {
            // Normal vector (-oy, ox)
            let nx = -oy;
            let ny = ox;
            let da = ((a[0] - oa.p0[0]) * nx + (a[1] - oa.p0[1]) * ny).abs();
            let db = ((b[0] - oa.p0[0]) * nx + (b[1] - oa.p0[1]) * ny).abs();
            if da <= tol && db <= tol {
                return true;
            }
        }
    }
    false
}

/// Pure geometric check (Tier 3, zero lexicon): returns `true` when BOTH endpoints of `(a, b)`
/// fall inside any excluded table/legend bounding box (padded by 2% of box span).
pub fn is_segment_in_excluded_box(a: [f64; 2], b: [f64; 2], boxes: &[[f64; 4]]) -> bool {
    boxes.iter().any(|bb| {
        let pad = (bb[2] - bb[0]).abs().max((bb[3] - bb[1]).abs()) * 0.02;
        a[0] >= bb[0] - pad
            && a[0] <= bb[2] + pad
            && a[1] >= bb[1] - pad
            && a[1] <= bb[3] + pad
            && b[0] >= bb[0] - pad
            && b[0] <= bb[2] + pad
            && b[1] >= bb[1] - pad
            && b[1] <= bb[3] + pad
    })
}

/// What an opening name says it is. `Generic` when it names an opening without saying which
/// kind, or names both (`门窗`, `DOOR_WINDOW`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpeningNameKind {
    Door,
    Window,
    Generic,
}

/// Tier-4 ablatable opening-name classifier (layer or block name).
pub fn is_opening_name_lexicon(name: &str) -> bool {
    opening_name_kind(name).is_some()
}

/// Tier-4 ablatable opening-name classifier that also keeps the door/window reading (#1342):
/// `门`/DOOR/MEN/GATE/M·/FM·/LM· codes are doors, `窗`/WIN/WINDOW/CHUANG/C·/TC· codes are windows.
/// Counts one `opening_name_*` telemetry hit per call that matches.
pub fn opening_name_kind(name: &str) -> Option<OpeningNameKind> {
    let (kind, rule) = read_opening_name(name)?;
    crate::rule_telemetry::record_hit(rule);
    Some(kind)
}

/// [`opening_name_kind`] without the telemetry hit: the kind and the rule that matched.
/// For re-reading a name whose opening decision was already counted, so the Tier-4 ablation
/// counts each decision once.
pub fn read_opening_name(name: &str) -> Option<(OpeningNameKind, &'static str)> {
    if crate::domain_lexicons_disabled() {
        return None;
    }
    let (mut door, mut window) = (false, false);
    let mut hit: Option<&'static str> = None;
    if name.contains('门') || name.contains('窗') {
        door = name.contains('门');
        window = name.contains('窗');
        hit = Some("takeoff_defaults.opening_name_cjk");
    } else {
        let up = name.to_ascii_uppercase();
        for tok in up
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
        {
            let is_prefix_digits = |prefix: &str| {
                tok.strip_prefix(prefix)
                    .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
            };
            let is_tarch_lib = |prefix: &str| {
                tok.strip_prefix(prefix)
                    .is_some_and(|rest| matches!(rest, "" | "2D" | "3D"))
            };
            let word = match tok {
                "DOOR" | "DOORS" | "MEN" | "GATE" => Some(OpeningNameKind::Door),
                "WIN" | "WINDOW" | "WINDOWS" | "CHUANG" => Some(OpeningNameKind::Window),
                "OPENING" | "OPENINGS" | "SHUTTER" => Some(OpeningNameKind::Generic),
                _ if is_prefix_digits("DOOR") => Some(OpeningNameKind::Door),
                _ if is_prefix_digits("WINDOW") => Some(OpeningNameKind::Window),
                // TArch door/window library blocks (`$DorLib2D$00000001`, `$WinLib2D$…`):
                // exported TArch doors sit on the `WINDOW` layer, so the block name has to
                // say door before the layer is read (#1359 review).
                _ if is_tarch_lib("DORLIB") => Some(OpeningNameKind::Door),
                _ if is_tarch_lib("WINLIB") => Some(OpeningNameKind::Window),
                _ if is_prefix_digits("OPENING") => Some(OpeningNameKind::Generic),
                _ => None,
            };
            let (kind, label) = match word {
                Some(k) => (Some(k), "takeoff_defaults.opening_name_en"),
                None => (opening_code_kind(tok), "takeoff_defaults.opening_name_code"),
            };
            match kind {
                Some(OpeningNameKind::Door) => door = true,
                Some(OpeningNameKind::Window) => window = true,
                Some(OpeningNameKind::Generic) => {}
                None => continue,
            }
            if hit.is_none() {
                hit = Some(label);
            }
        }
    }
    let kind = match (door, window) {
        (true, false) => OpeningNameKind::Door,
        (false, true) => OpeningNameKind::Window,
        _ => OpeningNameKind::Generic,
    };
    Some((kind, hit?))
}

/// How the opening-name lexicon reads one block insert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InsertOpeningReading {
    /// The insert is an opening block.
    pub is_opening: bool,
    /// Door or window when a name says which: the block name first, the insert layer only
    /// when every block name is generic. `Generic` when no name says which.
    pub kind: Option<OpeningNameKind>,
    /// `kind` came from the insert layer, not a block name. A layer reading is weak: TArch
    /// puts doors on its `WINDOW` layer too, so a layer-only window must not veto door
    /// evidence (#1359 review).
    pub kind_from_layer: bool,
    /// The one telemetry hit this insert still owes: the block-name rule that made it an
    /// opening, `None` when the entity role already decided (and counted) it.
    pub rule: Option<&'static str>,
}

/// Reads an insert's block names and layer once each (#1342, #1359 review). `role_is_opening`
/// is the role `classify_entity_role` gave the insert from its layer and effective block name;
/// the raw and canonical block names make an opening only when that role did not.
pub fn read_insert_opening(
    role_is_opening: bool,
    block_name: &str,
    canonical_block: Option<&str>,
    layer: &str,
) -> InsertOpeningReading {
    let raw = read_opening_name(block_name);
    let canon = canonical_block.and_then(read_opening_name);
    let rule = if role_is_opening {
        None
    } else {
        raw.or(canon).map(|(_, r)| r)
    };
    let is_opening = role_is_opening || rule.is_some();
    if !is_opening {
        return InsertOpeningReading { is_opening, kind: None, kind_from_layer: false, rule };
    }
    // The effective (canonical) name speaks first, then the raw name, then the insert layer.
    let eff = if canonical_block.is_some() { canon } else { raw };
    let says = |r: Option<(OpeningNameKind, &'static str)>| {
        r.map(|(k, _)| k).filter(|k| *k != OpeningNameKind::Generic)
    };
    let by_name = says(eff).or_else(|| says(raw));
    let by_layer = if by_name.is_none() { says(read_opening_name(layer)) } else { None };
    let kind = by_name.or(by_layer).unwrap_or(OpeningNameKind::Generic);
    InsertOpeningReading { is_opening, kind: Some(kind), kind_from_layer: by_layer.is_some(), rule }
}

/// Door/window schedule codes (`M0921`, `C1515`, `FM1021`, `LM2430`, `TC1518`).
fn opening_code_kind(tok: &str) -> Option<OpeningNameKind> {
    let b = tok.as_bytes();
    if b.len() < 4 || b.len() > 8 {
        return None;
    }
    if b[1].is_ascii_digit() {
        return match b[0] {
            b'M' => Some(OpeningNameKind::Door),
            b'C' => Some(OpeningNameKind::Window),
            _ => None,
        };
    }
    if b.len() >= 5 && b[2].is_ascii_digit() {
        return match &tok[..2] {
            "FM" | "LM" => Some(OpeningNameKind::Door),
            "TC" => Some(OpeningNameKind::Window),
            _ => None,
        };
    }
    None
}

fn is_explicit_wall_layer_lexicon(layer: &str) -> bool {
    if crate::domain_lexicons_disabled() {
        return false;
    }
    let up = layer.to_ascii_uppercase();
    let hit = up.contains("WALL") || layer.contains('墙') || up.contains("A-WA") || up.contains("S-WA");
    if hit {
        crate::rule_telemetry::record_hit("aec_rooms.explicit_wall_layer");
    }
    hit
}

fn is_column_or_shaft_layer_lexicon(layer: &str) -> bool {
    if crate::domain_lexicons_disabled() {
        return false;
    }
    let up = layer.to_ascii_uppercase();
    // A duct or air terminal is not a structural penetration. Require an
    // explicit shaft/column token or an overriding project rule.
    let hit = up.split(|c: char| !c.is_ascii_alphabetic()).any(|word| {
        matches!(
            word,
            "COL" | "COLS" | "COLU" | "COLUMN" | "COLUMNS" | "PILLAR" | "PILLARS" | "SHAFT" | "SHAFTS"
        )
    })
        || layer.contains('柱')
        || layer.contains("管井")
        || layer.contains("风井");
    if hit {
        crate::rule_telemetry::record_hit("aec_rooms.column_or_shaft_island");
    }
    hit
}

fn is_non_wall_layer_lexicon(layer: &str) -> bool {
    if crate::domain_lexicons_disabled() {
        return false;
    }
    let up = layer.to_ascii_uppercase();
    let hit = up.split(|c: char| !c.is_ascii_alphabetic()).any(|word| matches!(word, "DUCT" | "DUCTS"))
        || up.contains("AXIS")
        || up.contains("AXES")
        || up.contains("GRID")
        || up.contains("DOTE")
        || up.contains("DIM")
        || up.contains("TEXT")
        || up.contains("ANNO")
        || up.contains("FURN")
        || up.contains("DOOR")
        || up.contains("WIND")
        || up.contains("HATCH")
        || up.contains("DEFPOINTS")
        || up.contains("TITLE")
        || up.contains("BORDER")
        || up.contains("FRAME")
        || up.contains("ELEV")
        || up.contains("SYM")
        || up.contains("TABLE")
        || up.contains("SCHED")
        || layer.contains('轴')
        || layer.contains("标注")
        || layer.contains("尺寸")
        || layer.contains("文字")
        || layer.contains("家具")
        || layer.contains("门窗")
        || layer.contains("填充")
        || layer.contains("图框")
        || layer.contains("标高")
        || layer.contains("明细")
        || layer.contains("附表")
        || layer.contains("图例");
    if hit {
        crate::rule_telemetry::record_hit("aec_rooms.non_wall_layer_excluded");
    }
    hit
}

/// Four-tier cascade entity role classifier:
/// 1. `RulePack.semantic_layers` (explicit user / industry plugin rule — ALWAYS wins).
/// 2. Pure CAD-property structural signals (`CENTER`/`DASHDOT` linetype -> `AxisGridline`).
/// 3. Ablatable default layer/block lexicons (disabled cleanly when `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`).
pub fn classify_entity_role(
    pack: Option<&RulePack>,
    layer: &str,
    aci_color: Option<i16>,
    lineweight_mm: Option<f64>,
    linetype: Option<&str>,
    block_name: Option<&str>,
    in_opening_block: bool,
) -> EntityRole {
    // Tier 1: Explicit RulePack `[semantic_layers]` mapping
    if let Some(p) = pack {
        if let Some(sem) = crate::rule_pack_ctx::resolve_semantic_layer(
            p,
            layer,
            aci_color,
            lineweight_mm,
            linetype,
            block_name,
        ) {
            let s = sem.trim().to_ascii_lowercase();
            match s.as_str() {
                "wall" | "walls" | "partition" => {
                    crate::rule_telemetry::record_hit("aec_rooms.semantic_layer_wall_override");
                    return EntityRole::ExplicitWall;
                }
                "opening" | "openings" | "door" | "doors" | "window" | "windows" => {
                    crate::rule_telemetry::record_hit("takeoff_defaults.semantic_layer_opening");
                    return EntityRole::OpeningHint;
                }
                "column" | "columns" | "pillar" | "shaft" | "core_obstacle" => {
                    crate::rule_telemetry::record_hit("takeoff_defaults.semantic_layer_column");
                    return EntityRole::ColumnObstacle;
                }
                "axis" | "axes" | "grid" | "gridline" => {
                    crate::rule_telemetry::record_hit("takeoff_defaults.semantic_layer_axis");
                    return EntityRole::AxisGridline;
                }
                "symbol" | "door_swing" | "door_swing_symbol" => {
                    crate::rule_telemetry::record_hit("takeoff_defaults.semantic_layer_symbol");
                    return EntityRole::NonWall;
                }
                "non_wall" | "ignore" | "furniture" | "table" | "schedule" | "annotation"
                | "dim" | "text" | "border" | "joint" => {
                    crate::rule_telemetry::record_hit("takeoff_defaults.semantic_layer_non_wall");
                    return EntityRole::NonWall;
                }
                _ => {}
            }
        }
    }

    // Tier 3 (CAD format-standard property, zero lexicon): standard center/axis linetypes
    if is_axis_cad_linetype(linetype) {
        return EntityRole::AxisGridline;
    }

    // Tier 4: Ablatable default lexicons (returns `Candidate` cleanly when lexicons disabled)
    if is_column_or_shaft_layer_lexicon(layer) {
        return EntityRole::ColumnObstacle;
    }
    if is_explicit_wall_layer_lexicon(layer) {
        return EntityRole::ExplicitWall;
    }
    if in_opening_block
        || is_opening_name_lexicon(layer)
        || block_name.is_some_and(is_opening_name_lexicon)
    {
        return EntityRole::OpeningHint;
    }
    if is_non_wall_layer_lexicon(layer) {
        return EntityRole::NonWall;
    }

    EntityRole::Candidate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colu_layer_matches_whole_words_after_explicit_rules_and_axes() {
        let role = |layer| classify_entity_role(None, layer, None, None, None, None, false);
        for layer in ["COLU", "S-COLU", "colu_hatch", "S-COLU-1"] {
            assert_eq!(role(layer), EntityRole::ColumnObstacle, "{layer}");
        }
        for layer in ["COLOR", "COLUMNIST", "COLUMBIA", "MYCOLU"] {
            assert_ne!(role(layer), EntityRole::ColumnObstacle, "{layer}");
        }
        assert_eq!(
            classify_entity_role(None, "S-COLU", None, None, Some("CENTER2"), None, false),
            EntityRole::AxisGridline
        );
        let pack = RulePack::from_toml_str("[[semantic_layers.wall]]\nlayer = 'S-COLU'")
            .expect("valid pack");
        assert_eq!(
            classify_entity_role(Some(&pack), "S-COLU", None, None, None, None, false),
            EntityRole::ExplicitWall
        );
    }

    #[test]
    fn test_classify_entity_role_tier_priority_and_one_pos_three_neg() {
        // Tier 1: RulePack overrides everything (including 0-layer by lineweight/color & Axis linetype)
        let pack = RulePack::from_toml_str(
            r#"
[[semantic_layers.wall]]
layer = "0"
min_lineweight_mm = 0.45
max_lineweight_mm = 0.60

[[semantic_layers.axis]]
layer_regex = "^CUSTOM-GRID$"

[[semantic_layers.opening]]
block_regex = "^TUR_.*"
"#,
        )
        .expect("valid pack");

        assert_eq!(
            classify_entity_role(Some(&pack), "0", None, Some(0.50), None, None, false),
            EntityRole::ExplicitWall
        );
        assert_eq!(
            classify_entity_role(Some(&pack), "0", None, Some(0.13), None, None, false),
            EntityRole::Candidate
        );
        assert_eq!(
            classify_entity_role(Some(&pack), "CUSTOM-GRID", None, None, None, None, false),
            EntityRole::AxisGridline
        );
        assert_eq!(
            classify_entity_role(Some(&pack), "0", None, None, None, Some("TUR_900"), false),
            EntityRole::OpeningHint
        );

        // Tier 3 (pure CAD property, zero lexicon): CENTER / DASHDOT linetypes -> AxisGridline
        assert_eq!(
            classify_entity_role(None, "0", None, None, Some("CENTER2"), None, false),
            EntityRole::AxisGridline
        );
        assert_eq!(
            classify_entity_role(None, "0", None, None, Some("ACAD_ISO04W100"), None, false),
            EntityRole::AxisGridline
        );

        // Opening name lexicon: 1 positive + 3 negative false-positive guards
        assert!(is_opening_name_lexicon("A-DOOR-M0921"));
        assert!(!is_opening_name_lexicon("APARTMENT_PLAN"));
        assert!(!is_opening_name_lexicon("BASEMENT_DIMENSION"));
        assert!(!is_opening_name_lexicon("VIEWING_ELEMENT"));
    }

    #[test]
    fn opening_name_kind_tells_doors_from_windows() {
        use OpeningNameKind::{Door, Generic, Window};
        for (name, want) in [
            ("M0921", Some(Door)),
            ("A-DOOR-M0921", Some(Door)),
            ("FM1021", Some(Door)),
            ("LM2430", Some(Door)),
            ("木门", Some(Door)),
            ("C0615", Some(Window)),
            ("TC1518", Some(Window)),
            ("WINDOW_A", Some(Window)),
            ("推拉窗", Some(Window)),
            ("门窗", Some(Generic)),
            ("DOOR_WINDOW", Some(Generic)),
            ("OPENING", Some(Generic)),
            ("DOOR_OPENING", Some(Door)),
            ("$DorLib2D$00000001", Some(Door)),
            ("$WinLib2D$00000003", Some(Window)),
            ("$DorLib2D$_WINDOW", Some(Generic)),
            ("DOOR900", Some(Door)),
            ("WINDOW12", Some(Window)),
            ("OPENING2", Some(Generic)),
            ("DOORWAY", None),
            ("DOORBELL", None),
            ("WINDOWLESS", None),
            ("WINDOWSILL", None),
            ("OPENINGLY", None),
            ("$DorLibFOO$0001", None),
            ("$WinLibBAR$0001", None),
            ("APARTMENT_PLAN", None),
            ("MC12", None),
            ("C", None),
        ] {
            assert_eq!(opening_name_kind(name), want, "{name}");
            assert_eq!(is_opening_name_lexicon(name), want.is_some(), "{name}");
            assert_eq!(read_opening_name(name).map(|(k, _)| k), want, "{name}");
        }
    }

    #[test]
    fn read_opening_name_reports_the_rule_it_matched() {
        use OpeningNameKind::{Door, Generic, Window};
        let cjk = "takeoff_defaults.opening_name_cjk";
        let en = "takeoff_defaults.opening_name_en";
        let code = "takeoff_defaults.opening_name_code";
        assert_eq!(read_opening_name("M0921"), Some((Door, code)));
        assert_eq!(read_opening_name("A-DOOR-M0921"), Some((Door, en)));
        assert_eq!(read_opening_name("推拉窗"), Some((Window, cjk)));
        assert_eq!(read_opening_name("OPENING"), Some((Generic, en)));
        assert_eq!(read_opening_name("APARTMENT_PLAN"), None);
        assert_eq!(read_opening_name(""), None);
    }

    #[test]
    fn insert_opening_reading_owes_at_most_one_hit() {
        use OpeningNameKind::{Door, Generic, Window};
        let reading =
            |is_opening, kind, rule| InsertOpeningReading { is_opening, kind, kind_from_layer: false, rule };
        let by_layer = |kind| InsertOpeningReading {
            is_opening: true,
            kind: Some(kind),
            kind_from_layer: true,
            rule: None,
        };
        let code = Some("takeoff_defaults.opening_name_code");
        let en = Some("takeoff_defaults.opening_name_en");

        // The role already counted the insert: no further hit, the names still give the kind.
        assert_eq!(
            read_insert_opening(true, "C1515", None, "A-DOOR"),
            reading(true, Some(Window), None)
        );
        assert_eq!(
            read_insert_opening(true, "M0921", Some("M0921"), "A-DOOR"),
            reading(true, Some(Door), None)
        );
        // The role did not decide it: exactly one hit, the raw block name's rule first.
        assert_eq!(
            read_insert_opening(false, "M0921", Some("DOOR_A"), "A-WALL"),
            reading(true, Some(Door), code)
        );
        assert_eq!(
            read_insert_opening(false, "BLK1", Some("C0615"), "0"),
            reading(true, Some(Window), code)
        );
        assert_eq!(
            read_insert_opening(false, "DOOR_OPENING", None, "A-WALL"),
            reading(true, Some(Door), en)
        );
        // The canonical name speaks before the raw one; the layer only after generic names.
        assert_eq!(
            read_insert_opening(true, "M0921", Some("TC1518"), "0"),
            reading(true, Some(Window), None)
        );
        assert_eq!(read_insert_opening(true, "OPENING", None, "A-WINDOW"), by_layer(Window));
        assert_eq!(read_insert_opening(true, "OPENING", None, "A-DOOR"), by_layer(Door));
        // A TArch door block on TArch's `WINDOW` layer is a door by its name, not a window by
        // its layer (#1359 review); a TArch window block stays a window on any layer.
        assert_eq!(
            read_insert_opening(true, "$DorLib2D$00000001", None, "WINDOW"),
            reading(true, Some(Door), None)
        );
        assert_eq!(
            read_insert_opening(false, "$WinLib2D$00000002", None, "0"),
            reading(true, Some(Window), en)
        );
        assert_eq!(
            read_insert_opening(true, "门窗", None, "OPENING"),
            reading(true, Some(Generic), None)
        );
        // An opening by role alone (RulePack) with no name to read stays generic.
        assert_eq!(
            read_insert_opening(true, "TUR_900", None, "0"),
            reading(true, Some(Generic), None)
        );
        // Block names that name no opening: not an opening and nothing counted, whatever the
        // layer says (the role already read the layer).
        assert_eq!(
            read_insert_opening(false, "CHAIR", Some("SOFA"), "A-DOOR"),
            reading(false, None, None)
        );
        assert_eq!(
            read_insert_opening(false, "APARTMENT_PLAN", None, "0"),
            reading(false, None, None)
        );
    }
}
