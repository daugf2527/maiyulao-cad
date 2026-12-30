//! Bounded I/O, `q`/`Q` stack-depth preflight (`hayro#1392`), exact axis-aligned rectangle
//! clipping (Liang–Barsky / Sutherland–Hodgman), and ink-polarity helpers for vector PDF ingest.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

mod content;
use content::stream_decoded_len;
use hayro_interpret::hayro_syntax::object::{Array, Stream};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::{Affine, Point, Rect};

use crate::error_classify::CadError;

/// Hard ceiling for PDF input files mapped or read into memory (256 MiB).
pub(crate) const MAX_PDF_INGEST_BYTES: u64 = 256 * 1024 * 1024;
/// Hard ceiling for the private `MaiyulaoPlacementsV1` origin table that `pdf_origin` writes and
/// reads back (64 MiB). Page content streams are not bound by it: they are admitted against the
/// process working-set budget by [`preflight_page_content`] (#1008).
pub(crate) const MAX_PDF_CONTENT_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Page dictionary key holding one content stream or an array of them (ISO 32000-2 §7.7.3.3).
const CONTENTS_KEY: &[u8] = b"Contents";
/// Fixed output window used to measure inflated content without materializing it.
const INFLATE_COUNT_WINDOW: usize = 32 * 1024;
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

/// Admit a page's decoded content against the process working-set budget, then guard against
/// `hayro-interpret` `Context::save_state()` unbounded `q` stack growth (`LaurenzV/hayro#1392`),
/// which can abort via allocator OOM outside `catch_unwind`.
///
/// `hayro-syntax` `Page::page_stream()` inflates every `/Contents` stream into one cached buffer
/// with no size limit, so a fixed ceiling checked after that call neither stops a decompression
/// bomb from allocating nor admits large legitimate pages such as our own krilla `render` output
/// (#1008). The decoded size is measured first in a fixed window and charged to `memory_budget`;
/// keep the returned reservation alive while the page is interpreted.
pub(crate) fn preflight_page_content(
    page: &Page<'_>,
) -> Result<crate::memory_budget::Reservation<'static>, CadError> {
    let decoded = page_content_decoded_len(page, crate::memory_budget::effective_limit())?;
    let reservation = crate::memory_budget::reserve_typed("PDF page content stream", decoded)?;
    if let Some(stream) = page.page_stream() {
        scan_content_stream_q_depth(stream)?;
    }
    Ok(reservation)
}

