use serde::Deserialize;

pub(super) type Point = [f64; 2];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Drawing {
    pub(super) units: String,
    #[serde(default, alias = "dwg_version")]
    pub(super) version: Option<String>,
    #[serde(default)]
    pub(super) layers: Vec<LayerSpec>,
    #[serde(default)]
    pub(super) blocks: Vec<Block>,
    #[serde(default)]
    pub(super) entities: Vec<serde_json::Value>,
    #[serde(default)]
    pub(super) operations: Vec<serde_json::Value>,
    #[serde(default)]
    pub(super) linetypes: Vec<LineTypeSpec>,
    #[serde(default)]
    pub(super) dimension_styles: Vec<Style>,
    #[serde(default)]
    pub(super) text_styles: Vec<TextStyleSpec>,
    pub(super) font_file: Option<String>,
    #[serde(alias = "big_font_file")]
    pub(super) bigfont_file: Option<String>,
    #[serde(default)]
    pub(super) layouts: Vec<Sheet>,
    pub(super) dimension_height: Option<f64>,
    pub(super) point_display_mode: Option<i16>,
    pub(super) point_display_size: Option<f64>,
    pub(super) wipeout_frame: Option<i16>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TextStyleSpec {
    pub(super) name: String,
    pub(super) font_file: Option<String>,
    #[serde(alias = "big_font_file")]
    pub(super) bigfont_file: Option<String>,
    pub(super) width_factor: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LayerSpec {
    pub(super) name: String,
    /// ACI color; defaults to 7 (white/black) so a layer only needs a name (#259).
    #[serde(default = "default_layer_color")]
    pub(super) color: u8,
    pub(super) rgb: Option<[u8; 3]>,
    pub(super) lineweight: Option<super::properties::Weight>,
    pub(super) linetype: Option<String>,
    pub(super) plot: Option<bool>,
    pub(super) transparency: Option<super::properties::EntityTransparency>,
}

const fn default_layer_color() -> u8 {
    7
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LineTypeSpec {
    pub name: String,
    pub pattern: Vec<f64>,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Block {
    pub(super) name: String,
    #[serde(default)]
    pub(super) base_point: Option<Point>,
    #[serde(deserialize_with = "super::field_aliases::items")]
    pub(super) entities: Vec<Item>,
}

#[derive(Deserialize)]
pub(super) struct Item {
    pub(super) layer: Option<String>,
    pub lineweight: Option<super::properties::Weight>,
    pub color: Option<super::properties::EntityColor>,
    pub linetype: Option<String>,
    pub transparency: Option<super::properties::EntityTransparency>,
    pub linetype_scale: Option<f64>,
    #[serde(flatten)]
    pub(super) shape: Shape,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Shape {
    Point {
        at: Point,
    },
    Wipeout {
        points: Vec<Point>,
        #[serde(default)]
        show_frame: Option<bool>,
    },
    Line {
        from: Point,
        to: Point,
    },
    Rect {
        from: Point,
        to: Point,
    },
    Polyline {
        points: Vec<Point>,
        bulges: Option<Vec<f64>>,
        #[serde(default)]
        closed: bool,
        /// Constant width of every segment (LWPOLYLINE group 43).
        width: Option<f64>,
        /// `[start, end]` width of the segment that leaves each vertex (groups 40/41).
        widths: Option<Vec<[f64; 2]>>,
    },
    Circle {
        center: Point,
        radius: f64,
    },
    Arc {
        center: Point,
        radius: f64,
        start_deg: f64,
        end_deg: f64,
    },
    Text {
        at: Point,
        value: String,
        height: f64,
        #[serde(default)]
        rotation_deg: f64,
        #[serde(alias = "align")]
        justify: Option<String>,
        style: Option<String>,
        /// The text's own width factor (DXF 41); `None` keeps 1, which defers to the style.
        width_factor: Option<f64>,
        /// Oblique angle in degrees (DXF 51).
        oblique_deg: Option<f64>,
        /// Mirrored in X (DXF 71 bit 2).
        #[serde(default)]
        backward: bool,
        /// Mirrored in Y (DXF 71 bit 4).
        #[serde(default)]
        upside_down: bool,
    },
    Attdef {
        tag: String,
        at: Point,
        height: f64,
        #[serde(default, alias = "default_value")]
        default: String,
        prompt: Option<String>,
        #[serde(default)]
        rotation_deg: f64,
        #[serde(default)]
        invisible: bool,
        style: Option<String>,
    },
    Insert {
        block: String,
        #[serde(default)]
        attributes: super::attributes::Values,
        at: Point,
        #[serde(default)]
        rotation_deg: f64,
        scale: Option<f64>,
        #[serde(default)]
        scale_x: Option<f64>,
        #[serde(default)]
        scale_y: Option<f64>,
    },
    Ellipse {
        center: Point,
        major_axis: Point,
        ratio: f64,
        start_angle_deg: Option<f64>,
        end_angle_deg: Option<f64>,
        start_parameter: Option<f64>,
        end_parameter: Option<f64>,
    },
    Spline {
        degree: Option<i32>,
        control_points: Option<Vec<Point>>,
        knots: Option<Vec<f64>>,
        weights: Option<Vec<f64>>,
        fit_points: Option<Vec<Point>>,
        start_tangent: Option<Point>,
        end_tangent: Option<Point>,
        parameterization: Option<String>,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        periodic: bool,
    },
    Hatch {
        points: Option<Vec<Point>>,
        bulges: Option<Vec<f64>>,
        #[serde(default)]
        holes: Vec<Vec<Point>>,
        hole_bulges: Option<Vec<Vec<f64>>>,
        edges: Option<Vec<HatchEdgeSpec>>,
        #[serde(default)]
        hole_edges: Vec<Vec<HatchEdgeSpec>>,
        pattern: Option<String>,
        pattern_scale: Option<f64>,
        pattern_angle: Option<f64>,
        origin: Option<Point>,
        style: Option<String>,
        double: Option<bool>,
        pattern_lines: Option<Vec<HatchLineSpec>>,
        gradient: Option<HatchGradientSpec>,
    },
    Mtext {
        at: Point,
        value: String,
        height: f64,
        width: f64,
        #[serde(default)]
        rotation_deg: f64,
        style: Option<String>,
        /// Attachment point (DXF 71): `top_left` (default) .. `bottom_right`.
        attach: Option<String>,
        /// Line spacing factor (DXF 44), 0.25..4.
        line_spacing: Option<f64>,
    },
    Leader {
        points: Vec<Point>,
        style: Option<String>,
        arrow: Option<bool>,
    },
    Multileader {
        points: Vec<Point>,
        at: Point,
        value: String,
        height: f64,
        arrow_size: Option<f64>,
    },
    Table {
        at: Point,
        cells: Vec<Vec<String>>,
        row_height: Option<f64>,
        row_heights: Option<Vec<f64>>,
        column_width: Option<f64>,
        column_widths: Option<Vec<f64>>,
        #[serde(default)]
        text_height: Option<f64>,
        #[serde(default)]
        style: Option<String>,
    },
    Dimension {
        vertex: Option<Point>,
        text_override: Option<String>,
        style: Option<String>,
        from: Point,
        to: Point,
        axis: Option<Axis>,
        #[serde(default)]
        rotation_deg: Option<f64>,
        #[serde(default)]
        dim_line_point: Option<Point>,
        #[serde(default)]
        text_middle_point: Option<Point>,
        #[serde(default)]
        ext_line_rotation_deg: Option<f64>,
        #[serde(default)]
        mode: DimensionMode,
        #[serde(default)]
        offset: f64,
        /// Origin of an ordinate dimension.
        datum: Option<Point>,
        /// The center that a jogged radius dimension shows.
        center_override: Option<Point>,
        jog_at: Option<Point>,
        jog_angle_deg: Option<f64>,
    },
    CenterMark {
        center: Point,
        radius: Option<f64>,
        /// DIMCEN on the drawing; negative adds center lines.
        size: Option<f64>,
        style: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum HatchEdgeSpec {
    Line {
        from: Point,
        to: Point,
    },
    Arc {
        center: Point,
        radius: f64,
        start_deg: f64,
        end_deg: f64,
        #[serde(default = "default_true")]
        ccw: bool,
    },
    Ellipse {
        center: Point,
        major_axis: Point,
        ratio: f64,
        start_angle_deg: Option<f64>,
        end_angle_deg: Option<f64>,
        start_parameter: Option<f64>,
        end_parameter: Option<f64>,
        #[serde(default = "default_true")]
        ccw: bool,
    },
    Spline {
        degree: Option<i32>,
        control_points: Option<Vec<Point>>,
        knots: Option<Vec<f64>>,
        weights: Option<Vec<f64>>,
        fit_points: Option<Vec<Point>>,
        start_tangent: Option<Point>,
        end_tangent: Option<Point>,
        parameterization: Option<String>,
        #[serde(default)]
        closed: bool,
    },
}

const fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HatchLineSpec {
    pub(super) angle_deg: f64,
    #[serde(default)]
    pub(super) base: Option<Point>,
    pub(super) offset: Point,
    #[serde(default)]
    pub(super) dashes: Vec<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HatchGradientColorSpec {
    pub(super) pos: f64,
    pub(super) aci: Option<u8>,
    pub(super) rgb: Option<[u8; 3]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HatchGradientSpec {
    pub(super) name: String,
    #[serde(default)]
    pub(super) angle_deg: f64,
    #[serde(default)]
    pub(super) shift: f64,
    pub(super) colors: Vec<HatchGradientColorSpec>,
}

#[derive(Deserialize, Clone, Copy, Default)]
#[serde(rename_all = "snake_case")]
pub(super) enum DimensionMode {
    #[default]
    Linear,
    Aligned,
    Radius,
    Diameter,
    Angular,
    Ordinate,
    ArcLength,
    JoggedRadius,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub(super) enum Axis {
    X,
    Y,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Style {
    pub name: String,
    /// Copy an existing dimension style, then override only explicit fields.
    pub based_on: Option<String>,
    /// Optional DIMSCALE override; omitted with based_on preserves the source scale.
    pub scale: Option<f64>,
    /// Required for new styles, optional when based_on is supplied.
    pub text_height: Option<f64>,
    pub arrow_size: Option<f64>,
    pub arrow_type: Option<String>,
    pub extension_offset: Option<f64>,
    pub extension_length: Option<f64>,
    pub text_gap: Option<f64>,
    pub decimals: Option<i16>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Sheet {
    pub name: String,
    pub paper_mm: Point,
    pub plot_lineweights: Option<bool>,
    pub plot_scale: Option<String>,
    pub plot_style: Option<String>,
    pub plot_offset_mm: Option<Point>,
    pub viewports: Vec<View>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct View {
    #[serde(default)]
    pub locked: bool,
    pub center: Point,
    pub size: Point,
    pub view_center: Point,
    pub view_height: Option<f64>,
    pub scale: Option<f64>,
}
