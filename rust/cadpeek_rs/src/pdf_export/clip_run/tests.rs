//! #1001: a clip chain is written once per run of primitives that share it, not once per
//! primitive. A circular VPCLIP over many objects used to repeat the boundary for every object,
//! so the page content grew with objects × boundary vertices until the export ran out of time.
use super::super::export_pdf_impl;
use acadrust::entities::{Circle, Line, Viewport};
use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};

/// `lines` short model lines near `centre`, seen by a circular and a rectangular paper
/// viewport, plus one paper-space line outside both viewports. `unit` scales the model.
fn clipped_viewports(lines: usize, centre: (f64, f64), unit: f64) -> CadDocument {
    clipped_viewports_on(lines, centre, unit, &["0"])
}

/// [`clipped_viewports`] with the model lines cycling through `layers`, so consecutive
/// primitives of one clip run switch marked-content layers.
fn clipped_viewports_on(lines: usize, centre: (f64, f64), unit: f64, layers: &[&str]) -> CadDocument {
    let mut doc = CadDocument::new();
    let (cx, cy) = centre;
    for i in 0..lines {
        let y = cy + unit * (i as f64 / lines.max(1) as f64 - 0.5) * 20.;
        let mut line = Line::from_coords(cx - 20. * unit, y, 0., cx + 20. * unit, y, 0.);
        line.common.layer = layers[i % layers.len()].into();
        doc.add_entity(EntityType::Line(line)).unwrap();
    }
    doc.add_entity_to_layout(
        EntityType::Line(Line::from_coords(10., 10., 0., 400., 10., 0.)),
        "Layout1",
    )
    .unwrap();
    let clip = doc
        .add_entity_to_layout(EntityType::Circle(Circle::from_coords(120., 150., 0., 90.)), "Layout1")
        .unwrap();
    for (id, x) in [(2, 120.), (3, 320.)] {
        let mut vp = Viewport::with_size(Vector3::new(x, 150., 0.), 180., 180.);
        vp.id = id;
        vp.view_center = Vector3::new(cx, cy, 0.);
        vp.view_height = 100. * unit;
        if id == 2 {
            vp.clip_boundary_handle = clip;
            vp.status.non_rectangular_clipping = true;
        }
        doc.add_entity_to_layout(EntityType::Viewport(Box::new(vp)), "Layout1").unwrap();
    }
    doc
}

/// What the page content does with clips and marked content.
#[derive(Debug, Default)]
struct ClipLedger {
    /// `W`/`W*` operators on the page.
    clip_ops: usize,
    /// Stroked paths painted inside at least one clip.
    clipped_strokes: usize,
    /// Stroked paths painted with no clip in force.
    unclipped_strokes: usize,
    /// Marked-content sequences (`BMC`/`BDC`) opened while a clip is in force.
    clipped_marked: usize,
}

fn ledger(doc: &CadDocument) -> ClipLedger {
    let dir = tempfile::tempdir().unwrap();
    let [dxf, pdf] = ["v.dxf", "v.pdf"].map(|name| dir.path().join(name));
    DxfWriter::new(doc).write_to_file(&dxf).unwrap();
    export_pdf_impl(dxf.to_str().unwrap(), pdf.to_str().unwrap(), "Layout1", false, "bw", None, None, None, false)
        .unwrap();
    let pdf = lopdf::Document::load(&pdf).unwrap();
    let ops = pdf.get_and_decode_page_content(pdf.get_pages()[&1]).unwrap().operations;
    // One stack for both nestings: ISO 32000-2 §14.6 keeps a marked-content sequence inside
    // the `q`…`Q` it starts in, and §8.4.2 balances `q`/`Q`.
    #[derive(Debug, PartialEq)]
    enum Open {
        State { clips: usize },
        Marked,
    }
    let (mut stack, mut clips, mut pending_clip) = (Vec::new(), 0usize, false);
    let mut out = ClipLedger::default();
    for op in ops {
        match op.operator.as_str() {
            "q" => stack.push(Open::State { clips }),
            "Q" => match stack.pop() {
                Some(Open::State { clips: saved }) => clips = saved,
                other => panic!("Q closes {other:?}"),
            },
            "BMC" | "BDC" => {
                out.clipped_marked += usize::from(clips > 0);
                stack.push(Open::Marked);
            }
            "EMC" => assert_eq!(stack.pop(), Some(Open::Marked), "EMC crosses a q/Q"),
            "W" | "W*" => {
                out.clip_ops += 1;
                pending_clip = true;
            }
            "n" if pending_clip => {
                clips += 1;
                pending_clip = false;
            }
            "S" | "s" if clips > 0 => out.clipped_strokes += 1,
            "S" | "s" => out.unclipped_strokes += 1,
            _ => {}
        }
    }
    assert!(stack.is_empty(), "unbalanced page content: {stack:?}");
    out
}

#[test]
fn a_clip_chain_is_written_once_per_run_not_once_per_object() {
    // Unit, small and large drawings, far from and near the origin (UTM-sized offsets).
    for (centre, unit) in [((0., 0.), 1.), ((0., 0.), 1e-3), ((5e6, 3e6), 1.), ((0., 0.), 1e4)] {
        let one = ledger(&clipped_viewports(1, centre, unit));
        let many = ledger(&clipped_viewports(512, centre, unit));
        assert!(one.clip_ops >= 1, "{centre:?} {unit}: the circular VPCLIP vanished: {one:?}");
        assert_eq!(
            many.clip_ops, one.clip_ops,
            "{centre:?} {unit}: the clip must not repeat for each object: {many:?} vs {one:?}"
        );
        // Every model line is still drawn, each inside a viewport clip.
        assert!(many.clipped_strokes >= 512, "{centre:?} {unit}: {many:?}");
        assert!(many.clipped_strokes > one.clipped_strokes, "{centre:?} {unit}: {many:?}");
        // The paper-space line sits outside both viewports and keeps no clip.
        assert!(many.unclipped_strokes >= 1, "{centre:?} {unit}: {many:?}");
    }
}

#[test]
fn a_layer_change_inside_a_clip_run_keeps_the_clip_and_nests_marked_content() {
    // Every model line switches layer, so each primitive of the run closes and reopens a
    // marked-content sequence; the clip must still be written once, and `ledger` panics if an
    // `EMC` crosses the `Q` of the clip it was opened in.
    let one = ledger(&clipped_viewports_on(1, (0., 0.), 1., &["A", "B"]));
    let many = ledger(&clipped_viewports_on(512, (0., 0.), 1., &["A", "B"]));
    assert!(one.clip_ops >= 1, "{one:?}");
    assert_eq!(many.clip_ops, one.clip_ops, "a layer switch reopened the clip: {many:?} vs {one:?}");
    assert!(many.clipped_strokes >= 512, "{many:?}");
    if one.clipped_marked > 0 {
        // Layers are on (the default): the alternating layers open inside the clip.
        assert!(many.clipped_marked > one.clipped_marked, "{many:?} vs {one:?}");
    }
}

#[test]
fn an_empty_viewport_leaves_paper_content_unclipped() {
    let doc = clipped_viewports(0, (0., 0.), 1.);
    let empty = ledger(&doc);
    assert!(empty.unclipped_strokes >= 1, "{empty:?}");
    assert_eq!(empty.clipped_strokes, 0, "{empty:?}");
}
