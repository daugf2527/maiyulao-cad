//! Dirty-CAD `TEXT == 0` exploded stroke-text spatial detector & JSON-RPC stdio OCR client.
//!
//! When a CAD drawing has been exported from PDF or run through anti-copy tools that explode
//! every character into dozens of short `LINE`/`LWPOLYLINE`/`SPLINE` strokes, normal text
//! extraction sees zero `TEXT` entities. This module:
//! 1. Uses an [`rstar::RTree`] to spatially cluster short strokes into glyph components
//!    (`aspect in [0.15..6.0]`, `stroke_count >= 3`) and groups them into horizontal/vertical
//!    reading-line ROIs ([`ExplodedStrokeDiagnosis`]).
//! 2. Provides [`StrokeOcrSidecarClient`] to dispatch ROIs over JSON-RPC stdio to an external
//!    offline OCR sidecar subprocess with deterministic timeout and kill-on-timeout protection.

use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use acadrust::{CadDocument, EntityType};
use rstar::primitives::{GeomWithData, Rectangle};
use rstar::{RTree, RTreeObject, AABB};
use serde::{Deserialize, Serialize};

/// Configuration thresholds for exploded stroke-text detection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrokeOcrConfig {
    /// Maximum real text entity count that still qualifies for the low-text heuristic.
    /// Defaults to `2` (`text_entity_count <= 2` AND `total_short_strokes >= min_short_strokes`).
    pub max_text_entities: usize,
    /// Minimum short strokes required (default `50`), including when `text_entity_count == 0`.
    pub min_short_strokes: usize,
    /// Optional explicit upper bound on stroke length; `None` computes an adaptive cutoff.
    pub max_stroke_length: Option<f64>,
    /// Minimum strokes required per glyph/word cluster (default `3`).
    pub min_strokes_per_cluster: usize,
    /// Minimum plausible glyph bounding-box aspect ratio `width / height` (default `0.15`).
    pub min_aspect: f64,
    /// Maximum plausible glyph bounding-box aspect ratio `width / height` (default `6.0`).
    pub max_aspect: f64,
}

impl Default for StrokeOcrConfig {
    fn default() -> Self {
        Self {
            max_text_entities: 2,
            min_short_strokes: 50,
            max_stroke_length: None,
            min_strokes_per_cluster: 3,
            min_aspect: 0.15,
            max_aspect: 6.0,
        }
    }
}

/// A candidate text reading-line bounding box clustered from exploded vector strokes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TextRoiBox {
    pub roi_id: String,
    pub bbox: [f64; 4],
    pub stroke_count: usize,
    pub glyph_cluster_count: usize,
    pub orientation: String,
    pub estimated_text_height: f64,
    /// Actual vector stroke segments `[[x0, y0], [x1, y1]]` inside this ROI so external OCR
    /// sidecars can rasterize or directly classify strokes (capped at 256 segments per ROI).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strokes: Vec<[[f64; 2]; 2]>,
}

/// Diagnosis returned by [`detect_exploded_stroke_text`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExplodedStrokeDiagnosis {
    pub exploded_stroke_text_detected: bool,
    pub text_entity_count: usize,
    pub total_short_strokes: usize,
    pub candidate_text_rois: Vec<TextRoiBox>,
}

/// Virtual text recovered by an external OCR sidecar for a candidate ROI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecoveredVirtualText {
    pub roi_id: String,
    pub text: String,
    pub confidence: f64,
    pub bbox: [f64; 4],
}

/// Errors produced by [`StrokeOcrSidecarClient`].
#[derive(Debug)]
pub enum StrokeOcrError {
    NotConfigured(String),
    Io(std::io::Error),
    Timeout(Duration),
    Protocol(String),
    NonZeroExit { status: Option<i32>, stderr: String },
}

impl fmt::Display for StrokeOcrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConfigured(msg) => write!(f, "OCR sidecar not configured: {msg}"),
            Self::Io(e) => write!(f, "OCR sidecar I/O error: {e}"),
            Self::Timeout(d) => write!(f, "OCR sidecar timed out after {:?}", d),
            Self::Protocol(msg) => write!(f, "OCR sidecar protocol error: {msg}"),
            Self::NonZeroExit { status, stderr } => {
                write!(f, "OCR sidecar exited with status {:?}: {}", status, stderr.trim())
            }
        }
    }
}

