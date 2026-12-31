//! Collinear single-character numeric token stitching shared by `scene_ir` and `inspect_engine`.

use crate::geometry_core::TextItem;
use std::collections::HashSet;

pub fn is_single_numeric_token_char(s: &str) -> bool {
    let mut cs = s.trim().chars();
    let Some(c) = cs.next() else {
        return false;
    };
    cs.next().is_none()
        && (c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ':' | 'm' | 'M' | '%'))
}

pub fn looks_like_stitched_numeric_value(s: &str) -> bool {
    let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
    if digits < 2 || s.len() < 3 || s.len() > 24 {
        return false;
    }
    let body = s.trim_end_matches(|c| matches!(c, 'm' | 'M' | '%'));
    if body.is_empty() {
        return false;
    }
    let first = body.chars().next().unwrap_or('\0');
    if !(first.is_ascii_digit() || first == '+' || first == '-') {
        return false;
    }
    let dot_cnt = body.matches('.').count();
    let colon_cnt = body.matches(':').count();
    dot_cnt <= 1
        && colon_cnt <= 1
        && (dot_cnt == 1 || colon_cnt == 1 || digits >= 3)
        && body
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | ':'))
}

#[inline]
pub fn is_stitchable_text_etype(etype: &str) -> bool {
    matches!(etype, "TEXT" | "MTEXT" | "ATTRIB" | "ACAD_PROXY_TEXT")
}

pub fn collect_stitched_numeric_tokens(texts: &[TextItem]) -> (Vec<bool>, Vec<TextItem>) {
    collect_stitched_with(texts, |item, _| item)
}