/// Decoded length of a page's `/Contents`, mirroring `Page::page_stream()` without retaining the
/// bytes: one separator byte after each array element, an element that fails to decode skipped,
/// and a single stream that fails to decode opening the page empty. Output exceeding the remaining
/// budget, and filter chains whose decoding cost cannot be bounded, fail before the page stream
/// is materialized.
/// A stream with a valid `/Predictor` is charged its codec output, the predictor step's peak
/// buffer, which is never below the bytes the predictor leaves in the page stream.
pub(crate) fn page_content_decoded_len(page: &Page<'_>, cap: usize) -> Result<usize, CadError> {
    let dict = page.raw();
    let total = if let Some(stream) = dict.get::<Stream<'_>>(CONTENTS_KEY) {
        stream_decoded_len(&stream, cap)?.unwrap_or(0)
    } else if let Some(array) = dict.get::<Array<'_>>(CONTENTS_KEY) {
        let mut total = 0usize;
        for stream in array.filter_iter::<Stream<'_>>() {
            if let Some(len) = stream_decoded_len(&stream, cap.saturating_sub(total))? {
                total = total.saturating_add(len).saturating_add(1);
            }
            if total > cap {
                break;
            }
        }
        total
    } else {
        0
    };
    if total > cap {
        return Err(CadError::resource_memory_limit(format!(
            "PDF page content stream decodes to at least {total} bytes, exceeding the {cap}-byte working-set budget"
        )));
    }
    Ok(total)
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
    use std::io::Write;

    const MIB: usize = 1024 * 1024;

    enum Enc {
        Raw,
        Filtered(&'static str),
        Zlib,
        BareDeflate,
    }

    fn encode(data: &[u8], enc: &Enc) -> (Vec<u8>, &'static str) {
        let level = flate2::Compression::fast();
        match enc {
            Enc::Raw => (data.to_vec(), ""),
            Enc::Filtered(filter) => (data.to_vec(), filter),
            Enc::Zlib => {
                let mut e = flate2::write::ZlibEncoder::new(Vec::new(), level);
                e.write_all(data).expect("zlib");
                (e.finish().expect("zlib"), " /Filter /FlateDecode")
            }
            Enc::BareDeflate => {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), level);
                e.write_all(data).expect("deflate");
                (e.finish().expect("deflate"), " /Filter /FlateDecode")
            }
        }
    }

    /// One-page PDF whose `/Contents` is absent, one stream, or an array of streams.
    fn one_page_pdf(contents: &[(&[u8], Enc)], as_array: bool) -> Pdf {
        let refs: Vec<String> = (0..contents.len()).map(|i| format!("{} 0 R", i + 4)).collect();
        let entry = match (contents.is_empty(), as_array) {
            (true, _) => String::new(),
            (false, true) => format!(" /Contents [{}]", refs.join(" ")),
            (false, false) => format!(" /Contents {}", refs[0]),
        };
        let mut objects: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >>{entry} >>")
                .into_bytes(),
        ];
        for (data, enc) in contents {
            let (payload, filter) = encode(data, enc);
            let mut obj = format!("<< /Length {}{filter} >>\nstream\n", payload.len()).into_bytes();
            obj.extend_from_slice(&payload);
            obj.extend_from_slice(b"\nendstream");
            objects.push(obj);
        }
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(obj);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1)
                .as_bytes(),
        );
        Pdf::new(Arc::new(pdf)).expect("synthetic PDF parses")
    }

    fn page_stream_len(pdf: &Pdf) -> usize {
        pdf.pages()[0].page_stream().map_or(0, <[u8]>::len)
    }

    #[test]
    fn content_wrapped_and_lzw_streams_obey_the_remaining_page_budget() {
        // A tiny "q 0 0 m 1 1 l S Q" page in two common ASCII envelopes.
        let ascii85 = br#"Gap9`0MjH"aAjon0N?+j#Z_36!$M"<Yl~>"#;
        let hex = b"789c2b5430503050c85530543054c851085608040020f703b1>";
        let lzw = [128, 28, 68, 5, 24, 8]; // clear, 'q', space, 'Q', EOD
        let runs = [2, b'q', b' ', b'Q', 128];
        let cases: &[(&[u8], &'static str, usize)] = &[
            (ascii85, " /Filter [/ASCII85Decode /FlateDecode]", 17),
            (hex, " /Filter [/ASCIIHexDecode /FlateDecode]", 17),
            (&lzw, " /Filter /LZWDecode", 3),
            // Previously defined entry 258, then the special next entry 260.
            (&[128, 28, 68, 16, 40, 33, 70, 2], " /Filter /LZWDecode", 8),
            (b"801c44051808>", " /Filter [/ASCIIHexDecode /LZWDecode]", 3),
            (&runs, " /Filter /RunLengthDecode", 3),
            (b"z~>", " /Filter /ASCII85Decode", 4),
            (b" 71 2>", " /Filter /ASCIIHexDecode", 2),
        ];
        for &(data, filter, size) in cases {
            let pdf = one_page_pdf(&[(b"q", Enc::Raw), (data, Enc::Filtered(filter))], true);
            let expected = size + 3; // q and both array separators
            let page = &pdf.pages()[0];
            let err = page_content_decoded_len(page, expected - 1).unwrap_err();
            assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
            assert_eq!(page_content_decoded_len(page, expected).unwrap(), expected, "{filter}");
            assert_eq!(page_stream_len(&pdf), expected, "{filter}");
        }
    }

    #[test]
    fn content_wrapped_flate_stops_within_one_count_window() {
        let paths = b"0 0 m 10 10 l S\n".repeat(4000);
        let (compressed, _) = encode(&paths, &Enc::Zlib);
        let hex: String = compressed.iter().map(|b| format!("{b:02x}")).collect();
        let enc = Enc::Filtered(" /Filter [/ASCIIHexDecode /FlateDecode]");
        let pdf = one_page_pdf(&[(hex.as_bytes(), enc)], false);
        let page = &pdf.pages()[0];
        let cap = 1024;
        let err = crate::memory_budget::with_test_limit(cap, || {
            preflight_page_content(page).unwrap_err()
        });
        assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
        let count = err.message().split_whitespace()
            .find_map(|w| w.parse::<usize>().ok()).expect("byte count");
        assert!(count > cap && count <= cap + INFLATE_COUNT_WINDOW);
        assert_eq!(page_content_decoded_len(page, paths.len()).unwrap(), paths.len());
        assert_eq!(page_stream_len(&pdf), paths.len());
    }

    #[test]
    fn content_unmeasurable_filters_fail_closed_before_decoding() {
        // Deliberate tightening (#1036): hayro decodes these chains, but the preflight has no
        // bounded counter for a codec feeding another filter or for stacked wrappers, so the page
        // is refused with the chain named instead of being decoded unbounded.
        let (zlib, _) = encode(b"q Q", &Enc::Zlib);
        let (zlib_zlib, _) = encode(&zlib, &Enc::Zlib);
        let hex_zlib: String = zlib.iter().map(|b| format!("{b:02x}")).collect();
        let (zlib_hex_zlib, _) = encode(format!("{hex_zlib}>").as_bytes(), &Enc::Zlib);
        let hex_hex_zlib: String = format!("{hex_zlib}>").bytes().map(|b| format!("{b:02x}")).collect();
        let hex_hex_zlib = format!("{hex_hex_zlib}>");
        let lzw = [128u8, 28, 68, 5, 24, 8]; // clear, 'q', space, 'Q', EOD
        let (zlib_lzw, _) = encode(&lzw, &Enc::Zlib);
        let deep = format!(" /Filter [{}/FlateDecode]", "/ASCIIHexDecode ".repeat(20));
        let deep: &'static str = Box::leak(deep.into_boxed_str());
        let cases: &[(&[u8], &'static str, &str, Option<usize>)] = &[
            (b"3731>", " /Filter [/ASCIIHexDecode /ASCIIHexDecode]", "[/ASCIIHexDecode /ASCIIHexDecode]", None),
            (b"3731>", " /Filter [/ASCII85Decode /ASCIIHexDecode /FlateDecode]", "[/ASCII85Decode /ASCIIHexDecode /FlateDecode]", None),
            (&zlib, " /Filter [/FlateDecode /ASCIIHexDecode]", "[/FlateDecode /ASCIIHexDecode]", None),
            // Chains real writers occasionally emit and the page reader decodes in full.
            (&zlib_zlib, " /Filter [/FlateDecode /FlateDecode]", "[/FlateDecode /FlateDecode]", Some(3)),
            (&zlib_zlib, " /Filter [/Fl /Fl]", "[/Fl /Fl]", None),
            (&zlib_hex_zlib, " /Filter [/FlateDecode /ASCIIHexDecode /FlateDecode]", "[/FlateDecode /ASCIIHexDecode /FlateDecode]", Some(3)),
            (hex_hex_zlib.as_bytes(), " /Filter [/ASCIIHexDecode /ASCIIHexDecode /FlateDecode]", "[/ASCIIHexDecode /ASCIIHexDecode /FlateDecode]", Some(3)),
            (&zlib_lzw, " /Filter [/FlateDecode /LZWDecode]", "[/FlateDecode /LZWDecode]", Some(3)),
            // An adversarial chain is quoted in part, never in full.
            (b"", deep, "[/ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode /ASCIIHexDecode ...]", None),
        ];
        for &(data, filter, quoted, hayro_len) in cases {
            for pdf in [
                one_page_pdf(&[(data, Enc::Filtered(filter))], false),
                one_page_pdf(&[(b"q", Enc::Raw), (data, Enc::Filtered(filter))], true),
            ] {
                let page = &pdf.pages()[0];
                let err = preflight_page_content(page).unwrap_err();
                assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit, "{filter}");
                let msg = err.message();
                assert!(msg.contains("cannot be measured"), "{filter}: {msg}");
                assert!(msg.contains(&format!("filter chain {quoted} ")), "{filter}: {msg}");
                // A property of the file: no working-set setting admits it.
                assert!(!err.to_string().contains("available budget"), "{filter}: {err}");
                assert!(!err.hint().contains("CADPEEK_WORKING_SET_MB"), "{filter}");
                let err = page_content_decoded_len(page, usize::MAX).unwrap_err();
                assert!(err.message().contains("cannot be measured"), "{filter}");
            }
            if let Some(len) = hayro_len {
                let pdf = one_page_pdf(&[(data, Enc::Filtered(filter))], false);
                assert_eq!(page_stream_len(&pdf), len, "{filter}: hayro decodes it");
            }
        }
    }

    #[test]
    fn content_oversized_wrapper_output_reports_its_byte_count_not_unmeasurable() {
        // Incompressible bytes, so the hex envelope's decoded zlib payload, which hayro holds
        // whole before inflating, is itself above the budget.
        let mut seed = 0xD1B5_4A32_D192_ED03_u64;
        let noise: Vec<u8> = (0..256 * 1024)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        let (zlib, _) = encode(&noise, &Enc::Zlib);
        let hex: String = zlib.iter().map(|b| format!("{b:02x}")).collect();
        let hex = format!("{hex}>");
        for filter in [
            " /Filter [/ASCIIHexDecode /FlateDecode]",
            " /Filter [/ASCIIHexDecode /LZWDecode]",
        ] {
            let pdf = one_page_pdf(&[(hex.as_bytes(), Enc::Filtered(filter))], false);
            let page = &pdf.pages()[0];
            for cap in [1, 1024, INFLATE_COUNT_WINDOW, INFLATE_COUNT_WINDOW + 1, 128 * 1024] {
                let err = page_content_decoded_len(page, cap).unwrap_err();
                assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit, "{filter} {cap}");
                let msg = err.message();
                assert!(msg.contains("decodes to at least"), "{filter} {cap}: {msg}");
                let counted: usize = msg
                    .split_whitespace()
                    .find_map(|w| w.parse().ok())
                    .expect("byte count in message");
                let ceiling = cap.max(INFLATE_COUNT_WINDOW) + INFLATE_COUNT_WINDOW;
                assert!(counted > cap && counted <= ceiling, "{filter} {cap}: {msg}");
            }
        }
        // With room for the envelope's output the same Flate stream is admitted at hayro's exact
        // length.
        let pdf = one_page_pdf(&[(hex.as_bytes(), Enc::Filtered(" /Filter [/ASCIIHexDecode /FlateDecode]"))], false);
        let cap = zlib.len().max(noise.len());
        assert_eq!(page_content_decoded_len(&pdf.pages()[0], cap).unwrap(), noise.len());
        assert_eq!(page_stream_len(&pdf), noise.len());
    }

    /// Predictor rows as hayro reads them: PNG (10-15) drops one tag byte per `row_len + 1` bytes
    /// of codec output, TIFF (2) keeps every byte.
    fn predicted_len(codec_output: usize, png_row_len: Option<usize>) -> usize {
        png_row_len.map_or(codec_output, |row| codec_output - codec_output.div_ceil(row + 1))
    }

    /// A valid predictor stream is admitted and charged its codec output, which is never below
    /// what hayro's predictor leaves in the page stream, alone and inside an array.
    fn assert_predictor_stream_is_charged_its_codec_output(
        data: &[u8],
        filter: &'static str,
        codec_output: usize,
        png_row_len: Option<usize>,
    ) {
        let predicted = predicted_len(codec_output, png_row_len);
        let single = one_page_pdf(&[(data, Enc::Filtered(filter))], false);
        let array = one_page_pdf(
            &[(b"q", Enc::Raw), (data, Enc::Filtered(filter)), (b"Q", Enc::Raw)],
            true,
        );
        // `q`, `Q` and one separator after each of the three elements.
        for (pdf, charged, materialized) in [
            (&single, codec_output, predicted),
            (&array, codec_output + 5, predicted + 5),
        ] {
            let page = &pdf.pages()[0];
            let counted = page_content_decoded_len(page, usize::MAX)
                .unwrap_or_else(|e| panic!("{filter}: {}", e.message()));
            assert_eq!(counted, charged, "{filter}");
            assert_eq!(page_stream_len(pdf), materialized, "{filter}: hayro page stream");
            assert!(counted >= page_stream_len(pdf), "{filter}");
            let content_budget = preflight_page_content(page).expect(filter);
            assert_eq!(content_budget.bytes(), charged, "{filter}");
            let err = page_content_decoded_len(page, charged - 1).unwrap_err();
            assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit, "{filter}");
        }
    }

    #[test]
    fn content_valid_predictor_streams_are_admitted_at_their_codec_output() {
        // Three-byte PNG rows behind None, Sub, Up, Avg and Paeth tags, then a tag hayro does not
        // know and copies unfiltered.
        let png_rows: Vec<u8> = [
            &[0, b'q', b' ', b'Q'][..],
            &[1, b'q', 0xAF, 0x31],
            &[2, 0, 0, 0],
            &[3, 1, 2, 3],
            &[4, 9, 9, 9],
            &[7, b'a', b'b', b'c'],
        ]
        .concat();
        let mut short_tail = png_rows.clone();
        short_tail.extend_from_slice(&[0, b'x']);
        let mut lone_tag = png_rows.clone();
        lone_tag.push(0);
        let tiff = b"q 1 0 0 1 5 5 cm Q\n".to_vec();
        let zlib = |data: &[u8]| encode(data, &Enc::Zlib).0;
        let hex: String = zlib(&png_rows).iter().map(|b| format!("{b:02x}")).collect();
        let lzw = [128u8, 28, 68, 5, 24, 8]; // clear, 'q', space, 'Q', EOD
        let cases: Vec<(Vec<u8>, &'static str, usize, Option<usize>)> = vec![
            (zlib(&png_rows), " /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 3 >>", 24, Some(3)),
            (zlib(&short_tail), " /Filter /FlateDecode /DecodeParms << /Predictor 10 /Columns 3 >>", 26, Some(3)),
            (zlib(&lone_tag), " /Filter /FlateDecode /DecodeParms << /Predictor 15 /Columns 3 >>", 25, Some(3)),
            (zlib(&png_rows), " /Filter /FlateDecode /DecodeParms << /Predictor 11 /Colors 3 /Columns 2 >>", 24, Some(6)),
            (zlib(&png_rows), " /Filter /FlateDecode /DecodeParms << /Predictor 14 /BitsPerComponent 16 /Columns 2 >>", 24, Some(4)),
            (zlib(&png_rows), " /Filter /FlateDecode /DecodeParms << /Predictor 13 /BitsPerComponent 1 /Columns 9 >>", 24, Some(2)),
            (hex.into_bytes(), " /Filter [/ASCIIHexDecode /FlateDecode] /DecodeParms [null << /Predictor 12 /Columns 3 >>]", 24, Some(3)),
            (lzw.to_vec(), " /Filter /LZWDecode /DecodeParms << /Predictor 10 /Columns 2 >>", 3, Some(2)),
            // TIFF rows of every bit depth, each ending in a partial row.
            (zlib(&tiff), " /Filter /FlateDecode /DecodeParms << /Predictor 2 /Columns 4 >>", 19, None),
            (zlib(&tiff), " /Filter /FlateDecode /DecodeParms << /Predictor 2 /Colors 2 /BitsPerComponent 16 /Columns 3 >>", 19, None),
            (zlib(&tiff), " /Filter /FlateDecode /DecodeParms << /Predictor 2 /BitsPerComponent 4 /Columns 5 >>", 19, None),
            (zlib(&tiff), " /Filter /FlateDecode /DecodeParms << /Predictor 2 /Colors 3 /BitsPerComponent 2 /Columns 3 >>", 19, None),
            (zlib(&tiff), " /Filter /FlateDecode /DecodeParms << /Predictor 2 /BitsPerComponent 1 /Columns 12 >>", 19, None),
            (lzw.to_vec(), " /Filter /LZWDecode /DecodeParms << /Predictor 2 /Columns 3 >>", 3, None),
        ];
        for (data, filter, codec_output, png_row_len) in &cases {
            assert_predictor_stream_is_charged_its_codec_output(data, filter, *codec_output, *png_row_len);
        }
    }

    #[test]
    fn content_predictor_flate_bomb_is_rejected_by_byte_count_not_as_unmeasurable() {
        let bomb = vec![0u8; 32 * MIB];
        for filter in [
            " /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 1000 >>",
            " /Filter /FlateDecode /DecodeParms << /Predictor 2 /Colors 4 /Columns 1000 >>",
        ] {
            let (zlib, _) = encode(&bomb, &Enc::Zlib);
            let pdf = one_page_pdf(&[(&zlib, Enc::Filtered(filter))], false);
            let err = crate::memory_budget::with_test_limit(MIB, || {
                preflight_page_content(&pdf.pages()[0]).unwrap_err()
            });
            assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit, "{filter}");
            let msg = err.message();
            assert!(msg.contains("decodes to at least"), "{filter}: {msg}");
            let counted: usize = msg
                .split_whitespace()
                .find_map(|w| w.parse().ok())
                .expect("byte count in message");
            assert!(counted > MIB && counted <= MIB + INFLATE_COUNT_WINDOW, "{filter}: {msg}");
        }
    }

    #[test]
    fn content_predictor_charge_bounds_page_stream_on_generated_inputs() {
        // Valid, truncated and garbled codec payloads behind every predictor family: the charge is
        // the codec output and hayro's page stream is exactly what the predictor keeps of it.
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let body = b"0 0 m 10 10 l S q 1 0 0 1 5 5 cm Q\n".repeat(300);
        let (zlib, _) = encode(&body, &Enc::Zlib);
        let filters: [(&'static str, Option<usize>); 6] = [
            (" /Filter /FlateDecode /DecodeParms << /Predictor 2 /Columns 7 >>", None),
            (" /Filter /FlateDecode /DecodeParms << /Predictor 2 /Colors 3 /BitsPerComponent 16 /Columns 5 >>", None),
            (" /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 7 >>", Some(7)),
            (" /Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 2 /BitsPerComponent 4 /Columns 9 >>", Some(9)),
            (" /Filter /LZWDecode /DecodeParms << /Predictor 2 /BitsPerComponent 2 /Columns 11 >>", None),
            (" /Filter /LZWDecode /DecodeParms << /Predictor 11 /Columns 5 >>", Some(5)),
        ];
        for i in 0..3000 {
            let (filter, png_row_len) = filters[i % filters.len()];
            let mut data: Vec<u8> = match i % 3 {
                0 => zlib.clone(),
                _ => (0..next() % 300).map(|_| next() as u8).collect(),
            };
            if !data.is_empty() && next() % 2 == 0 {
                data.truncate(next() as usize % data.len());
            }
            let pdf = one_page_pdf(&[(&data, Enc::Filtered(filter))], false);
            let counted = page_content_decoded_len(&pdf.pages()[0], usize::MAX)
                .unwrap_or_else(|e| panic!("case {i} {filter}: {}", e.message()));
            let materialized = page_stream_len(&pdf);
            assert!(counted >= materialized, "case {i} {filter}");
            assert_eq!(materialized, predicted_len(counted, png_row_len), "case {i} {filter} {data:?}");
        }
    }

    /// Count a page holding the stream alone and as the middle of three array elements, and check
    /// both against hayro's own decoded page stream. `None` means hayro drops the stream.
    fn assert_counts_like_page_stream(data: &[u8], filter: &'static str, decoded: Option<usize>) {
        let single = one_page_pdf(&[(data, Enc::Filtered(filter))], false);
        let array = one_page_pdf(
            &[(b"q", Enc::Raw), (data, Enc::Filtered(filter)), (b"Q", Enc::Raw)],
            true,
        );
        for (pdf, expected) in [
            (&single, decoded.unwrap_or(0)),
            (&array, decoded.map_or(4, |n| n + 5)),
        ] {
            let page = &pdf.pages()[0];
            let counted = page_content_decoded_len(page, usize::MAX).unwrap_or_else(|e| {
                panic!("{filter}: {}", e.message());
            });
            assert_eq!(counted, expected, "{filter}");
            assert_eq!(page_stream_len(pdf), expected, "{filter}: hayro page stream");
            let content_budget = preflight_page_content(page).expect(filter);
            assert_eq!(content_budget.bytes(), expected, "{filter}");
        }
    }

    #[test]
    fn content_streams_hayro_cannot_decode_are_skipped_like_page_stream() {
        let (zlib, _) = encode(b"q Q", &Enc::Zlib);
        let hex_zlib: String = zlib.iter().map(|b| format!("{b:02x}")).collect();
        let bad_hex_tail = format!("{hex_zlib}g>");
        let cases: &[(&[u8], &'static str, Option<usize>)] = &[
            // Not DEFLATE data at all: hayro keeps the empty output.
            (b"invalid", " /Filter /FlateDecode", Some(0)),
            // Refers to six bytes before its start; hayro retries against a zero window.
            (&[131, 128, 66, 133, 64, 0], " /Filter /FlateDecode", Some(9)),
            // A truncated literal ends the data (PDFBOX-3990), a missing EOD or repeat byte fails.
            (&[2, b'q', b' ', b'Q', 5, b'a'], " /Filter /RunLengthDecode", Some(3)),
            (&[2, b'q', b' ', b'Q'], " /Filter /RunLengthDecode", None),
            (&[2, b'q', b' ', b'Q', 200], " /Filter /RunLengthDecode", None),
            (b"", " /Filter /RunLengthDecode", None),
            // `z` inside a group flushes the partial group first.
            (b"Gaz~>", " /Filter /ASCII85Decode", Some(5)),
            (b"Ga{~>", " /Filter /ASCII85Decode", None),
            (b"Gap9`0~>", " /Filter /ASCII85Decode", None),
            (b"uuuuu~>", " /Filter /ASCII85Decode", None),
            (b"7g>", " /Filter /ASCIIHexDecode", None),
            // clear, 'q', then code 300 while the next free code is 258.
            (&[128, 28, 101, 128], " /Filter /LZWDecode", None),
            // A leading Crypt filter is applied by `raw_data()`; a later one cannot decode.
            (&zlib, " /Filter [/Crypt /FlateDecode]", Some(3)),
            (&zlib, " /Filter [/FlateDecode /Crypt]", None),
            // An unknown filter name still takes its DecodeParms slot.
            (&zlib, " /Filter [/Foo /FlateDecode] /DecodeParms [<< /Predictor 12 >> null]", Some(3)),
            (&zlib, " /Filter [/Foo /FlateDecode] /DecodeParms [null << /Predictor 99 >>]", None),
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 2 /BitsPerComponent 3 >>", None),
            // Predictors hayro gives up on: unknown numbers, an empty row, an overflowing row.
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 3 >>", None),
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 16 >>", None),
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 0 >>", None),
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 2 /Colors 0 >>", None),
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 12 /Colors 4611686018427387904 /BitsPerComponent 16 >>", None),
            // Explicit /Predictor 1 is the identity.
            (&zlib, " /Filter /FlateDecode /DecodeParms << /Predictor 1 /Columns 0 >>", Some(3)),
            (&[0xFF, 0xD8], " /Filter /DCTDecode", None),
            (b"q", " /F (external.bin)", None),
            (bad_hex_tail.as_bytes(), " /Filter [/ASCIIHexDecode /FlateDecode]", None),
        ];
        for &(data, filter, decoded) in cases {
            assert_counts_like_page_stream(data, filter, decoded);
        }
    }

    #[test]
    fn content_truncated_or_corrupt_flate_keeps_the_partial_output_like_page_stream() {
        let body = b"0 0 m 10 10 l S\n".repeat(4000);
        let (zlib, _) = encode(&body, &Enc::Zlib);
        let (deflate, _) = encode(&body, &Enc::BareDeflate);
        let mut corrupt = zlib.clone();
        let middle = corrupt.len() / 2;
        corrupt[middle..middle + 16].fill(0xFF);
        let truncated_hex: String = zlib[..zlib.len() / 2].iter().map(|b| format!("{b:02x}")).collect();
        for (data, filter) in [
            (&zlib[..zlib.len() / 2], " /Filter /FlateDecode"),
            (&deflate[..deflate.len() / 3], " /Filter /FlateDecode"),
            (&corrupt[..], " /Filter /FlateDecode"),
            (truncated_hex.as_bytes(), " /Filter [/ASCIIHexDecode /FlateDecode]"),
        ] {
            let pdf = one_page_pdf(&[(data, Enc::Filtered(filter))], false);
            let counted = page_content_decoded_len(&pdf.pages()[0], usize::MAX).expect(filter);
            assert!(counted > 0 && counted < body.len(), "{filter}: {counted}");
            assert_eq!(counted, page_stream_len(&pdf), "{filter}");
        }

        // Partial output still counts against the budget.
        let bomb = vec![b' '; 32 * MIB];
        let (zlib, _) = encode(&bomb, &Enc::Zlib);
        let pdf = one_page_pdf(&[(&zlib[..zlib.len() * 3 / 4], Enc::Filtered(" /Filter /FlateDecode"))], false);
        let err = page_content_decoded_len(&pdf.pages()[0], MIB).unwrap_err();
        assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
        let counted: usize = err.message().split_whitespace()
            .find_map(|w| w.parse().ok()).expect("byte count");
        assert!(counted > MIB && counted <= MIB + INFLATE_COUNT_WINDOW, "{}", err.message());
    }

    #[test]
    fn content_wrapper_failure_drops_the_stream_even_when_its_codec_output_is_oversized() {
        // hayro decodes the whole hex envelope before inflating, so the bad tail drops the
        // stream and the 4 MiB inflation never happens.
        let (zlib, _) = encode(&vec![b' '; 4 * MIB], &Enc::Zlib);
        let hex: String = zlib.iter().map(|b| format!("{b:02x}")).collect();
        let bad = format!("{hex}g>");
        let enc = Enc::Filtered(" /Filter [/ASCIIHexDecode /FlateDecode]");
        let pdf = one_page_pdf(&[(bad.as_bytes(), enc)], false);
        assert_eq!(page_content_decoded_len(&pdf.pages()[0], 1024).expect("dropped"), 0);
        assert_eq!(page_stream_len(&pdf), 0);

        let good = format!("{hex}>");
        let enc = Enc::Filtered(" /Filter [/ASCIIHexDecode /FlateDecode]");
        let pdf = one_page_pdf(&[(good.as_bytes(), enc)], false);
        let err = page_content_decoded_len(&pdf.pages()[0], 1024).unwrap_err();
        assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
    }

    #[test]
    fn content_len_matches_page_stream_for_absent_empty_single_and_mixed_arrays() {
        let body = b"0 0 m 10 10 l S\n".repeat(1000);
        let cases: Vec<(Pdf, usize)> = vec![
            (one_page_pdf(&[], false), 0),
            (one_page_pdf(&[(&b""[..], Enc::Raw)], false), 0),
            (one_page_pdf(&[(&b"q"[..], Enc::Zlib)], false), 1),
            (one_page_pdf(&[(body.as_slice(), Enc::Zlib)], false), body.len()),
            (one_page_pdf(&[(body.as_slice(), Enc::BareDeflate)], false), body.len()),
            // Array elements are joined with one separator byte each, like `Page::page_stream()`.
            (
                one_page_pdf(
                    &[(&b"q"[..], Enc::Raw), (body.as_slice(), Enc::Zlib), (&b"Q"[..], Enc::BareDeflate)],
                    true,
                ),
                body.len() + 2 + 3,
            ),
        ];
        for (pdf, expected) in cases {
            let counted = page_content_decoded_len(&pdf.pages()[0], usize::MAX).expect("within budget");
            assert_eq!(counted, expected);
            assert_eq!(counted, page_stream_len(&pdf), "count must mirror hayro's decoded page stream");
            let content_budget = preflight_page_content(&pdf.pages()[0]).expect("small page is admitted");
            assert_eq!(content_budget.bytes(), expected, "reservation must charge exactly the decoded page stream");
        }
    }

    #[test]
    fn content_flate_bomb_is_rejected_with_byte_count_before_materialization() {
        // 32 MiB of spaces deflates to ~32 KiB: a classic bomb shape.
        let bomb = vec![b' '; 32 * MIB];
        for enc in [Enc::Zlib, Enc::BareDeflate] {
            let pdf = one_page_pdf(&[(bomb.as_slice(), enc)], false);
            let err = page_content_decoded_len(&pdf.pages()[0], MIB).unwrap_err();
            assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
            let msg = err.message();
            assert!(msg.contains("PDF page content stream decodes to at least"), "{msg}");
            assert!(msg.contains(&format!("{MIB}-byte working-set budget")), "{msg}");
            // Counting stops within one inflate window past the cap instead of inflating 32 MiB.
            let counted: usize = msg
                .split_whitespace()
                .find_map(|w| w.parse().ok())
                .expect("byte count in message");
            assert!(counted > MIB && counted <= MIB + INFLATE_COUNT_WINDOW, "{msg}");

            let err = crate::memory_budget::with_test_limit(4 * MIB, || {
                preflight_page_content(&pdf.pages()[0]).unwrap_err()
            });
            assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
            assert!(err.message().contains("bytes"), "{}", err.message());
        }
        // The cap is inclusive: a page decoding to exactly the budget is admitted.
        let exact = vec![b' '; MIB];
        let pdf = one_page_pdf(&[(exact.as_slice(), Enc::Zlib)], false);
        assert_eq!(page_content_decoded_len(&pdf.pages()[0], MIB).expect("exact fit"), MIB);
        assert!(page_content_decoded_len(&pdf.pages()[0], MIB - 1).is_err());
    }

    #[test]
    fn content_admits_self_export_scale_page_beyond_legacy_64mib_cap() {
        // krilla `render` writes a whole sheet into one FlateDecode stream (~240 B per visible
        // entity); 70 MiB is past the removed fixed 64 MiB ceiling that rejected it (#1008).
        let line = b"12.345 67.890 m 98.765 43.210 l S\n";
        let body = line.repeat(70 * MIB / line.len() + 1);
        assert!(body.len() > MAX_PDF_CONTENT_STREAM_BYTES);
        let pdf = one_page_pdf(&[(body.as_slice(), Enc::Zlib)], false);
        let content_budget = preflight_page_content(&pdf.pages()[0]).expect("large self-export page is admitted");
        assert_eq!(content_budget.bytes(), body.len());
        // The charge stays held while hayro materializes the same decoded stream.
        assert_eq!(page_stream_len(&pdf), content_budget.bytes());
    }

    #[test]
    fn content_preflight_keeps_q_depth_guard_including_across_array_elements() {
        let depth = MAX_PDF_Q_STACK_DEPTH;
        let balanced = format!("{}0 0 m 1 1 l S\n{}", "q ".repeat(depth), "Q ".repeat(depth));
        let pdf = one_page_pdf(&[(balanced.as_bytes(), Enc::Zlib)], false);
        let content_budget = preflight_page_content(&pdf.pages()[0]).expect("depth at the limit is admitted");
        assert_eq!(content_budget.bytes(), balanced.len());
        drop(content_budget);

        let over = "q ".repeat(depth + 1);
        let pdf = one_page_pdf(&[(over.as_bytes(), Enc::Zlib)], false);
        let err = preflight_page_content(&pdf.pages()[0]).unwrap_err();
        assert_eq!(err.code(), crate::CadErrorCode::ResourceLimit);
        assert!(err.message().contains("stack depth"), "{}", err.message());

        // Nesting split across `/Contents` array elements still counts as one stack.
        let (head, tail) = ("q ".repeat(depth / 2), "q ".repeat(depth / 2 + 1));
        let pdf = one_page_pdf(&[(head.as_bytes(), Enc::Raw), (tail.as_bytes(), Enc::Zlib)], true);
        let err = preflight_page_content(&pdf.pages()[0]).unwrap_err();
        assert!(err.message().contains("stack depth"), "{}", err.message());
    }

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

    #[test]
    fn content_count_matches_page_stream_on_generated_filter_inputs() {
        // Deterministic xorshift input: valid, truncated, and garbled payloads behind every
        // measured filter shape. Each one counted must match hayro's decoded page stream.
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let body = b"0 0 m 10 10 l S q 1 0 0 1 5 5 cm Q\n".repeat(300);
        let (zlib, _) = encode(&body, &Enc::Zlib);
        let hex: String = zlib.iter().map(|b| format!("{b:02x}")).collect();
        let alphabet = b"!uz~>0123456789abcdefABCDEFg \n";
        let filters = [
            " /Filter /FlateDecode",
            " /Filter /LZWDecode",
            " /Filter /RunLengthDecode",
            " /Filter /ASCII85Decode",
            " /Filter /ASCIIHexDecode",
            " /Filter [/ASCIIHexDecode /FlateDecode]",
            " /Filter [/ASCII85Decode /LZWDecode]",
            " /Filter [/RunLengthDecode /FlateDecode]",
            " /Filter [/ASCIIHexDecode /LZWDecode] /DecodeParms [null << /EarlyChange 0 >>]",
        ];
        for i in 0..6000 {
            let filter = filters[i % filters.len()];
            let mut data: Vec<u8> = match i % 4 {
                0 => zlib.clone(),
                1 => hex.as_bytes().to_vec(),
                2 => (0..next() % 300).map(|_| next() as u8).collect(),
                _ => (0..next() % 300).map(|_| alphabet[(next() % 30) as usize]).collect(),
            };
            if !data.is_empty() {
                match next() % 4 {
                    0 => data.truncate(next() as usize % data.len()),
                    1 => {
                        for _ in 0..3 {
                            let at = next() as usize % data.len();
                            data[at] = next() as u8;
                        }
                    }
                    _ => {}
                }
            }
            let pdf = one_page_pdf(&[(b"q", Enc::Raw), (&data, Enc::Filtered(filter))], true);
            let counted = page_content_decoded_len(&pdf.pages()[0], usize::MAX)
                .unwrap_or_else(|e| panic!("case {i} {filter}: {}", e.message()));
            assert_eq!(counted, page_stream_len(&pdf), "case {i} {filter} {data:?}");
        }
    }
}