impl std::error::Error for StrokeOcrError {}

impl From<std::io::Error> for StrokeOcrError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Debug, Clone)]
struct StrokeSegment {
    idx: usize,
    a: [f64; 2],
    b: [f64; 2],
    xmin: f64,
    ymin: f64,
    xmax: f64,
    ymax: f64,
    len: f64,
}

impl RTreeObject for StrokeSegment {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners([self.xmin, self.ymin], [self.xmax, self.ymax])
    }
}

#[derive(Debug, Clone)]
struct GlyphCluster {
    idx: usize,
    xmin: f64,
    ymin: f64,
    xmax: f64,
    ymax: f64,
    stroke_count: usize,
    seg_indices: Vec<usize>,
}

impl RTreeObject for GlyphCluster {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners([self.xmin, self.ymin], [self.xmax, self.ymax])
    }
}

/// Inspect a [`CadDocument`] for exploded stroke-text clusters using spatial `RTree` clustering.
pub fn detect_exploded_stroke_text(
    doc: &CadDocument,
    config: &StrokeOcrConfig,
) -> ExplodedStrokeDiagnosis {
    let mut text_entity_count = 0usize;
    let mut raw_segments: Vec<([f64; 2], [f64; 2], f64)> = Vec::new();

    for entity in doc.model_space_entities() {
        match entity {
            EntityType::Text(t) => {
                if !t.value.trim().is_empty() {
                    text_entity_count += 1;
                }
            }
            EntityType::MText(mt) => {
                if !mt.value.trim().is_empty() {
                    text_entity_count += 1;
                }
            }
            EntityType::AttributeEntity(a) => {
                if !a.value.trim().is_empty() {
                    text_entity_count += 1;
                }
            }
            other if cad_kernel::is_insert(other) => {
                let ins = cad_kernel::as_insert(other).unwrap();
                for a in &ins.attributes {
                    if !a.value.trim().is_empty() {
                        text_entity_count += 1;
                    }
                }
            }
            EntityType::Line(l) => {
                push_segment(
                    &mut raw_segments,
                    [l.start.x, l.start.y],
                    [l.end.x, l.end.y],
                );
            }
            EntityType::LwPolyline(pl) => {
                let n = pl.vertices.len();
                for i in 0..n.saturating_sub(1) {
                    let a = &pl.vertices[i].location;
                    let b = &pl.vertices[i + 1].location;
                    push_segment(&mut raw_segments, [a.x, a.y], [b.x, b.y]);
                }
                if pl.is_closed && n >= 2 {
                    let a = &pl.vertices[n - 1].location;
                    let b = &pl.vertices[0].location;
                    push_segment(&mut raw_segments, [a.x, a.y], [b.x, b.y]);
                }
            }
            EntityType::Spline(sp) => {
                let pts = if sp.fit_points.len() >= 2 {
                    &sp.fit_points
                } else {
                    &sp.control_points
                };
                for win in pts.windows(2) {
                    push_segment(
                        &mut raw_segments,
                        [win[0].x, win[0].y],
                        [win[1].x, win[1].y],
                    );
                }
            }
            _ => {}
        }
    }

    if raw_segments.is_empty() {
        return ExplodedStrokeDiagnosis {
            exploded_stroke_text_detected: false,
            text_entity_count,
            total_short_strokes: 0,
            candidate_text_rois: Vec::new(),
        };
    }

    // Determine adaptive short-stroke length cutoff from segment length distribution.
    let mut lengths: Vec<f64> = raw_segments.iter().map(|s| s.2).collect();
    lengths.sort_by(|a, b| a.total_cmp(b));
    let median_len = lengths[lengths.len() / 2];
    let max_len = lengths[lengths.len() - 1];
    let cutoff = config.max_stroke_length.unwrap_or_else(|| {
        if max_len > median_len * 10.0 {
            median_len * 4.5
        } else {
            median_len * 5.0
        }
    });

    let short_segments: Vec<StrokeSegment> = raw_segments
        .into_iter()
        .filter(|(_, _, len)| *len <= cutoff)
        .enumerate()
        .map(|(idx, (a, b, len))| StrokeSegment {
            idx,
            a,
            b,
            xmin: a[0].min(b[0]),
            ymin: a[1].min(b[1]),
            xmax: a[0].max(b[0]),
            ymax: a[1].max(b[1]),
            len,
        })
        .collect();

    let total_short_strokes = short_segments.len();

    // Gate: require text_entity_count <= max_text_entities (default 2) AND
    // total_short_strokes >= min_short_strokes (default 50), even when text_entity_count == 0,
    // so simple non-text shapes (e.g. a 4-line rectangle) never trigger false positives.
    let gate_open = text_entity_count <= config.max_text_entities
        && total_short_strokes >= config.min_short_strokes;

    if !gate_open {
        return ExplodedStrokeDiagnosis {
            exploded_stroke_text_detected: false,
            text_entity_count,
            total_short_strokes,
            candidate_text_rois: Vec::new(),
        };
    }

    // Stage 1: RTree connected/proximate glyph clustering.
    let mut short_lens: Vec<f64> = short_segments.iter().map(|s| s.len).collect();
    short_lens.sort_by(|a, b| a.total_cmp(b));
    let short_median = short_lens[short_lens.len() / 2].max(1e-4);
    let glyph_pad = short_median * 0.45;

    let stroke_tree = RTree::bulk_load(short_segments.clone());
    let mut visited = vec![false; short_segments.len()];
    let mut glyph_clusters: Vec<GlyphCluster> = Vec::new();

    for i in 0..short_segments.len() {
        if visited[i] {
            continue;
        }
        visited[i] = true;
        let mut queue = VecDeque::new();
        queue.push_back(i);

        let mut xmin = short_segments[i].xmin;
        let mut ymin = short_segments[i].ymin;
        let mut xmax = short_segments[i].xmax;
        let mut ymax = short_segments[i].ymax;
        let mut count = 0usize;
        let mut seg_indices = Vec::new();

        while let Some(cur) = queue.pop_front() {
            let seg = &short_segments[cur];
            count += 1;
            seg_indices.push(cur);
            xmin = xmin.min(seg.xmin);
            ymin = ymin.min(seg.ymin);
            xmax = xmax.max(seg.xmax);
            ymax = ymax.max(seg.ymax);

            let query_env = AABB::from_corners(
                [seg.xmin - glyph_pad, seg.ymin - glyph_pad],
                [seg.xmax + glyph_pad, seg.ymax + glyph_pad],
            );
            for nbr in stroke_tree.locate_in_envelope_intersecting(query_env) {
                if !visited[nbr.idx] {
                    visited[nbr.idx] = true;
                    queue.push_back(nbr.idx);
                }
            }
        }

        if count < config.min_strokes_per_cluster {
            continue;
        }
        let w = (xmax - xmin).max(short_median * 0.1);
        let h = (ymax - ymin).max(short_median * 0.1);
        let aspect = w / h;
        if aspect >= config.min_aspect && aspect <= config.max_aspect {
            glyph_clusters.push(GlyphCluster {
                idx: glyph_clusters.len(),
                xmin,
                ymin,
                xmax,
                ymax,
                stroke_count: count,
                seg_indices,
            });
        }
    }

    if glyph_clusters.is_empty() {
        return ExplodedStrokeDiagnosis {
            exploded_stroke_text_detected: false,
            text_entity_count,
            total_short_strokes,
            candidate_text_rois: Vec::new(),
        };
    }

    // Stage 2: Group glyph clusters into horizontal or vertical reading-line ROIs via lightweight RTree
    // (avoids cloning each `GlyphCluster`'s heap-allocated `seg_indices: Vec<usize>`).
    let glyph_nodes: Vec<GeomWithData<Rectangle<[f64; 2]>, usize>> = glyph_clusters
        .iter()
        .map(|g| {
            GeomWithData::new(
                Rectangle::from_corners([g.xmin, g.ymin], [g.xmax, g.ymax]),
                g.idx,
            )
        })
        .collect();
    let glyph_tree = RTree::bulk_load(glyph_nodes);
    let mut g_visited = vec![false; glyph_clusters.len()];
    let mut rois: Vec<TextRoiBox> = Vec::new();

    for i in 0..glyph_clusters.len() {
        if g_visited[i] {
            continue;
        }
        g_visited[i] = true;
        let mut queue = VecDeque::new();
        queue.push_back(i);

        let mut members = Vec::new();
        while let Some(cur) = queue.pop_front() {
            let g = &glyph_clusters[cur];
            members.push(cur);
            let gw = (g.xmax - g.xmin).max(short_median);
            let gh = (g.ymax - g.ymin).max(short_median);
            let search_pad = gw.max(gh) * 2.5;
            let env = AABB::from_corners(
                [g.xmin - search_pad, g.ymin - search_pad],
                [g.xmax + search_pad, g.ymax + search_pad],
            );
            for nbr_node in glyph_tree.locate_in_envelope_intersecting(env) {
                let nbr = &glyph_clusters[nbr_node.data];
                if g_visited[nbr.idx] {
                    continue;
                }
                if glyphs_on_same_reading_line(g, nbr, short_median) {
                    g_visited[nbr.idx] = true;
                    queue.push_back(nbr.idx);
                }
            }
        }

        let mut xmin = f64::INFINITY;
        let mut ymin = f64::INFINITY;
        let mut xmax = f64::NEG_INFINITY;
        let mut ymax = f64::NEG_INFINITY;
        let mut stroke_sum = 0usize;
        let mut heights = Vec::with_capacity(members.len());
        let mut roi_strokes: Vec<[[f64; 2]; 2]> = Vec::new();
        for &m in &members {
            let g = &glyph_clusters[m];
            xmin = xmin.min(g.xmin);
            ymin = ymin.min(g.ymin);
            xmax = xmax.max(g.xmax);
            ymax = ymax.max(g.ymax);
            stroke_sum += g.stroke_count;
            heights.push((g.ymax - g.ymin).max(short_median));
            for &si in &g.seg_indices {
                if roi_strokes.len() >= 256 {
                    break;
                }
                let s = &short_segments[si];
                roi_strokes.push([s.a, s.b]);
            }
        }
        heights.sort_by(|a, b| a.total_cmp(b));
        let est_h = heights[heights.len() / 2];
        let w = xmax - xmin;
        let h = ymax - ymin;
        let orientation = if h > w * 1.5 && members.len() >= 2 {
            "vertical".to_string()
        } else {
            "horizontal".to_string()
        };

        rois.push(TextRoiBox {
            roi_id: String::new(),
            bbox: [xmin, ymin, xmax, ymax],
            stroke_count: stroke_sum,
            glyph_cluster_count: members.len(),
            orientation,
            estimated_text_height: est_h,
            strokes: roi_strokes,
        });
    }

    // Deterministic reading order: top-to-bottom (ymax desc), left-to-right (xmin asc).
    rois.sort_by(|a, b| {
        b.bbox[3]
            .total_cmp(&a.bbox[3])
            .then_with(|| a.bbox[0].total_cmp(&b.bbox[0]))
    });
    for (idx, roi) in rois.iter_mut().enumerate() {
        roi.roi_id = format!("roi-{:04}", idx + 1);
    }

    ExplodedStrokeDiagnosis {
        exploded_stroke_text_detected: !rois.is_empty(),
        text_entity_count,
        total_short_strokes,
        candidate_text_rois: rois,
    }
}

