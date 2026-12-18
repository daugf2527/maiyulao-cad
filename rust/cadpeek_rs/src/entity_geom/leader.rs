//! Canonical single-source geometry extraction for `MULTILEADER` entities.
//!
//! Shared by:
//! - `scene_ir` (`SceneBuilder` -> `SceneEntity` + `QueryEntity::multileader`)
//! - `geometry_core` (`entity_bbox_rotated_indexed` -> `inspect.bbox` conservation)
//! - `rich_ir::normalize` (leader stroke polylines, landings, arrowheads, and MTEXT)
//! - `domains::arrow_attr` (native mleader tip and content attribution)

use crate::decode_ctx::DocDecodeCtx;
use crate::scene_ir::{MultiLeaderArrowhead, MultiLeaderGeometry, MultiLeaderRootGeometry};
use acadrust::entities::{
    LeaderContentType, LeaderLinePropertyOverrideFlags, MultiLeader, TextAttachmentPointType,
};

/// Canonical projected representation of a `MULTILEADER` in the caller's target 2D plane.
#[derive(Debug, Clone)]
pub(crate) struct ExtractedMultiLeader {
    pub text: String,
    pub has_text: bool,
    pub text_height: f64,
    pub points: Vec<[f64; 2]>,
    pub bbox: [f64; 4],
    pub total_length: f64,
    pub geom: MultiLeaderGeometry,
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
/// for a `MultiLeader` entity under an arbitrary planar projection `apply(x, y) -> (wx, wy)`.
pub(crate) fn extract_multileader(
    ml: &MultiLeader,
    decode_ctx: &DocDecodeCtx,
    mat_scale: f64,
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
        decode_ctx.strip_mtext(&ml.context.text_string, "")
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
        if let Some(corners) = crate::geometry_core::leader_text_box(ml, &txt) {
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