pub fn collect_stitched_with<T>(
    texts: &[TextItem],
    mut emit: impl FnMut(TextItem, &[usize]) -> T,
) -> (Vec<bool>, Vec<T>) {
    let mut single_indices: Vec<usize> = texts
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            (is_stitchable_text_etype(&t.etype)
                && t.height.abs() > 1e-6
                && is_single_numeric_token_char(&t.text))
            .then_some(i)
        })
        .collect();
    let mut consumed = vec![false; texts.len()];
    let mut added = Vec::new();
    if single_indices.len() < 3 {
        return (consumed, added);
    }
    single_indices.sort_by(|&a, &b| {
        texts[a]
            .x
            .total_cmp(&texts[b].x)
            .then_with(|| texts[a].y.total_cmp(&texts[b].y))
            .then_with(|| texts[a].handle.cmp(&texts[b].handle))
    });
    let compatible = |a: usize, b: usize| -> Option<(f64, f64)> {
        let ta = &texts[a];
        let tb = &texts[b];
        if !tb.layer.eq_ignore_ascii_case(&ta.layer) {
            return None;
        }
        let ha = ta.height.abs();
        let hb = tb.height.abs();
        if hb < ha * 0.82 || hb > ha * 1.22 {
            return None;
        }
        let h_avg = 0.5 * (ha + hb);
        let d = (tb.x - ta.x).hypot(tb.y - ta.y);
        if d >= h_avg * 0.08 && d <= h_avg * 2.25 {
            Some((d, h_avg))
        } else {
            None
        }
    };
    let window_for = |curr: usize| -> &[usize] {
        let x0 = texts[curr].x;
        let span = texts[curr].height.abs() * 3.6;
        let lo = single_indices.partition_point(|&idx| texts[idx].x < x0 - span);
        let hi = single_indices.partition_point(|&idx| texts[idx].x <= x0 + span);
        &single_indices[lo..hi]
    };

    for &i in &single_indices {
        if consumed[i] {
            continue;
        }
        let mut best_j: Option<(usize, f64)> = None;
        for &j in window_for(i) {
            if j == i || consumed[j] {
                continue;
            }
            if let Some((d, _)) = compatible(i, j) {
                if best_j.is_none_or(|(_, bd)| d < bd) {
                    best_j = Some((j, d));
                }
            }
        }
        let Some((j, d0)) = best_j else {
            continue;
        };
        let mut ux = (texts[j].x - texts[i].x) / d0;
        let mut uy = (texts[j].y - texts[i].y) / d0;
        let flip = ux < -0.1 || (ux.abs() <= 0.1 && uy < 0.0);
        if flip {
            ux = -ux;
            uy = -uy;
        }
        let (mut head, mut tail) = if flip { (j, i) } else { (i, j) };
        let mut front = vec![head];
        let mut back = vec![tail];
        let mut in_chain: HashSet<usize> = [i, j].into_iter().collect();
        let mut sep_cnt = [i, j]
            .iter()
            .filter(|&&idx| matches!(texts[idx].text.trim(), "." | ":"))
            .count();

        let step_dir = |from: usize, to: usize, d: f64| -> (f64, f64) {
            (
                (texts[to].x - texts[from].x) / d,
                (texts[to].y - texts[from].y) / d,
            )
        };
        let pick_neighbor = |curr: usize,
                             anchor: usize,
                             cur_dir: (f64, f64),
                             forbid_unit: bool,
                             sep_cnt: usize,
                             in_chain: &HashSet<usize>|
         -> Option<(usize, (f64, f64))> {
            let mut best: Option<(usize, f64, (f64, f64))> = None;
            for &k in window_for(curr) {
                if consumed[k] || in_chain.contains(&k) {
                    continue;
                }
                let Some((d, h_avg)) = compatible(curr, k) else {
                    continue;
                };
                let kt = texts[k].text.trim();
                if forbid_unit && matches!(kt, "m" | "M" | "%") {
                    continue;
                }
                if matches!(kt, "." | ":") && sep_cnt >= 1 {
                    continue;
                }
                let step_u = step_dir(curr, k, d);
                let dot = step_u.0 * cur_dir.0 + step_u.1 * cur_dir.1;
                if dot < 0.20 {
                    continue;
                }
                let cx = texts[k].x - texts[anchor].x;
                let cy = texts[k].y - texts[anchor].y;
                let clen = cx.hypot(cy);
                if clen > 1e-6 && ((cx / clen) * step_u.0 + (cy / clen) * step_u.1) < 0.0 {
                    continue;
                }
                let score = d + (1.0 - dot) * (0.65 * h_avg);
                if best.is_none_or(|(_, bs, _)| score < bs) {
                    best = Some((k, score, step_u));
                }
            }
            best.map(|(k, _, u)| (k, u))
        };

        let mut fwd_dir = (ux, uy);
        while front.len() + back.len() < 24 {
            if matches!(texts[tail].text.trim(), "m" | "M" | "%") {
                break;
            }
            let Some((nk, step_u)) =
                pick_neighbor(tail, head, fwd_dir, false, sep_cnt, &in_chain)
            else {
                break;
            };
            if matches!(texts[nk].text.trim(), "." | ":") {
                sep_cnt += 1;
            }
            in_chain.insert(nk);
            back.push(nk);
            tail = nk;
            let nx = 0.55 * fwd_dir.0 + 0.45 * step_u.0;
            let ny = 0.55 * fwd_dir.1 + 0.45 * step_u.1;
            let nl = nx.hypot(ny).max(1e-9);
            fwd_dir = (nx / nl, ny / nl);
        }
        let mut back_dir = (-ux, -uy);
        while front.len() + back.len() < 24 {
            if matches!(texts[head].text.trim(), "+" | "-") {
                break;
            }
            let Some((pk, step_u)) =
                pick_neighbor(head, tail, back_dir, true, sep_cnt, &in_chain)
            else {
                break;
            };
            if matches!(texts[pk].text.trim(), "." | ":") {
                sep_cnt += 1;
            }
            in_chain.insert(pk);
            front.push(pk);
            head = pk;
            let nx = 0.55 * back_dir.0 + 0.45 * step_u.0;
            let ny = 0.55 * back_dir.1 + 0.45 * step_u.1;
            let nl = nx.hypot(ny).max(1e-9);
            back_dir = (nx / nl, ny / nl);
        }

        front.reverse();
        front.extend(back);
        if front.len() < 3 {
            continue;
        }
        let f0 = &texts[front[0]];
        let f1 = &texts[front[front.len() - 1]];
        let cdx = f1.x - f0.x;
        let cdy = f1.y - f0.y;
        let clen = cdx.hypot(cdy).max(1e-9);
        let cu_x = cdx / clen;
        let cu_y = cdy / clen;
        if cu_x < -0.1 || (cu_x.abs() <= 0.1 && cu_y < 0.0) {
            front.reverse();
        }
        let joined: String = front.iter().map(|&k| texts[k].text.trim()).collect();
        if !looks_like_stitched_numeric_value(&joined) {
            continue;
        }
        let first = &texts[front[0]];
        let last = &texts[front[front.len() - 1]];
        for &k in &front {
            consumed[k] = true;
        }
        let stitched_vb = match (first.visual_bbox, last.visual_bbox) {
            (Some(a), Some(b)) => Some([
                a[0].min(b[0]),
                a[1].min(b[1]),
                a[2].max(b[2]),
                a[3].max(b[3]),
            ]),
            (a, b) => a.or(b),
        };
        added.push(emit(
            TextItem {
                x: first.x,
                y: first.y,
                cx: 0.5 * (first.cx + last.cx),
                cy: 0.5 * (first.cy + last.cy),
                text: joined,
                etype: "STITCHED_TOKEN".to_string(),
                layer: first.layer.clone(),
                aci: first.aci,
                rgb: first.rgb,
                height: first.height,
                handle: first.handle.clone(),
                visual_bbox: stitched_vb,
            },
            &front,
        ));
    }
    (consumed, added)
}

pub fn stitch_collinear_numeric_tokens(texts: &mut Vec<TextItem>) {
    let (consumed, added) = collect_stitched_numeric_tokens(texts);
    if added.is_empty() {
        return;
    }
    let mut kept: Vec<TextItem> = texts
        .drain(..)
        .enumerate()
        .filter_map(|(i, t)| (!consumed[i]).then_some(t))
        .collect();
    kept.extend(added);
    kept.sort_by(|a, b| {
        b.y.total_cmp(&a.y)
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    *texts = kept;
}