fn push_segment(out: &mut Vec<([f64; 2], [f64; 2], f64)>, a: [f64; 2], b: [f64; 2]) {
    if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite() {
        return;
    }
    let len = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
    if len > 1e-6 && len.is_finite() {
        out.push((a, b, len));
    }
}

fn glyphs_on_same_reading_line(a: &GlyphCluster, b: &GlyphCluster, fallback_unit: f64) -> bool {
    let aw = (a.xmax - a.xmin).max(fallback_unit);
    let ah = (a.ymax - a.ymin).max(fallback_unit);
    let bw = (b.xmax - b.xmin).max(fallback_unit);
    let bh = (b.ymax - b.ymin).max(fallback_unit);

    // Horizontal reading line check
    let y_overlap = (a.ymax.min(b.ymax) - a.ymin.max(b.ymin)).max(0.0);
    let min_h = ah.min(bh);
    let max_h = ah.max(bh);
    let x_gap = (a.xmin.max(b.xmin) - a.xmax.min(b.xmax)).max(0.0);
    let horiz_match =
        y_overlap >= min_h * 0.4 && max_h <= min_h * 2.5 && x_gap <= max_h * 2.2;

    // Vertical reading line check
    let x_overlap = (a.xmax.min(b.xmax) - a.xmin.max(b.xmin)).max(0.0);
    let min_w = aw.min(bw);
    let max_w = aw.max(bw);
    let y_gap = (a.ymin.max(b.ymin) - a.ymax.min(b.ymax)).max(0.0);
    let vert_match =
        x_overlap >= min_w * 0.4 && max_w <= min_w * 2.5 && y_gap <= max_w * 2.2;

    horiz_match || vert_match
}

