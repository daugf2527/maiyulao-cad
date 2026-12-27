//! Bounded I/O, `q`/`Q` stack-depth preflight (`hayro#1392`), exact axis-aligned rectangle
//! clipping (Liang–Barsky / Sutherland–Hodgman), and ink-polarity helpers for vector PDF ingest.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::{Affine, Point, Rect};

use crate::error_classify::CadError;

/// Hard ceiling for PDF input files mapped or read into memory (256 MiB).
pub(crate) const MAX_PDF_INGEST_BYTES: u64 = 256 * 1024 * 1024;
/// Hard ceiling for a single decoded PDF page content stream (64 MiB).
pub(crate) const MAX_PDF_CONTENT_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Hard ceiling for nested graphics-state `q` pushes in a page content stream (`hayro#1392`).
pub(crate) const MAX_PDF_Q_STACK_DEPTH: usize = 512;

/// Extract `%PDF-x.y` version header from the leading 1 KiB of a PDF byte slice.
pub(crate) fn parse_pdf_header_version(bytes: &[u8]) -> Option<String> {
    let head = bytes.get(..bytes.len().min(1024))?;
    let idx = head.windows(5).position(|w| w == b"%PDF-")?;
    let rest = &head[idx + 5..];
    let ver: String = rest
        .iter()
        .copied()
        .take_while(|b| b.is_ascii_digit() || *b == b'.')
        .map(char::from)
        .collect();
    if ver.is_empty() {
        None
    } else {
        Some(format!("PDF-{ver}"))
    }
}

