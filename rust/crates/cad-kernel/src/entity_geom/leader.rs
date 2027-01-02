//! Canonical single-source geometry extraction for `MULTILEADER` entities.
//!
//! Pure, domain-agnostic 2D projection decoupled from `DocDecodeCtx` via a caller-supplied
//! text decoder callback (`decode_text: impl Fn(&str) -> String`).

use acadrust::entities::mtext_format::MTextLineSpacing;
use acadrust::entities::{
    LeaderContentType, LeaderLinePropertyOverrideFlags, MultiLeader, TextAttachmentPointType,
};
use serde::Serialize;

use crate::mtext::clamp_mtext_line_spacing_factor;

/// Structured geometry for one `MULTILEADER` root (shared landing + 1..N leader lines).
#[derive(Debug, Clone, Serialize)]
pub struct MultiLeaderRootGeometry {
    pub leader_index: i32,
    pub connection_point: [f64; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landing_end: Option<[f64; 2]>,
    pub landing_distance: f64,
    /// Each leader line polyline in scene coordinates, ordered from arrowhead tip -> bends -> connection_point.
    pub lines: Vec<Vec<[f64; 2]>>,
}

/// Resolved arrowhead tip, unit direction (tip -> next vertex), and scene-scaled size.
#[derive(Debug, Clone, Serialize)]
pub struct MultiLeaderArrowhead {
    pub tip: [f64; 2],
    /// End of the first segment in scene coordinates. Rendering limits the head
    /// by its actual length. Query already exposes the vertex in the leader line.
    ///
    /// Only serialization skips it. A future `Deserialize` must then fail on a
    /// missing `next` instead of defaulting it to `[0, 0]` and drawing the head
    /// toward the origin.
    #[serde(skip_serializing)]
    pub next: [f64; 2],
    pub direction: [f64; 2],
    pub size: f64,
}

/// Structured geometry for `MULTILEADER` entities so query consumers can reconstruct
/// leader polylines, landings, arrowheads, and content attachment without `[0, 0]` pollution.
#[derive(Debug, Clone, Serialize)]
pub struct MultiLeaderGeometry {
    pub content_type: &'static str,
    /// Full leader polylines (`tip -> bends -> connection_point [-> landing_end]`).
    pub leaders: Vec<Vec<[f64; 2]>>,
    pub roots: Vec<MultiLeaderRootGeometry>,
    pub arrowheads: Vec<MultiLeaderArrowhead>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_at: Option<[f64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_point: Option<&'static str>,
    pub text_height: f64,
    pub arrowhead_size: f64,
}

/// Canonical projected representation of a `MULTILEADER` in the caller's target 2D plane.
#[derive(Debug, Clone)]
pub struct ExtractedMultiLeader {
    pub text: String,
    pub has_text: bool,
    pub text_height: f64,
    pub points: Vec<[f64; 2]>,
    pub bbox: [f64; 4],
    pub total_length: f64,
    pub geom: MultiLeaderGeometry,
}

/// Where the stored text point lies on the text: 0 is its left or bottom, 1 its right or top.
///
/// AutoCAD Web draws from this corner, also when the text alignment says something else.
pub fn leader_text_align(ml: &MultiLeader) -> (f64, f64) {
    use TextAttachmentPointType as Corner;
    match ml.context.text_attachment_point {
        Corner::TopLeft => (0.0, 1.0),
        Corner::TopCenter => (0.5, 1.0),
        Corner::TopRight => (1.0, 1.0),
        Corner::MiddleLeft => (0.0, 0.5),
        Corner::MiddleCenter => (0.5, 0.5),
        Corner::MiddleRight => (1.0, 0.5),
        Corner::BottomLeft => (0.0, 0.0),
        Corner::BottomCenter => (0.5, 0.0),
        Corner::BottomRight => (1.0, 0.0),
    }
}

/// Height the text box gives a one-line `MULTILEADER` note, in text heights.
///
/// Every further line adds one [`leader_text_line_pitch`], so a single line keeps the box it
/// always had and a multi-line box grows by the pitch its lines are drawn at.
pub const LEADER_TEXT_ONE_LINE_BOX: f64 = 1.7;

/// Baseline-to-baseline pitch of a `MULTILEADER`'s text lines, in text heights.
///
/// The note is MTEXT content, so its lines step as MTEXT lines do: the leader's own line
/// spacing factor (context DXF 45) times the MTEXT default pitch, through acadrust's
/// [`MTextLineSpacing::line_pitch`]. The factor goes through
/// [`clamp_mtext_line_spacing_factor`], as for an MTEXT entity in
/// `cad_scene_ir::mtext_layout::layout_mtext`: held to AutoCAD's 0.25 to 4, and 1 when it is
/// not a finite positive number.
pub fn leader_text_line_pitch(ml: &MultiLeader) -> f64 {
    let factor = clamp_mtext_line_spacing_factor(ml.context.line_spacing_factor);
    MTextLineSpacing::Default.line_pitch(1.0, factor)
}

/// How far each line's anchor sits above the stored text point, in text heights.
///
/// Lines step by [`leader_text_line_pitch`]. Each line keeps the corner `align_y` from
/// [`leader_text_align`] (flipped by a caller that mirrors the note), and the stored point
/// keeps its place on the whole block: a top corner holds the first line, a bottom corner the
/// last, a middle one the block's middle. One line sits on the point itself.
pub fn leader_text_line_offsets(
    ml: &MultiLeader,
    align_y: f64,
    lines: usize,
) -> impl Iterator<Item = f64> {
    let pitch = leader_text_line_pitch(ml);
    let last = lines.saturating_sub(1) as f64;
    (0..lines).map(move |i| ((1.0 - align_y) * last - i as f64) * pitch)
}

/// Visual bounding corners of a `MULTILEADER`'s displayed text in the leader's local coordinate frame.
///
/// The native multi-leader bounds only include control points; this includes displayed text
/// as visual extents without injecting synthetic leader vertices.
pub fn leader_text_box(ml: &MultiLeader, text: &str) -> Option<[(f64, f64); 4]> {
    let h = ml.context.text_height.abs();
    if text.is_empty() || h == 0.0 || !h.is_finite() {
        return None;
    }
    let p = ml.context.text_location;
    let w = text
        .lines()
        .map(|s| crate::mtext::estimate_cad_text_width(s, h, 1.0))
        .fold(h, f64::max)
        .max(ml.context.text_width);
    let further = text.lines().count().saturating_sub(1) as f64;
    let tall = h * (LEADER_TEXT_ONE_LINE_BOX + further * leader_text_line_pitch(ml));
    let (ax, ay) = leader_text_align(ml);
    let (x0, y0) = (p.x - ax * w, p.y - ay * tall);
    // From the point itself, so that a point on the edge is not outside by rounding.
    let (x1, y1) = (p.x + (1.0 - ax) * w, p.y + (1.0 - ay) * tall);
    Some([(x0, y0), (x1, y0), (x1, y1), (x0, y1)])
}

fn bbox_from_pts(pts: &[[f64; 2]]) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[x, y] in pts {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    (min_x.is_finite() && min_y.is_finite()).then_some([min_x, min_y, max_x, max_y])
}

/// Extract canonical 2D geometry, bounding box, arrowheads, landings, and content anchor
/// for a `MultiLeader` entity under an arbitrary planar projection `apply(x, y) -> (wx, wy)`
/// and caller-provided text decoder `decode_text`.
pub fn extract_multileader_with_decoder(
    ml: &MultiLeader,
    mat_scale: f64,
    decode_text: impl Fn(&str) -> String,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<ExtractedMultiLeader> {
    let scale = mat_scale.abs();
    let content_type = match ml.content_type {
        LeaderContentType::None => "none",
        LeaderContentType::Block => "block",
        LeaderContentType::MText => "mtext",
        LeaderContentType::Tolerance => "tolerance",
    };
    let is_block_content = matches!(ml.content_type, LeaderContentType::Block);
    let is_none_content = matches!(ml.content_type, LeaderContentType::None);
    let txt = if is_block_content || is_none_content {
        String::new()
    } else {
        decode_text(&ml.context.text_string)
    };
    let has_text = !is_block_content
        && !is_none_content
        && (ml.context.has_text_contents || !txt.is_empty());
    let has_block = is_block_content
        && (ml.context.has_block_contents || ml.context.block_content_handle.is_some());
    let content_at = if has_text {
        let p = ml.context.text_location;
        let (wx, wy) = apply(p.x, p.y);
        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
    } else if has_block {
        let p = ml.context.block_content_location;
        let (wx, wy) = apply(p.x, p.y);
        (wx.is_finite() && wy.is_finite()).then_some([wx, wy])
    } else {
        None
    };
    let attachment_point = has_text.then_some(match ml.context.text_attachment_point {
        TextAttachmentPointType::TopLeft => "top_left",
        TextAttachmentPointType::TopCenter => "top_center",
        TextAttachmentPointType::TopRight => "top_right",
        TextAttachmentPointType::MiddleLeft => "middle_left",
        TextAttachmentPointType::MiddleCenter => "middle_center",
        TextAttachmentPointType::MiddleRight => "middle_right",
        TextAttachmentPointType::BottomLeft => "bottom_left",
        TextAttachmentPointType::BottomCenter => "bottom_center",
        TextAttachmentPointType::BottomRight => "bottom_right",
    });
    let base_arrow_size = if ml.context.arrowhead_size.is_finite() && ml.context.arrowhead_size > 0.0
    {
        ml.context.arrowhead_size * scale
    } else if ml.arrowhead_size.is_finite() && ml.arrowhead_size > 0.0 {
        ml.arrowhead_size * scale
    } else {
        0.0
    };

    let mut pts: Vec<[f64; 2]> = Vec::new();
    let mut leaders: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut roots: Vec<MultiLeaderRootGeometry> = Vec::new();
    let mut arrowheads: Vec<MultiLeaderArrowhead> = Vec::new();
    let mut total_len = 0.0f64;

    for root in &ml.context.leader_roots {
        let conn_raw = apply(root.connection_point.x, root.connection_point.y);
        let conn = [conn_raw.0, conn_raw.1];
        let conn_valid = conn[0].is_finite() && conn[1].is_finite();
        let dir_len = root.direction.x.hypot(root.direction.y);
        let ld = root.landing_distance;
        let landing_end = if conn_valid
            && ld.is_finite()
            && ld.abs() > 1e-6
            && dir_len.is_finite()
            && dir_len > 1e-9
        {
            let end_raw = apply(
                root.connection_point.x + root.direction.x * ld,
                root.connection_point.y + root.direction.y * ld,
            );
            (end_raw.0.is_finite() && end_raw.1.is_finite()).then_some([end_raw.0, end_raw.1])
        } else {
            None
        };
        if let Some(end) = landing_end {
            total_len += (end[0] - conn[0]).hypot(end[1] - conn[1]);
        }

        let mut root_lines: Vec<Vec<[f64; 2]>> = Vec::new();
        for line in &root.lines {
            let mut lpts: Vec<[f64; 2]> = line
                .points
                .iter()
                .filter_map(|p| {
                    let (lx, ly) = apply(p.x, p.y);
                    (lx.is_finite() && ly.is_finite()).then_some([lx, ly])
                })
                .collect();
            if !lpts.is_empty() && conn_valid {
                let last = lpts[lpts.len() - 1];
                if (last[0] - conn[0]).hypot(last[1] - conn[1]) > 1e-6 {
                    lpts.push(conn);
                }
            }
            if lpts.is_empty() {
                continue;
            }
            for w in lpts.windows(2) {
                total_len += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
            }
            if lpts.len() >= 2 {
                let tip = lpts[0];
                let nxt = lpts[1];
                let dx = nxt[0] - tip[0];
                let dy = nxt[1] - tip[1];
                let dlen = dx.hypot(dy);
                if dlen > 1e-9 {
                    let line_arrow_size = if line
                        .override_flags
                        .contains(LeaderLinePropertyOverrideFlags::ARROWHEAD_SIZE)
                        && line.arrowhead_size.is_finite()
                        && line.arrowhead_size > 0.0
                    {
                        line.arrowhead_size * scale
                    } else {
                        base_arrow_size
                    };
                    arrowheads.push(MultiLeaderArrowhead {
                        tip,
                        next: nxt,
                        direction: [dx / dlen, dy / dlen],
                        size: line_arrow_size,
                    });
                }
            }
            let mut full_leader = lpts.clone();
            if let Some(end) = landing_end {
                if let Some(&last) = full_leader.last() {
                    if (last[0] - end[0]).hypot(last[1] - end[1]) > 1e-6 {
                        full_leader.push(end);
                    }
                }
            }
            pts.extend_from_slice(&full_leader);
            leaders.push(full_leader);
            root_lines.push(lpts);
        }

        if root_lines.is_empty() && conn_valid {
            if let Some(end) = landing_end {
                pts.push(conn);
                pts.push(end);
            }
        }
        if conn_valid {
            roots.push(MultiLeaderRootGeometry {
                leader_index: root.leader_index,
                connection_point: conn,
                landing_end,
                landing_distance: if ld.is_finite() { ld.abs() * scale } else { 0.0 },
                lines: root_lines,
            });
        }
    }

    if pts.is_empty() {
        if let Some(c) = content_at {
            pts.push(c);
        }
    }

    let mut bbox = bbox_from_pts(&pts)?;
    if let Some(c) = content_at {
        bbox = [
            bbox[0].min(c[0]),
            bbox[1].min(c[1]),
            bbox[2].max(c[0]),
            bbox[3].max(c[1]),
        ];
    }
    if has_text {
        if let Some(corners) = leader_text_box(ml, &txt) {
            for (x, y) in corners {
                let (x, y) = apply(x, y);
                if x.is_finite() && y.is_finite() {
                    bbox = [
                        bbox[0].min(x),
                        bbox[1].min(y),
                        bbox[2].max(x),
                        bbox[3].max(y),
                    ];
                }
            }
        }
    }

    let text_height = if has_text
        && ml.context.text_height.is_finite()
        && ml.context.text_height > 0.0
    {
        ml.context.text_height * scale
    } else {
        0.0
    };

    let geom = MultiLeaderGeometry {
        content_type,
        leaders,
        roots,
        arrowheads,
        content_at,
        attachment_point,
        text_height,
        arrowhead_size: base_arrow_size,
    };

    Some(ExtractedMultiLeader {
        text: txt,
        has_text,
        text_height,
        points: pts,
        bbox,
        total_length: total_len,
        geom,
    })
}

/// Extract canonical 2D `MULTILEADER` geometry using the stateless [`crate::mtext::strip_mtext_codes`] decoder.
pub fn extract_multileader(
    ml: &MultiLeader,
    mat_scale: f64,
    apply: impl Fn(f64, f64) -> (f64, f64),
) -> Option<ExtractedMultiLeader> {
    extract_multileader_with_decoder(ml, mat_scale, crate::mtext::strip_mtext_codes, apply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::multileader::{LeaderLine, LeaderRoot};
    use acadrust::types::Vector3;

    #[test]
    fn extract_multileader_projects_roots_landings_arrowheads_and_text_box() {
        let mut ml = MultiLeader::new();
        ml.content_type = LeaderContentType::MText;
        ml.context.has_text_contents = true;
        ml.context.text_string = r"{\H2x;\C1;NOTE A}\PLINE 2".to_string();
        ml.context.text_height = 5.0;
        ml.context.text_location = Vector3::new(30.0, 20.0, 0.0);
        ml.context.arrowhead_size = 2.5;

        let mut line = LeaderLine::new(0);
        line.points = vec![Vector3::new(0.0, 0.0, 0.0), Vector3::new(10.0, 10.0, 0.0)];

        let mut root = LeaderRoot::new(0);
        root.connection_point = Vector3::new(20.0, 20.0, 0.0);
        root.direction = Vector3::new(1.0, 0.0, 0.0);
        root.landing_distance = 8.0;
        root.lines = vec![line];
        ml.context.leader_roots = vec![root];

        let ex = extract_multileader(&ml, 2.0, |x, y| (x * 2.0, y * 2.0)).expect("extracted");
        assert_eq!(ex.text, "NOTE A\nLINE 2");
        assert!(ex.has_text);
        assert!((ex.text_height - 10.0).abs() < 1e-9);
        assert_eq!(ex.geom.content_type, "mtext");
        assert_eq!(ex.geom.content_at, Some([60.0, 40.0]));
        assert_eq!(ex.geom.roots.len(), 1);
        assert_eq!(ex.geom.roots[0].landing_end, Some([56.0, 40.0]));
        assert_eq!(ex.geom.arrowheads.len(), 1);
        assert_eq!(ex.geom.arrowheads[0].tip, [0.0, 0.0]);
        assert_eq!(ex.geom.arrowheads[0].next, [20.0, 20.0]);
        assert_eq!(ex.geom.arrowheads[0].next, ex.geom.roots[0].lines[0][1]);
        let r = std::f64::consts::FRAC_1_SQRT_2;
        let [dx, dy] = ex.geom.arrowheads[0].direction;
        assert!((dx - r).abs() < 1e-12 && (dy - r).abs() < 1e-12, "{dx}, {dy}");
        assert!((ex.geom.arrowheads[0].size - 5.0).abs() < 1e-9);
        // Text box extends bbox beyond leader points
        assert!(ex.bbox[2] > 60.0);
        assert!(ex.total_length > 0.0);
    }

    #[test]
    fn multileader_arrowhead_next_is_each_line_own_first_segment_end() {
        let mut ml = MultiLeader::new();
        ml.context.arrowhead_size = 2.5;
        let line = |index, pts: &[(f64, f64)]| {
            let mut line = LeaderLine::new(index);
            line.points = pts.iter().map(|&(x, y)| Vector3::new(x, y, 0.0)).collect();
            line
        };
        let mut root = LeaderRoot::new(0);
        root.connection_point = Vector3::new(40.0, 30.0, 0.0);
        root.lines = vec![
            // A repeated first vertex has no first segment, so it gets no head.
            line(0, &[(1.0, 1.0), (1.0, 1.0), (9.0, 9.0)]),
            // A lone vertex ends its first segment at the appended connection point.
            line(1, &[(24.0, 18.0)]),
            line(2, &[(-5.0, 2.0), (-5.0, 12.0), (0.0, 30.0)]),
        ];
        ml.context.leader_roots = vec![root];

        let ex = extract_multileader(&ml, 3.0, |x, y| (x * 3.0 - 7.0, y * 3.0 + 4.0)).unwrap();
        let lines = &ex.geom.roots[0].lines;
        assert_eq!(lines.len(), 3);
        let heads = &ex.geom.arrowheads;
        let expected = [
            ([65.0, 58.0], [113.0, 94.0], [0.8, 0.6]),
            ([-22.0, 10.0], [-22.0, 40.0], [0.0, 1.0]),
        ];
        assert_eq!(heads.len(), expected.len());
        for ((head, line), (tip, next, [ux, uy])) in heads.iter().zip(&lines[1..]).zip(expected) {
            assert_eq!([head.tip, head.next], [tip, next]);
            assert_eq!([head.tip, head.next], [line[0], line[1]]);
            let [dx, dy] = head.direction;
            assert!((dx - ux).abs() < 1e-12 && (dy - uy).abs() < 1e-12, "{dx}, {dy}");
        }
        assert!(ex.geom.arrowheads.iter().all(|a| (a.size - 7.5).abs() < 1e-12));
    }

    #[test]
    fn leader_text_box_holds_the_text_point_at_every_corner() {
        use TextAttachmentPointType as Corner;
        let mut ml = MultiLeader::new();
        ml.context.text_height = 8.0;
        for i in 0..200 {
            let p = Vector3::new(1784.445 + f64::from(i) * 0.1, -338.77 - f64::from(i) * 0.7, 0.0);
            ml.context.text_location = p;
            for corner in [Corner::TopLeft, Corner::TopRight, Corner::MiddleCenter, Corner::BottomRight] {
                ml.context.text_attachment_point = corner;
                let [(x0, y0), _, (x1, y1), _] = leader_text_box(&ml, "MULTILEADER").unwrap();
                assert!(x0 <= p.x && p.x <= x1 && y0 <= p.y && p.y <= y1, "{corner:?} {p:?}");
            }
        }
    }

    #[test]
    fn leader_text_lines_stay_inside_the_text_box_for_every_corner_and_spacing() {
        use TextAttachmentPointType as Corner;
        let h = 4.0;
        let mut ml = MultiLeader::new();
        ml.context.text_height = h;
        ml.context.text_location = Vector3::new(10.0, -20.0, 0.0);
        let p = ml.context.text_location;
        for factor in [0.25, 1.0, 2.5, 4.0] {
            ml.context.line_spacing_factor = factor;
            let pitch = leader_text_line_pitch(&ml);
            assert!((pitch - factor * 5.0 / 3.0).abs() < 1e-12, "{factor}: {pitch}");
            for text in ["ONE", "ONE\nTWO", "ONE\nTWO\nTHREE\nFOUR", "ONE\n\nTHREE"] {
                let n = text.lines().count();
                for corner in [
                    Corner::TopLeft,
                    Corner::TopCenter,
                    Corner::MiddleLeft,
                    Corner::MiddleRight,
                    Corner::BottomLeft,
                    Corner::BottomRight,
                ] {
                    ml.context.text_attachment_point = corner;
                    let (_, ay) = leader_text_align(&ml);
                    let [(_, y0), _, (_, y1), _] = leader_text_box(&ml, text).unwrap();
                    // One line keeps its old box; each further line adds one drawn pitch.
                    let tall = h * (LEADER_TEXT_ONE_LINE_BOX + (n - 1) as f64 * pitch);
                    assert!((y1 - y0 - tall).abs() < 1e-9, "{factor} {corner:?} {text:?}");
                    let offs: Vec<f64> =
                        leader_text_line_offsets(&ml, ay, n).map(|o| o * h).collect();
                    assert_eq!(offs.len(), n);
                    for (i, o) in offs.iter().enumerate() {
                        // A line drawn from this corner covers [y - ay*h, y + (1-ay)*h].
                        let (lo, hi) = (p.y + o - ay * h, p.y + o + (1.0 - ay) * h);
                        assert!(
                            y0 <= lo + 1e-9 && hi <= y1 + 1e-9,
                            "{factor} {corner:?} {text:?} line {i}"
                        );
                        if i > 0 {
                            let step = offs[i - 1] - o;
                            assert!((step - pitch * h).abs() < 1e-9, "{factor} {corner:?}");
                        }
                    }
                    // The block sits on the stored point by its corner, at any spacing.
                    let top = p.y + offs[0] + (1.0 - ay) * h;
                    let bottom = p.y + offs[n - 1] - ay * h;
                    let held = bottom + ay * (top - bottom);
                    assert!((held - p.y).abs() < 1e-9, "{factor} {corner:?} {text:?}");
                    if n == 1 {
                        assert!(offs[0].abs() < 1e-12, "one line stays on the stored point");
                    }
                }
            }
        }
        // The stored point holds the first line on top, the last line at the bottom.
        ml.context.line_spacing_factor = 1.0;
        let top: Vec<f64> = leader_text_line_offsets(&ml, 1.0, 3).collect();
        assert!(top[0].abs() < 1e-12 && top[2] < 0.0, "{top:?}");
        let bottom: Vec<f64> = leader_text_line_offsets(&ml, 0.0, 3).collect();
        assert!(bottom[2].abs() < 1e-12 && bottom[0] > 0.0, "{bottom:?}");
        assert!(leader_text_line_offsets(&ml, 0.5, 0).next().is_none());
    }

    #[test]
    fn leader_line_pitch_follows_the_spacing_factor_and_keeps_one_line_boxes() {
        use TextAttachmentPointType as Corner;
        let mut ml = MultiLeader::new();
        ml.context.text_height = 3.0;
        ml.context.text_location = Vector3::new(-7.0, 2.0, 0.0);
        ml.context.text_attachment_point = Corner::TopLeft;
        ml.context.line_spacing_factor = 1.0;
        let single = leader_text_box(&ml, "ONE").unwrap();
        let tall = |b: [(f64, f64); 4]| b[2].1 - b[0].1;
        let base = tall(leader_text_box(&ml, "ONE\nTWO").unwrap());
        // A doubled factor doubles the step between lines, not the one-line box.
        ml.context.line_spacing_factor = 2.0;
        assert_eq!(leader_text_box(&ml, "ONE").unwrap(), single);
        let wide = tall(leader_text_box(&ml, "ONE\nTWO").unwrap());
        assert!((wide - base - 3.0 * 5.0 / 3.0).abs() < 1e-9, "{base} {wide}");
        let steps: Vec<f64> = leader_text_line_offsets(&ml, 1.0, 2).collect();
        assert!((steps[0] - steps[1] - 2.0 * 5.0 / 3.0).abs() < 1e-12, "{steps:?}");
        // A factor that is no finite positive number lays out as the default, not as a refusal.
        for bad in [0.0, -1.5, f64::NAN, f64::INFINITY] {
            ml.context.line_spacing_factor = bad;
            assert!((leader_text_line_pitch(&ml) - 5.0 / 3.0).abs() < 1e-12, "{bad}");
            assert!((tall(leader_text_box(&ml, "ONE\nTWO").unwrap()) - base).abs() < 1e-9, "{bad}");
        }
    }

    #[test]
    fn leader_line_pitch_holds_an_out_of_range_factor_to_autocad_limits() {
        use TextAttachmentPointType as Corner;
        let h = 2.5;
        let mut ml = MultiLeader::new();
        ml.context.text_height = h;
        ml.context.text_location = Vector3::new(1.0e6, -2.0e6, 0.0);
        let text = "ONE\nTWO\nTHREE";
        let mut at = |factor: f64| {
            ml.context.line_spacing_factor = factor;
            let offs: Vec<f64> = leader_text_line_offsets(&ml, 0.0, 10_000).collect();
            (leader_text_line_pitch(&ml), leader_text_box(&ml, text).unwrap(), offs)
        };
        let (top, top_box, top_offs) = at(4.0);
        let (low, low_box, low_offs) = at(0.25);
        assert_eq!(top, 4.0 * MTextLineSpacing::DEFAULT_PITCH_FACTOR);
        assert_eq!(low, 0.25 * MTextLineSpacing::DEFAULT_PITCH_FACTOR);
        // A damaged file's huge factor lays out as the largest valid one: every offset and
        // box edge stays finite instead of overflowing to inf.
        for huge in [4.5, 1e6, 1e300, f64::MAX] {
            let (pitch, bx, offs) = at(huge);
            assert_eq!(pitch, top, "{huge}");
            assert_eq!(bx, top_box, "{huge}");
            assert_eq!(offs, top_offs, "{huge}");
            assert!(offs.iter().all(|o| o.is_finite()), "{huge}");
            assert!(bx.iter().all(|(x, y)| x.is_finite() && y.is_finite()), "{huge}");
        }
        // A tiny positive factor lays out as the smallest valid one, so lines never collapse
        // onto each other.
        for tiny in [f64::MIN_POSITIVE, 1e-300, 0.1] {
            let (pitch, bx, offs) = at(tiny);
            assert_eq!(pitch, low, "{tiny}");
            assert_eq!(bx, low_box, "{tiny}");
            assert_eq!(offs, low_offs, "{tiny}");
        }
        // The clamped block still sits on the stored point by its corner.
        ml.context.line_spacing_factor = f64::MAX;
        ml.context.text_attachment_point = Corner::BottomLeft;
        let last: Vec<f64> = leader_text_line_offsets(&ml, 0.0, 3).collect();
        assert_eq!(last[2], 0.0);
        assert_eq!(last[0], 2.0 * top);
    }

    #[test]
    fn leader_text_box_rejects_empty_or_non_finite_height() {
        let mut ml = MultiLeader::new();
        ml.context.text_height = 0.0;
        assert!(leader_text_box(&ml, "ABC").is_none());
        ml.context.text_height = 4.0;
        assert!(leader_text_box(&ml, "").is_none());
        ml.context.text_height = f64::NAN;
        assert!(leader_text_box(&ml, "ABC").is_none());
    }
}