#[derive(Debug, Serialize)]
struct OcrRpcRequest<'a> {
    jsonrpc: &'static str,
    id: u64,
    method: &'static str,
    rois: &'a [TextRoiBox],
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OcrRpcResponse {
    Envelope {
        #[serde(default)]
        results: Option<Vec<RecoveredVirtualText>>,
        #[serde(default)]
        result: Option<OcrRpcResultField>,
        #[serde(default)]
        error: Option<serde_json::Value>,
    },
    RawList(Vec<RecoveredVirtualText>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OcrRpcResultField {
    List(Vec<RecoveredVirtualText>),
    Wrapped { texts: Vec<RecoveredVirtualText> },
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if pid > 0 && pid <= i32::MAX as u32 {
        // SAFETY: Sending SIGKILL (9) to the negative PID targets only the child's
        // dedicated process group created via `CommandExt::process_group(0)`.
        unsafe {
            let _ = kill(-(pid as i32), 9);
        }
    }
}

struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    fn inner_mut(&mut self) -> &mut std::process::Child {
        self.0.as_mut().expect("child guard already consumed")
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.inner_mut().try_wait()
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn disarm_on_exit(&mut self) {
        self.0 = None;
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            #[cfg(unix)]
            kill_process_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// JSON-RPC stdio client for an external offline stroke-OCR sidecar process.
#[derive(Debug, Clone)]
pub struct StrokeOcrSidecarClient {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub timeout: Duration,
}

impl StrokeOcrSidecarClient {
    /// Construct a client targeting an explicit sidecar executable and arguments.
    pub fn new(command: impl Into<PathBuf>, args: Vec<String>, timeout: Duration) -> Self {
        Self {
            command: command.into(),
            args,
            timeout,
        }
    }

    /// Construct a client from the `CADPEEK_OCR_SIDECAR` environment variable.
    pub fn from_env(timeout: Duration) -> Result<Self, StrokeOcrError> {
        let raw = std::env::var("CADPEEK_OCR_SIDECAR").map_err(|_| {
            StrokeOcrError::NotConfigured(
                "environment variable CADPEEK_OCR_SIDECAR is not set".to_string(),
            )
        })?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(StrokeOcrError::NotConfigured(
                "CADPEEK_OCR_SIDECAR is empty".to_string(),
            ));
        }
        Ok(Self::new(PathBuf::from(trimmed), Vec::new(), timeout))
    }

    /// Dispatch candidate ROIs over JSON-RPC stdio (`{"method":"ocr_rois","rois":[...]}`)
    /// and parse [`RecoveredVirtualText`] results with deterministic timeout enforcement.
    pub fn recognize_rois(
        &self,
        rois: &[TextRoiBox],
    ) -> Result<Vec<RecoveredVirtualText>, StrokeOcrError> {
        if rois.is_empty() {
            return Ok(Vec::new());
        }

        let mut cmd = Command::new(&self.command);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = ChildGuard::new(cmd.spawn()?);

        let req = OcrRpcRequest {
            jsonrpc: "2.0",
            id: 1,
            method: "ocr_rois",
            rois,
        };
        let payload = serde_json::to_string(&req)
            .map_err(|e| StrokeOcrError::Protocol(format!("serialize request failed: {e}")))?;

        let stdin_pipe = child.inner_mut().stdin.take();
        let stdout = child
            .inner_mut()
            .stdout
            .take()
            .ok_or_else(|| StrokeOcrError::Protocol("missing child stdout".to_string()))?;
        let stderr = child
            .inner_mut()
            .stderr
            .take()
            .ok_or_else(|| StrokeOcrError::Protocol("missing child stderr".to_string()))?;

        // Start timeout budget & spawn stdout/stderr readers BEFORE writing stdin so a
        // >64KB payload can never deadlock on full OS pipe buffers.
        let deadline = Instant::now() + self.timeout;
        const MAX_SIDECAR_IO_BYTES: u64 = 4 * 1024 * 1024;
        let (tx_out, rx_out) = mpsc::channel();
        let out_handle = thread::spawn(move || {
            let mut reader = BufReader::new(std::io::Read::take(stdout, MAX_SIDECAR_IO_BYTES));
            let mut line = String::new();
            let res = reader.read_line(&mut line).map(|_| line);
            let _ = tx_out.send(res);
        });

        let (tx_err, rx_err) = mpsc::channel();
        let err_handle = thread::spawn(move || {
            let mut buf = String::new();
            let mut reader = BufReader::new(std::io::Read::take(stderr, MAX_SIDECAR_IO_BYTES));
            let _ = std::io::Read::read_to_string(&mut reader, &mut buf);
            let _ = tx_err.send(buf);
        });

        let (tx_in, rx_in) = mpsc::channel();
        let in_handle = thread::spawn(move || {
            let res = if let Some(mut stdin) = stdin_pipe {
                stdin
                    .write_all(payload.as_bytes())
                    .and_then(|_| stdin.write_all(b"\n"))
                    .and_then(|_| stdin.flush())
            } else {
                Ok(())
            };
            let _ = tx_in.send(res);
        });

        let wait_out = deadline.saturating_duration_since(Instant::now());
        let line_result = match rx_out.recv_timeout(wait_out) {
            Ok(res) => res,
            Err(_) => {
                child.kill_and_wait();
                // Do not block forever on `.join()` in case a grandchild escaped with an inherited pipe.
                let _ = rx_in.recv_timeout(Duration::from_millis(50));
                let _ = rx_err.recv_timeout(Duration::from_millis(50));
                return Err(StrokeOcrError::Timeout(self.timeout));
            }
        };

        // Wait for child process exit within remaining timeout budget.
        let status = loop {
            if let Some(st) = child.try_wait()? {
                child.disarm_on_exit();
                break st;
            }
            if Instant::now() >= deadline {
                child.kill_and_wait();
                let _ = rx_in.recv_timeout(Duration::from_millis(50));
                let _ = rx_err.recv_timeout(Duration::from_millis(50));
                return Err(StrokeOcrError::Timeout(self.timeout));
            }
            thread::sleep(Duration::from_millis(5));
        };

        let _ = in_handle.join();
        let _ = out_handle.join();
        let stderr_text = rx_err
            .recv_timeout(Duration::from_millis(100))
            .unwrap_or_default();
        let _ = err_handle.join();

        if !status.success() {
            return Err(StrokeOcrError::NonZeroExit {
                status: status.code(),
                stderr: stderr_text,
            });
        }

        let raw_line = line_result?;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return Err(StrokeOcrError::Protocol(
                "empty response line from OCR sidecar".to_string(),
            ));
        }

        let parsed: OcrRpcResponse = serde_json::from_str(trimmed).map_err(|e| {
            StrokeOcrError::Protocol(format!("invalid JSON from OCR sidecar: {e}"))
        })?;

        match parsed {
            OcrRpcResponse::RawList(list) => Ok(list),
            OcrRpcResponse::Envelope {
                results,
                result,
                error,
            } => {
                if let Some(err) = error {
                    return Err(StrokeOcrError::Protocol(format!(
                        "OCR sidecar returned error: {err}"
                    )));
                }
                if let Some(list) = results {
                    return Ok(list);
                }
                match result {
                    Some(OcrRpcResultField::List(list)) => Ok(list),
                    Some(OcrRpcResultField::Wrapped { texts }) => Ok(texts),
                    None => Err(StrokeOcrError::Protocol(
                        "OCR sidecar response missing `results` or `result` field".to_string(),
                    )),
                }
            }
        }
    }
}