/// Open a PDF from a single `File` descriptor using length-pinned `mmap` for regular files within
/// [`MAX_PDF_INGEST_BYTES`], falling back to bounded `Read::take(MAX_PDF_INGEST_BYTES + 1)`.
pub(crate) fn open_pdf_bounded(path: &Path) -> Result<(Pdf, Option<String>, u64), CadError> {
    let file = File::open(path)
        .map_err(|e| CadError::runtime(format!("Failed to open PDF {}: {e}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|e| CadError::runtime(format!("Failed to stat PDF {}: {e}", path.display())))?;

    if meta.is_file() {
        let len = meta.len();
        if len == 0 {
            return Err(CadError::empty_drawing(path.display().to_string()));
        }
        if len > MAX_PDF_INGEST_BYTES {
            return Err(CadError::resource_memory_limit(format!(
                "PDF {} is {len} bytes, exceeding MAX_PDF_INGEST_BYTES ({MAX_PDF_INGEST_BYTES})",
                path.display()
            )));
        }
        let map_len = usize::try_from(len).map_err(|_| {
            CadError::resource_memory_limit(format!(
                "PDF {} exceeds addressable memory size",
                path.display()
            ))
        })?;
        // SAFETY: `doc_loader` verifies `FileVersion::unchanged(path)` before and after parsing,
        // `len` pins the mapping against concurrent appends, and the `Pdf` + `Mmap` handle is
        // dropped before returning an owned `CadDocument`.
        if let Ok(mmap) = unsafe { memmap2::MmapOptions::new().len(map_len).map(&file) } {
            let pdf_version = parse_pdf_header_version(&mmap);
            if pdf_version.is_none() {
                return Err(CadError::parse_error(
                    "Invalid PDF header (expected %PDF-x.y signature)",
                ));
            }
            let pdf = Pdf::new(Arc::new(mmap))
                .map_err(|e| CadError::parse_error(format!("Failed to parse PDF: {e:?}")))?;
            return Ok((pdf, pdf_version, len));
        }
    }

    let mut bytes = Vec::new();
    (&file)
        .take(MAX_PDF_INGEST_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| CadError::runtime(format!("Failed to read PDF {}: {e}", path.display())))?;
    if bytes.is_empty() {
        return Err(CadError::empty_drawing(path.display().to_string()));
    }
    if bytes.len() as u64 > MAX_PDF_INGEST_BYTES {
        return Err(CadError::resource_memory_limit(format!(
            "PDF {} exceeds MAX_PDF_INGEST_BYTES ({MAX_PDF_INGEST_BYTES})",
            path.display()
        )));
    }
    let pdf_version = parse_pdf_header_version(&bytes);
    if pdf_version.is_none() {
        return Err(CadError::parse_error(
            "Invalid PDF header (expected %PDF-x.y signature)",
        ));
    }
    let len = bytes.len() as u64;
    let pdf = Pdf::new(Arc::new(bytes))
        .map_err(|e| CadError::parse_error(format!("Failed to parse PDF: {e:?}")))?;
    Ok((pdf, pdf_version, len))
}

#[inline]
fn is_pdf_delim_or_ws(b: u8) -> bool {
    matches!(
        b,
        0 | b'\t'
            | b'\n'
            | 0x0C
            | b'\r'
            | b' '
            | b'('
            | b')'
            | b'<'
            | b'>'
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'/'
            | b'%'
    )
}

/// Guard against `hayro-interpret` `Context::save_state()` unbounded `q` stack growth
/// (`LaurenzV/hayro#1392`), which can abort via allocator OOM outside `catch_unwind`.
pub(crate) fn preflight_page_q_depth(page: &Page<'_>) -> Result<(), CadError> {
    let Some(stream) = page.page_stream() else {
        return Ok(());
    };
    if stream.len() > MAX_PDF_CONTENT_STREAM_BYTES {
        return Err(CadError::resource_memory_limit(format!(
            "PDF content stream is {} bytes, exceeding MAX_PDF_CONTENT_STREAM_BYTES ({MAX_PDF_CONTENT_STREAM_BYTES})",
            stream.len()
        )));
    }
    scan_content_stream_q_depth(stream)
}

/// Scan raw PDF content-stream operator tokens outside comments, literal strings, hex strings,
/// and inline-image payloads? Inline images (`BI ... ID ... EI`) can contain arbitrary bytes;
/// bail safely on `q` depth threshold only outside strings/comments/names.
pub(crate) fn scan_content_stream_q_depth(stream: &[u8]) -> Result<(), CadError> {
    let mut i = 0usize;
    let mut depth = 0usize;
    let len = stream.len();
    while i < len {
        let b = stream[i];
        match b {
            b'%' => {
                while i < len && stream[i] != b'\n' && stream[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                let mut paren = 1usize;
                i += 1;
                while i < len && paren > 0 {
                    match stream[i] {
                        b'\\' => i = (i + 2).min(len),
                        b'(' => {
                            paren += 1;
                            i += 1;
                        }
                        b')' => {
                            paren -= 1;
                            i += 1;
                        }
                        _ => i += 1,
                    }
                }
            }
            b'<' if stream.get(i + 1) == Some(&b'<') => i += 2,
            b'<' => {
                i += 1;
                while i < len && stream[i] != b'>' {
                    i += 1;
                }
                i = (i + 1).min(len);
            }
            b'/' => {
                i += 1;
                while i < len && !is_pdf_delim_or_ws(stream[i]) {
                    i += 1;
                }
            }
            b if is_pdf_delim_or_ws(b) => i += 1,
            _ => {
                let start = i;
                while i < len && !is_pdf_delim_or_ws(stream[i]) {
                    i += 1;
                }
                match &stream[start..i] {
                    b"q" => {
                        depth += 1;
                        if depth > MAX_PDF_Q_STACK_DEPTH {
                            return Err(CadError::resource_limit(format!(
                                "PDF graphics state stack depth exceeded {MAX_PDF_Q_STACK_DEPTH} (hayro#1392 guard)"
                            )));
                        }
                    }
                    b"Q" => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Exact Liang–Barsky clipping of a 2D line segment against an axis-aligned rectangle.
pub(crate) fn clip_segment_rect(
    p0: [f64; 2],
    p1: [f64; 2],
    rect: Rect,
) -> Option<([f64; 2], [f64; 2])> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let edges = [
        (-dx, p0[0] - rect.x0),
        (dx, rect.x1 - p0[0]),
        (-dy, p0[1] - rect.y0),
        (dy, rect.y1 - p0[1]),
    ];
    for (p, q) in edges {
        if p.abs() <= 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    let a = [p0[0] + t0 * dx, p0[1] + t0 * dy];
    let b = [p0[0] + t1 * dx, p0[1] + t1 * dy];
    Some((a, b))
}

/// Split an open polyline into contiguous runs clipped against an axis-aligned rectangle.
pub(crate) fn clip_polyline_rect(pts: &[[f64; 2]], rect: Rect) -> Vec<Vec<[f64; 2]>> {
    let mut runs: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut cur: Vec<[f64; 2]> = Vec::new();
    for w in pts.windows(2) {
        match clip_segment_rect(w[0], w[1], rect) {
            Some((a, b)) => {
                if (a[0] - b[0]).hypot(a[1] - b[1]) <= 1e-6 {
                    continue;
                }
                let continues = cur
                    .last()
                    .is_some_and(|prev| (prev[0] - a[0]).hypot(prev[1] - a[1]) <= 1e-4);
                if continues {
                    cur.push(b);
                } else {
                    if cur.len() >= 2 {
                        runs.push(std::mem::take(&mut cur));
                    } else {
                        cur.clear();
                    }
                    cur.push(a);
                    cur.push(b);
                }
            }
            None => {
                if cur.len() >= 2 {
                    runs.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
        }
    }
    if cur.len() >= 2 {
        runs.push(cur);
    }
    runs
}

fn clip_poly_edge(
    input: &[[f64; 2]],
    inside: impl Fn([f64; 2]) -> bool,
    intersect: impl Fn([f64; 2], [f64; 2]) -> [f64; 2],
) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(input.len());
    let Some(&mut_prev_init) = input.last() else {
        return out;
    };
    let mut prev = mut_prev_init;
    let mut prev_in = inside(prev);
    for &cur in input {
        let cur_in = inside(cur);
        if cur_in {
            if !prev_in {
                out.push(intersect(prev, cur));
            }
            out.push(cur);
        } else if prev_in {
            out.push(intersect(prev, cur));
        }
        prev = cur;
        prev_in = cur_in;
    }
    out
}

fn intersect_x(a: [f64; 2], b: [f64; 2], x: f64) -> [f64; 2] {
    let dx = b[0] - a[0];
    let t = if dx.abs() <= 1e-12 { 0.0 } else { (x - a[0]) / dx };
    [x, a[1] + t * (b[1] - a[1])]
}

fn intersect_y(a: [f64; 2], b: [f64; 2], y: f64) -> [f64; 2] {
    let dy = b[1] - a[1];
    let t = if dy.abs() <= 1e-12 { 0.0 } else { (y - a[1]) / dy };
    [a[0] + t * (b[0] - a[0]), y]
}

/// Remove consecutive exact duplicate vertices, closing duplicate (`last == first`),
/// and degenerate zero-area backtrack spurs (`[.., a, b, a, ..]`) from a closed polygon loop.
pub(crate) fn dedup_closed_polygon(input: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(input.len());
    for p in input {
        if pts.last().is_none_or(|prev| prev[0] != p[0] || prev[1] != p[1]) {
            pts.push(p);
        }
    }
    loop {
        let mut changed = false;
        while pts.len() >= 2 && pts[0] == pts[pts.len() - 1] {
            pts.pop();
            changed = true;
        }
        if pts.len() >= 3 {
            let n = pts.len();
            let mut drop_idx: Option<(usize, usize)> = None;
            for i in 0..n {
                let prev = pts[(i + n - 1) % n];
                let next = pts[(i + 1) % n];
                if prev == next {
                    drop_idx = Some((i, (i + 1) % n));
                    break;
                }
            }
            if let Some((a, b)) = drop_idx {
                let (hi, lo) = if a > b { (a, b) } else { (b, a) };
                pts.remove(hi);
                pts.remove(lo);
                changed = true;
            }
        }
        if !changed || pts.len() < 3 {
            break;
        }
    }
    let mut deduped: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for p in pts {
        if deduped.last().is_none_or(|prev| prev[0] != p[0] || prev[1] != p[1]) {
            deduped.push(p);
        }
    }
    while deduped.len() >= 2 && deduped[0] == deduped[deduped.len() - 1] {
        deduped.pop();
    }
    if deduped.len() >= 3 { deduped } else { Vec::new() }
}

/// Exact Sutherland–Hodgman clipping of a closed polygon against an axis-aligned rectangle.
pub(crate) fn clip_polygon_rect(pts: &[[f64; 2]], rect: Rect) -> Vec<[f64; 2]> {
    if pts.len() < 3 {
        return Vec::new();
    }
    let p = clip_poly_edge(pts, |v| v[0] >= rect.x0, |a, b| intersect_x(a, b, rect.x0));
    let p = clip_poly_edge(&p, |v| v[0] <= rect.x1, |a, b| intersect_x(a, b, rect.x1));
    let p = clip_poly_edge(&p, |v| v[1] >= rect.y0, |a, b| intersect_y(a, b, rect.y0));
    let p = clip_poly_edge(&p, |v| v[1] <= rect.y1, |a, b| intersect_y(a, b, rect.y1));
    dedup_closed_polygon(p)
}

/// Compute clipped area of the transformed image pixel rectangle `[0, img_w] x [0, img_h]`
/// inside `clip_rect`. In `hayro-interpret 0.10`, `ImageDrawProps::transform` maps image pixel
/// coordinates (not the unit square `[0, 1]^2`) into page space (`x_object/image.rs:145-153`).
pub(crate) fn image_rect_intersection_area(
    aff: Affine,
    img_w: f64,
    img_h: f64,
    clip_rect: Rect,
) -> f64 {
    if !img_w.is_finite() || !img_h.is_finite() || img_w <= 0.0 || img_h <= 0.0 {
        return 0.0;
    }
    let quad: [[f64; 2]; 4] = [
        Point::new(0.0, 0.0),
        Point::new(img_w, 0.0),
        Point::new(img_w, img_h),
        Point::new(0.0, img_h),
    ]
    .map(|p| {
        let t = aff * p;
        [t.x, t.y]
    });
    if quad.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return 0.0;
    }
    let clipped = clip_polygon_rect(&quad, clip_rect);
    cad_kernel::contour_signed_area(&clipped).abs()
}

/// True when an RGB ink color is near-black paper plotting ink (safe to remap to ACI 7 for
/// stroke/text polarity; never apply to fills/white masks).
#[inline]
pub(crate) fn is_near_black_rgb(rgb: [u8; 3]) -> bool {
    rgb[0] <= 15 && rgb[1] <= 15 && rgb[2] <= 15
}

/// True when an RGB color is near-white paper/mask color.
#[inline]
pub(crate) fn is_near_white_rgb(rgb: [u8; 3]) -> bool {
    rgb[0] >= 245 && rgb[1] >= 245 && rgb[2] >= 245
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_depth_guard_rejects_flood_and_ignores_strings_comments_and_names() {
        let mut flood = vec![b'q'; 0];
        for _ in 0..10_000 {
            flood.extend_from_slice(b"q ");
        }
        let err = scan_content_stream_q_depth(&flood).unwrap_err();
        assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);

        // 1000 `q` tokens inside literal strings, hex strings, comments, and names must pass.
        let benign = format!(
            "% {}\n({}) Tj <717171> Tj /q1 gs q Q\n",
            "q ".repeat(600),
            "q ".repeat(600)
        );
        scan_content_stream_q_depth(benign.as_bytes()).expect("benign q text must pass");
    }

    #[test]
    fn image_clip_area_survives_large_page_translation() {
        let o = 1_000_000_000.;
        let page = Rect::new(o, o, o + 3., o + 2.);
        assert_eq!(image_rect_intersection_area(Affine::translate((o, o)), 4., 3., page), 6.);
    }

    #[test]
    fn exact_rect_clipping_and_image_coverage_area() {
        let rect = Rect::new(10.0, 20.0, 50.0, 60.0);
        let seg = clip_segment_rect([0.0, 40.0], [100.0, 40.0], rect).expect("clipped seg");
        assert!((seg.0[0] - 10.0).abs() < 1e-9 && (seg.1[0] - 50.0).abs() < 1e-9);
        assert!(clip_segment_rect([0.0, 10.0], [100.0, 10.0], rect).is_none());

        let runs = clip_polyline_rect(&[[0.0, 30.0], [60.0, 30.0], [60.0, 50.0], [0.0, 50.0]], rect);
        assert_eq!(runs.len(), 2);
        assert!((runs[0][0][0] - 10.0).abs() < 1e-9 && (runs[0][1][0] - 50.0).abs() < 1e-9);

        let poly = clip_polygon_rect(&[[0.0, 0.0], [30.0, 0.0], [30.0, 100.0], [0.0, 100.0]], rect);
        assert_eq!(poly.len(), 4);
        assert!(poly.iter().all(|p| p[0] >= 10.0 - 1e-9 && p[0] <= 30.0 + 1e-9));

        // Vertex lying directly on clip edge must not emit duplicate vertices; degenerate
        // collinear / backtrack-spur loops must collapse to empty.
        let on_edge = clip_polygon_rect(&[[0.0, 30.0], [10.0, 30.0], [10.0, 50.0], [0.0, 50.0]], rect);
        assert!(on_edge.is_empty(), "collinear on-edge sliver must vanish, got {on_edge:?}");
        let spur = dedup_closed_polygon(vec![[1.0, 1.0], [0.0, 1.0], [0.0, 0.0], [0.0, 1.0]]);
        assert!(spur.is_empty(), "zero-area backtrack spur must vanish, got {spur:?}");

        // Real multi-pixel image (4367x3214, matching `hayro-interpret` pixel-space CTM):
        // shifted so half falls outside [0,0..100,100] -> clipped area must equal 5000 (not ~1e-3!).
        let page = Rect::new(0.0, 0.0, 100.0, 100.0);
        let aff = Affine::new([100.0 / 4367.0, 0.0, 0.0, -100.0 / 3214.0, 50.0, 100.0]);
        let area = image_rect_intersection_area(aff, 4367.0, 3214.0, page);
        assert!((area - 5000.0).abs() < 1e-4, "expected 5000.0, got {area}");
    }
}
