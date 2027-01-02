//! Compare direct DWG reads against the scene and the candidate CLI.
#![cfg(feature = "cli")]

use _rust_core::scene_ir::{length::LengthPolicy, load_or_build_scene_with_rotate};
use acadrust::types::{Matrix3, Transform, Vector3};
use acadrust::{CadDocument, DwgReader, EntityType};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::Command;

#[cfg(feature = "source-audit")]
#[path = "support/source_inventory.rs"]
mod source_inventory;

#[test]
fn plottable_lines_from_original_dwg() {
    let drawing = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/lineweights.dwg");
    let doc = read_public(&drawing);
    let mut lengths = Vec::new();
    for entity in doc.model_space_entities() {
        if let EntityType::Line(line) = entity {
            if line.common.layer == "Lines" {
                assert_eq!(line.start.z, line.end.z);
                lengths.push(line.length());
            }
        }
    }
    assert_eq!(lengths.len(), 35);
    let expected = lengths.iter().sum::<f64>();
    assert!((expected - 162.5).abs() < 1e-8);
    assert!((measured(&drawing) - expected).abs() < 1e-8);
}

fn measured(drawing: &Path) -> f64 {
    measured_with(drawing, &[])
}
fn measured_with(drawing: &Path, args: &[&str]) -> f64 {
    let cli =
        std::env::var_os("CAD_BIN").unwrap_or_else(|| env!("CARGO_BIN_EXE_maiyulao-cad").into());
    let output = Command::new(cli)
        .arg("measure")
        .arg(drawing)
        .args(args)
        .args(["--layout", "Model", "--no-rotate", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["ok"], true);
    result["total_linear_length"].as_f64().unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-8_f64.max(1e-11 * b.abs())
}

#[test]
fn shadow_checks_depth_without_changing_xy() {
    use _rust_core::scene_ir::{build_normalized_scene_with_opts, line_faces, mixed_faces};
    use acadrust::entities::{Arc, Line};
    for z in [0., 12.] {
        let mut doc = CadDocument::new();
        doc.add_entity(EntityType::Line(Line::from_coords(
            -2., 0.5, 0., 2., 0.5, 0.,
        )))
        .unwrap();
        doc.add_entity(EntityType::Arc(Arc::from_center_radius_angles(
            Vector3::new(0., 0., z),
            1.,
            0.,
            std::f64::consts::PI,
        )))
        .unwrap();
        let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
        let result =
            mixed_faces::report(&scene, &[], None, &line_faces::Options::default()).unwrap();
        let part = &result["partitions"][0];
        assert_eq!(part["contact_records"], 2, "{result}");
        assert_eq!(part["depth"]["pairs"], 1);
        assert_eq!(part["depth"]["missing"], 0);
        assert_eq!(part["candidate"].as_array().unwrap().len(), 1);
        let replay = &part["horizontal_replay"];
        assert_eq!(replay["status"], "replayed", "{replay}");
        assert_eq!(replay["face_count"], usize::from(z == 0.), "{replay}");
        if z == 0. {
            assert_eq!(replay["planes"][0]["faces"][0]["rows"], json!([0,1]));
            assert_eq!(part["depth"]["unresolved"], 1);
        } else {
            assert_eq!(part["depth"]["separated"][0]["z_gap_lower_bound"], 12.);
        }
    }
}

#[test]
fn nonplanar_spline_keeps_raw_and_placed_controls() {
    use _rust_core::scene_ir::{build_normalized_scene_with_opts, spatial::Geometry};
    use acadrust::entities::Spline;
    let mut doc = CadDocument::new();
    let mut sp = Spline::new();
    sp.degree = 2;
    sp.control_points = vec![
        Vector3::new(0., 0., 1.),
        Vector3::new(2., 2., 9.),
        Vector3::new(4., 0., 2.),
    ];
    sp.knots = vec![3., 3., 3., 5., 5., 5.];
    sp.weights = vec![1., 2., 1.];
    sp.flags.rational = true;
    sp.knot_tolerance = 1e-8;
    sp.control_tolerance = 3e-7;
    sp.fit_tolerance = 2e-6;
    sp.dwg_flags1 = 0x200;
    sp.dxf_flags = 0x401;
    sp.cv_frame_visible = true;
    doc.add_entity(EntityType::Spline(Box::new(sp))).unwrap();
    let scene = build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let e = &scene.entities[0];
    let source = e.spatial.as_ref().unwrap();
    let Geometry::Spline { data } = source.geometry.as_ref() else {
        panic!("wrong spatial type")
    };
    assert_eq!(data.definition.controls[1], [2., 2., 9.]);
    assert_eq!(data.definition.weights[1], 2.);
    assert_eq!(data.definition.knots[3], 5.);
    let native = serde_json::to_value(source).unwrap();
    let fields = &native["geometry"]["data"]["reader"];
    assert_eq!(fields["knot_tolerance"], 1e-8);
    assert_eq!(fields["control_tolerance"], 3e-7);
    assert_eq!(fields["fit_tolerance"], 2e-6);
    assert_eq!(fields["dwg_flags1"], 0x200);
    assert_eq!(fields["dxf_flags"], 0x401);
    assert_eq!(fields["cv_frame_visible"], true);
    assert_eq!(fields["explicit_presence"], "insufficient_evidence");
    assert_eq!(data.placed_parts.as_ref().unwrap()[0][1], [2., 2., 9., 1.]);
    assert_eq!(source.z_bounds(), Some([1., 9.]));
    assert_eq!(e.spline_map.as_ref().unwrap().spans[0].domain, [3., 5.]);
    assert!(serde_json::to_value(e).unwrap().get("spatial").is_none());
}

#[test]
fn office_fit_sources_curvo() {
    use curvo::prelude::{Interpolation, NurbsCurve2D};
    use kurbo::{CubicBez, ParamCurve, Point};
    use nalgebra::Point2;
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/xref_office/new-office-layout-with-xref.dwg");
    let doc = read_public(&file);
    let name = "Landscaping_REV1.dwg";
    let refs = HashMap::from([(name.to_string(), read_public(&file.with_file_name(name)))]);
    let inventory = Inventory::read(&doc, &refs);
    let mut display_error = 0_f64;
    let scene = load_or_build_scene_with_rotate(file.to_str().unwrap(), "Model", false).unwrap();
    let mut seen = HashSet::new();
    let mut samples = 0;
    let mut max_error = 0_f64;
    for e in &scene.entities {
        let Some(map) = e.spline_map.as_ref() else {
            continue;
        };
        if map.basis != _rust_core::curves::SplineBasis::FitChord {
            continue;
        }
        let src = &inventory.leaves[&(e.handle, e.insert_handle_path.to_vec())];
        let EntityType::Spline(s) = src.entity else {
            panic!()
        };
        let _rust_core::scene_ir::spatial::Geometry::Spline { data } =
            e.spatial.as_ref().unwrap().geometry.as_ref()
        else {
            panic!("missing native fit source");
        };
        assert!(data.definition.controls.is_empty() && data.definition.knots.is_empty());
        assert_eq!(data.definition.fit.len(), s.fit_points.len());
        assert_eq!(data.placed_parts.as_ref().unwrap().len(), 1);
        if seen.insert(e.handle) {
            let p: Vec<_> = s.fit_points.iter().map(|p| Point2::new(p.x, p.y)).collect();
            let direct = NurbsCurve2D::interpolate(&p, 3);
            eprintln!(
                "{} fits={} knots={} controls={} tangents={:?}/{:?} result={:?}",
                e.handle_hex,
                p.len(),
                s.knots.len(),
                s.control_points.len(),
                s.begin_tangent,
                s.end_tangent,
                direct.as_ref().err()
            );
            assert_eq!(p.len(), 3);
            assert!(s.knots.is_empty() && s.control_points.is_empty());
            assert!(direct.is_err());
        }
        assert_eq!(map.spans.len(), 2);
        for (i, span) in map.spans.iter().enumerate() {
            let ctrl: Vec<_> = span
                .controls_xyw()
                .unwrap()
                .iter()
                .map(|v| Point2::new(v[0], v[1]))
                .collect();
            let c = NurbsCurve2D::bezier(&ctrl);
            let [a, b, d, f]: [_; 4] = ctrl
                .iter()
                .map(|p| Point::new(p.x, p.y))
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            let k = CubicBez::new(a, b, d, f);
            for (t, p) in [(0., s.fit_points[i]), (1., s.fit_points[i + 1])] {
                let [x, y] = src.project(p);
                assert!((c.point_at(t) - Point2::new(x, y)).norm() < 1e-8);
            }
            let end = map
                .spans
                .get(i + 1)
                .map_or(map.ends.len(), |s| s.first_chord);
            for j in span.first_chord..end {
                let q = c.point_at(map.ends[j]);
                let [x, y] = e.points[j + 1];
                let diff = (x - q.x).hypot(y - q.y);
                if map.projected[j] {
                    display_error = display_error.max(diff);
                } else {
                    assert!(diff < 1e-8);
                }
                let v = k.eval(map.ends[j]);
                let d = (v.x - q.x).hypot(v.y - q.y);
                assert!(d < 1e-8, "{} {j} {d}", e.handle_hex);
                max_error = max_error.max(d);
                samples += 1;
            }
        }
    }
    eprintln!(
        "handles={seen:?} samples={samples} max_error={max_error:e} display={display_error:e}"
    );
    assert_eq!(seen, HashSet::from([0x4f6, 0x4f7]));
    assert_eq!(seen.len(), 2);
    assert!(samples > 0);
}

#[test]
fn repeated_spline_definitions() {
    use _rust_core::scene_ir::spatial::Geometry;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    for drawing in ["canteen.dwg", "xref_office/new-office-layout-with-xref.dwg"] {
        let file = root.join(drawing);
        let scene = load_or_build_scene_with_rotate(file.to_str().unwrap(), "Model", false).unwrap();
        let mut definitions = BTreeMap::<_, HashSet<_>>::new();
        let mut instances = HashSet::new();
        let mut placed = HashSet::new();
        let mut bytes = 0;
        let mut buffers = HashSet::new();
        let mut rows = 0;
        for e in &scene.entities {
            let Some(src) = e.spatial.as_ref() else { continue };
            let Geometry::Spline { data } = src.geometry.as_ref() else { continue };
            let raw = &data.definition;
            let points = if raw.controls.is_empty() { &raw.fit } else { &raw.controls };
            assert!(!points.is_empty());
            let ptr = points.as_ptr();
            definitions.entry((e.source_document_id, e.handle)).or_default().insert(ptr);
            if buffers.insert(ptr) {
                bytes += std::mem::size_of_val(&*raw.controls) + std::mem::size_of_val(&*raw.fit)
                    + std::mem::size_of_val(&*raw.knots) + std::mem::size_of_val(&*raw.weights);
            }
            if drawing == "canteen.dwg" && e.handle == 0x9FB15 {
                assert!(instances.insert(&e.insert_handle_path));
                assert!(placed.insert(data.placed_parts.as_ref().unwrap()[0].as_ptr()));
            }
            rows += 1;
        }
        eprintln!("{drawing} rows={rows} definitions={} raw_buffers={} bytes={bytes} target={:?} placed={}",
            definitions.len(), buffers.len(), definitions.get(&(0, 0x9FB15)).map(HashSet::len), placed.len());
        assert!(rows > 0);
        if drawing == "canteen.dwg" {
            assert_eq!(instances.len(), 202);
            assert_eq!(placed.len(), 202);
        }
        assert_eq!(buffers.len(), definitions.len(), "{drawing}");
        assert!(definitions.values().all(|s| s.len() == 1));
    }
}

#[test]
fn canteen_placement_allocations() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/canteen.dwg");
    let scene = load_or_build_scene_with_rotate(file.to_str().unwrap(), "Model", false).unwrap();
    let mut matrices = HashSet::new();
    let mut allocations = HashSet::new();
    let mut instances = BTreeMap::<_, HashSet<_>>::new();
    let mut rows = 0;
    for e in &scene.entities {
        let Some(m) = e.spatial.as_ref().and_then(|s| s.placement.as_deref()) else {
            continue;
        };
        rows += 1;
        matrices.insert(m.matrix().0.map(f64::to_bits));
        allocations.insert(std::ptr::from_ref(m));
        if e.block_path.as_ref() == ["equipment 0533"] {
            instances.entry(e.insert_handle_path.to_vec()).or_default().insert(std::ptr::from_ref(m));
        }
    }
    let per_instance: Vec<_> = instances.values().map(HashSet::len).collect();
    eprintln!("placed={rows} unique={} allocated={} per_instance={per_instance:?}",
        matrices.len(), allocations.len());
    assert_eq!(per_instance, [1,1,1]);
    assert_eq!(instances.values().flatten().collect::<HashSet<_>>().len(), 3);
}

#[test]
fn canteen_render_origin() {
    let drawing = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs/canteen.dwg");
    let doc = read_public(&drawing);
    let rich = _rust_core::rich_ir::normalize::build_rich_scene_ir(
        &doc, &drawing, "Model", false, None,
    ).unwrap();
    let view = rich.to_canonical_scene();
    let rows: Vec<_> = view.entities.iter().filter(|e| e.handle == 0xA2579).collect();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|e| e.block_path.as_ref() == ["equipment 0533"]));
    let mut paths: Vec<_> = rows.iter().map(|e| e.insert_handle_path.join("/")).collect();
    paths.sort();
    assert_eq!(paths, ["A255A", "A29FE", "A2AA6"]);
}

#[test]
fn canteen_edge_on_projections_match_raw_ocs_and_insert() {
    let drawing =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/canteen.dwg");
    let doc = read_public(&drawing);
    let refs = HashMap::new();
    let inventory = Inventory::read(&doc, &refs);
    let scene = load_or_build_scene_with_rotate(drawing.to_str().unwrap(), "Model", false).unwrap();
    let mut instances = BTreeMap::new();
    let mut handles = HashSet::new();
    let mut max_error = 0_f64;
    for e in &scene.entities {
        let Some(p) = e.projected_arc.as_deref() else {
            continue;
        };
        if e.etype != "ARC" || p.det() != 0. {
            continue;
        }
        let src = &inventory.leaves[&(e.handle, e.insert_handle_path.to_vec())];
        let EntityType::Arc(a) = src.entity else {
            panic!("missing raw arc")
        };
        assert!(a.radius > 0. && a.sweep_angle() > 0.);
        let placed = e.spatial.as_ref().unwrap().conic().unwrap();
        assert!(close(a.start_angle, p.start) && close(a.sweep_angle(), p.sweep));
        for i in 0..=16 {
            let t = a.start_angle + a.sweep_angle() * (i as f64 / 16.);
            let raw = src.world.apply(a.point_at_angle_wcs(t));
            let actual = placed.point(t);
            assert!(close(actual.z, raw.z) && close(actual.x, raw.x) && close(actual.y, raw.y));
            let [x, y] = [raw.x, raw.y];
            let (u, v) = p.point(t);
            max_error = max_error.max((x - u).hypot(y - v));
            assert!(
                close(x, u) && close(y, v),
                "{} {t}: {x} {y} vs {u} {v}",
                e.handle_hex
            );
        }
        if handles.is_empty() {
            eprintln!(
                "{} normal={:?} radius={} sweep={}",
                e.handle_hex, a.normal, a.radius, p.sweep
            );
        }
        handles.insert(e.handle);
        *instances
            .entry(e.insert_handle_path.to_vec())
            .or_insert(0usize) += 1;
    }
    eprintln!("edge-on instances={instances:?} max_error={max_error:e}");
    assert_eq!(handles.len(), 300);
    assert_eq!(
        instances.values().copied().collect::<Vec<_>>(),
        [300, 300, 300]
    );
}

#[test]
#[ignore = "local inventory of native extrusion attributes"]
fn building_extrusion_inventory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    for folder in [&root, &root.join("xref_office")] {
        for file in std::fs::read_dir(folder).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_none_or(|x| x != "dwg") {
                continue;
            }
            let doc = read_public(&file);
            let mut counts = BTreeMap::new();
            let mut closed = 0;
            let mut elevated = 0;
            let mut thickness = 0;
            for e in doc.model_space_entities() {
                *counts.entry(e.as_entity().entity_type()).or_insert(0usize) += 1;
                if let EntityType::LwPolyline(p) = e {
                    if p.is_closed {
                        closed += 1;
                        if p.elevation != 0. {
                            elevated += 1;
                        }
                        if p.thickness != 0. {
                            thickness += 1;
                        }
                    }
                }
            }
            eprintln!(
                "{:?} units={} closed={closed} elevated={elevated} thick={thickness} {:?}",
                file.file_name().unwrap(),
                doc.header.insertion_units,
                counts
            );
        }
    }
}

// Optional local audit. Keep full precision and source Z for edge-on views.
#[test]
#[ignore = "requires a branch replay and a new output file"]
fn canteen_branch_inventory() {
    use std::io::{BufRead, BufReader};
    let drawing =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs/canteen.dwg");
    let doc = read_public(&drawing);
    let refs = HashMap::new();
    let inventory = Inventory::read(&doc, &refs);
    let scene = load_or_build_scene_with_rotate(drawing.to_str().unwrap(), "Model", false).unwrap();
    let input = std::fs::File::open(std::env::var_os("CAD_BRANCH_INPUT").unwrap()).unwrap();
    let mut rows = std::collections::BTreeSet::new();
    for line in BufReader::new(input).lines() {
        let rec: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
        if !matches!(rec["type"].as_str(), Some("ARC" | "ELLIPSE")) {
            continue;
        }
        for row in rec["rows"].as_array().unwrap() {
            rows.insert(row.as_u64().unwrap() as usize);
        }
    }
    assert!(!rows.is_empty());
    let mut out = BufWriter::new(
        std::fs::File::create_new(std::env::var_os("CAD_BRANCH_OUTPUT").unwrap()).unwrap(),
    );
    let xyz = |v: Vector3| [v.x, v.y, v.z];
    let mut error = 0_f64;
    for row in rows {
        let e = &scene.entities[row];
        let src = &inventory.leaves[&(e.handle, e.insert_handle_path.to_vec())];
        let (normal, params, local) = match src.entity {
            EntityType::Line(l) => (None, None, vec![l.start, l.end]),
            EntityType::Arc(a) => {
                let t = [a.start_angle, a.sweep_angle()];
                (
                    Some(xyz(a.normal)),
                    Some(t),
                    (0..=256)
                        .map(|i| a.point_at_angle_wcs(t[0] + t[1] * (i as f64 / 256.)))
                        .collect(),
                )
            }
            EntityType::Ellipse(el) => {
                let minor = el.normal.normalize().cross(&el.major_axis) * el.minor_axis_ratio;
                let t = [
                    el.start_parameter,
                    if el.is_full() {
                        std::f64::consts::TAU
                    } else {
                        (el.end_parameter - el.start_parameter).rem_euclid(std::f64::consts::TAU)
                    },
                ];
                (
                    Some(xyz(el.normal)),
                    Some(t),
                    (0..=256)
                        .map(|i| {
                            let u = t[0] + t[1] * (i as f64 / 256.);
                            el.center + el.major_axis * u.cos() + minor * u.sin()
                        })
                        .collect(),
                )
            }
            _ => panic!("unexpected raw entity"),
        };
        let spatial = e.spatial.as_ref().unwrap();
        let world: Vec<_> = if let Some(conic) = spatial.conic() {
            (0..=256)
                .map(|i| xyz(conic.point(conic.start + conic.sweep * (i as f64 / 256.))))
                .collect()
        } else {
            spatial.line().unwrap().to_vec()
        };
        for (&p, &q) in local.iter().zip(&world) {
            assert!(
                xyz(src.world.apply(p))
                    .into_iter()
                    .zip(q)
                    .all(|(u, v)| close(u, v)),
                "{row} {q:?}"
            );
        }
        let mut residual = 0_f64;
        for (i, &[x, y, _]) in world.iter().enumerate() {
            let (u, v) = if let Some([a, b]) = params {
                let p = e.projected_arc.as_ref().unwrap();
                assert!(close(a, p.start) && close(b, p.sweep));
                p.point(a + b * (i as f64 / 256.))
            } else {
                (e.points[i][0], e.points[i][1])
            };
            residual = residual.max((x - u).hypot(y - v));
            assert!(close(x, u) && close(y, v), "{row} {i}");
        }
        error = error.max(residual);
        let axes = [
            Vector3::new(1., 0., 0.),
            Vector3::new(0., 1., 0.),
            Vector3::new(0., 0., 1.),
        ]
        .map(|v| xyz(src.world.apply_rotation(v)));
        let radius = match src.entity {
            EntityType::Arc(a) => a.radius,
            EntityType::Ellipse(el) => el.major_axis.length() * el.minor_axis_ratio.abs().max(1.),
            _ => 0.,
        };
        writeln!(out,"{}",json!({"row":row,"handle":e.handle_hex,"path":e.insert_handle_path,"document":e.source_document_id,
        "type":e.etype,"normal":normal,"params":params,"radius":radius,"axes":axes,"world":world,"residual":residual})).unwrap();
    }
    out.flush().unwrap();
    eprintln!("max projected error {error:e}");
}

// The handle is local to a document. The complete INSERT chain identifies one
// placement in the host, including the path through successive XREF bindings.
type InstanceId = (u64, Vec<String>);
struct Source<'a> {
    file: &'a str,
    entity: &'a EntityType,
    world: Transform,
    layer: &'a str,
    blocks: Vec<String>,
}
impl Source<'_> {
    fn kind(&self) -> &'static str {
        match self.entity {
            EntityType::Dimension(_) => "DIMENSION",
            EntityType::PolyfaceMesh(_) => "POLYFACE",
            EntityType::PolygonMesh(_) => "POLYGONMESH",
            EntityType::Underlay(_) => "UNDERLAY",
            entity => entity.as_entity().entity_type(),
        }
    }
    fn project(&self, v: Vector3) -> [f64; 2] {
        let w = self.world.apply(v);
        [w.x, w.y]
    }
}

#[derive(Default)]
struct Inventory<'a> {
    leaves: BTreeMap<InstanceId, Source<'a>>,
    cells: usize,
}

impl<'a> Inventory<'a> {
    // Explicit bindings for trusted fixtures only. Never ask the scene which
    // attachments loaded, or look up a child handle in the parent document.
    fn read(doc: &'a CadDocument, refs: &'a HashMap<String, CadDocument>) -> Self {
        let mut inventory = Self::default();
        for e in doc.model_space_entities() {
            inventory.visit(
                doc,
                refs,
                Source {
                    file: "host",
                    entity: e,
                    world: Transform::identity(),
                    layer: "0",
                    blocks: Vec::new(),
                },
                &mut Vec::new(),
            );
        }
        inventory
    }
    fn visit(
        &mut self,
        doc: &'a CadDocument,
        refs: &'a HashMap<String, CadDocument>,
        mut src: Source<'a>,
        path: &mut Vec<String>,
    ) {
        assert!(path.len() < 64, "block cycle in reference fixture");
        let entity = src.entity;
        let common = entity.common();
        if !matches!(common.layer.as_str(), "" | "0") {
            src.layer = &common.layer;
        }
        if common.invisible
            || doc
                .layers
                .get(src.layer)
                .is_some_and(|l| l.flags.off || l.flags.frozen)
        {
            return;
        }
        let handle = common.handle.value();
        let EntityType::Insert(ins) = entity else {
            assert!(
                self.leaves.insert((handle, path.clone()), src).is_none(),
                "duplicate source {handle:X} {path:?}"
            );
            return;
        };
        let block = doc
            .block_records
            .get(&ins.block_name)
            .expect("unresolved source block");
        let (child_doc, children, base) = if block.flags.is_xref || block.flags.is_xref_overlay {
            let name = block.xref_path.rsplit(['/', '\\']).next().unwrap();
            let child = refs
                .get(name)
                .unwrap_or_else(|| panic!("missing fixture binding {name:?}"));
            src.file = name;
            (
                child,
                child.block_records.get("*Model_Space").unwrap(),
                block.base_point + child.header.model_space_insertion_base,
            )
        } else {
            (doc, block, block.base_point)
        };
        src.blocks.push(ins.block_name.clone());
        let mut cell = ins.clone();
        cell.row_count = cell.row_count.max(1);
        cell.column_count = cell.column_count.max(1);
        let cells = cell.array_points();
        assert_eq!(
            cells.len(),
            cell.instance_count(),
            "source array not enumerable"
        );
        for (i, origin) in cells.into_iter().enumerate() {
            let cols = cell.column_count as usize;
            path.push(if cell.instance_count() > 1 {
                format!("{handle:X}[{},{}]", i / cols, i % cols)
            } else {
                format!("{handle:X}")
            });
            self.cells += 1;
            cell.insert_point = origin;
            let world = src.world * cell.get_transform() * Transform::from_translation(-base);
            for &h in &children.entity_handles {
                let child = child_doc.get_entity(h).expect("unresolved source handle");
                self.visit(
                    child_doc,
                    refs,
                    Source {
                        entity: child,
                        world,
                        blocks: src.blocks.clone(),
                        ..src
                    },
                    path,
                );
            }
            path.pop();
        }
    }
}

// Public fixtures use a single primary row for each leaf except definitions
// and expanded curves. Fail on any unclassified type in the ledger below.
const EXPANDED: &[&str] = &["3DSOLID", "MLINE", "REGION", "BODY", "SURFACE"];

fn check_single_instances(
    inventory: &Inventory,
    scene: &_rust_core::scene_ir::NormalizedScene,
) -> BTreeMap<&'static str, usize> {
    assert!(!scene.truncated && scene.missing_xrefs_count == 0);
    assert_eq!(scene.block_instances.len(), inventory.cells, "INSERT cells");
    let mut expected = BTreeMap::new();
    let mut expanded = BTreeMap::new();
    let mut definitions = 0;
    for (id, src) in &inventory.leaves {
        match src.kind() {
            "ATTDEF" => definitions += 1,
            k if EXPANDED.contains(&k) => {
                expanded.insert(id, 0usize);
            }
            _ => {
                expected.insert(id, src);
            }
        }
    }
    let mut counts = BTreeMap::new();
    let mut by_source = HashMap::new();
    let mut by_file = HashMap::new();
    for e in &scene.entities {
        let id = (e.handle, e.insert_handle_path.to_vec());
        if let Some(src) = inventory.leaves.get(&id) {
            assert_eq!(e.source_document_id == 0, src.file == "host");
            assert_eq!(
                *by_source.entry(e.source_document_id).or_insert(src.file),
                src.file
            );
            assert_eq!(
                *by_file.entry(src.file).or_insert(e.source_document_id),
                e.source_document_id
            );
        }
        match e.etype.as_str() {
            "STITCHED_TOKEN" | "ATTRIB" | "ATTDEF" => continue,
            "ACAD_TABLE_CELL" => {
                assert_eq!(inventory.leaves[&id].kind(), "ACAD_TABLE");
                assert!(e.sub_id.is_some());
                continue;
            }
            k if EXPANDED.contains(&k) => {
                let src = &inventory.leaves[&id];
                assert_eq!(src.kind(), k);
                assert_eq!(src.blocks, e.block_path.as_ref());
                assert_eq!(src.layer, e.layer);
                *expanded.get_mut(&id).unwrap() += 1;
                continue;
            }
            _ => {}
        }
        let src = expected
            .remove(&id)
            .unwrap_or_else(|| panic!("extra or duplicate {} {id:?}", e.etype));
        let kind = src.kind();
        assert_eq!(kind, e.etype, "{} {id:?}", src.file);
        if let EntityType::Line(l) = src.entity {
            let ends = e.spatial.as_ref().unwrap().line().unwrap();
            for (a, b) in [l.start, l.end].into_iter().zip(ends) {
                let p = src.world.apply(a);
                assert!(
                    close(p.x, b[0]) && close(p.y, b[1]) && close(p.z, b[2]),
                    "{id:?}"
                );
            }
        }
        assert_eq!(src.blocks, e.block_path.as_ref(), "{} {id:?}", src.file);
        assert_eq!(src.layer, e.layer, "{} {id:?}", src.file);
        *counts.entry(kind).or_default() += 1;
        let same = |a: [f64; 2], b: [f64; 2]| close(a[0], b[0]) && close(a[1], b[1]);
        let check_points = |points: &[[f64; 2]]| {
            assert!(
                points.len() == e.points.len()
                    && points.iter().zip(&e.points).all(|(&a, &b)| same(a, b)),
                "{} {kind} {id:?} points",
                src.file
            );
        };
        let conic = |point: &dyn Fn(f64) -> Vector3| {
            let arc = e.projected_arc.as_ref().expect("missing projected conic");
            for u in [0., 0.25, 0.5, 0.75, 1.] {
                let (x, y) = arc.point(arc.start + u * arc.sweep);
                let p = src.project(point(u));
                assert!(
                    same(p, [x, y]),
                    "{} {kind} {id:?} at {u}: {p:?} != [{x}, {y}]",
                    src.file
                );
            }
        };
        let vertices = |normal, elevation, points: Vec<_>| {
            let ocs = Matrix3::arbitrary_axis(normal);
            let mut remaining = e.points.iter();
            for (i, (x, y)) in points.into_iter().enumerate() {
                let p = src.project(ocs * Vector3::new(x, y, elevation));
                assert!(
                    remaining.any(|&q| same(p, q)),
                    "{} {kind} {id:?} missing vertex {i} {p:?}",
                    src.file
                );
            }
        };
        match src.entity {
            EntityType::Line(line) => {
                let [a, b] = [src.project(line.start), src.project(line.end)];
                check_points(&[a, b]);
                assert!(
                    close(e.length, (a[0] - b[0]).hypot(a[1] - b[1])),
                    "{} LINE {id:?} length",
                    src.file
                );
            }
            EntityType::Point(p) => check_points(&[src.project(p.location)]),
            EntityType::Circle(c) => conic(&|u| c.point_at_angle_wcs(std::f64::consts::TAU * u)),
            EntityType::Arc(a) => {
                conic(&|u| a.point_at_angle_wcs(a.start_angle + a.sweep_angle() * u))
            }
            EntityType::Ellipse(el) => {
                let minor = el.normal.normalize().cross(&el.major_axis) * el.minor_axis_ratio;
                let span = if el.is_full() {
                    std::f64::consts::TAU
                } else {
                    (el.end_parameter - el.start_parameter).rem_euclid(std::f64::consts::TAU)
                };
                conic(&|u| {
                    let t = el.start_parameter + span * u;
                    el.center + el.major_axis * t.cos() + minor * t.sin()
                });
            }
            EntityType::LwPolyline(p) => vertices(
                p.normal,
                p.elevation,
                p.vertices
                    .iter()
                    .map(|v| (v.location.x, v.location.y))
                    .collect(),
            ),
            EntityType::Polyline2D(p) => vertices(
                p.normal,
                p.elevation,
                p.vertices
                    .iter()
                    .map(|v| (v.location.x, v.location.y))
                    .collect(),
            ),
            EntityType::Polyline3D(p) => check_points(
                &p.vertices
                    .iter()
                    .map(|v| src.project(v.position))
                    .collect::<Vec<_>>(),
            ),
            _ => {}
        }
    }
    assert!(
        expected.is_empty(),
        "missing {} instances, first {:?}",
        expected.len(),
        expected
            .iter()
            .take(10)
            .map(|(k, s)| (k, s.file, s.kind()))
            .collect::<Vec<_>>()
    );
    assert!(
        expanded.values().all(|n| *n > 0),
        "missing expanded sources: {:?}",
        expanded
            .iter()
            .filter(|(_, n)| **n == 0)
            .take(10)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        counts.values().sum::<usize>() + definitions + expanded.len(),
        inventory.leaves.len()
    );
    counts
}

// Use the two face uses of each edge as the reference, independent of the
// bridge's enumeration of edge records. Never collapse equal XY coordinates.
fn check_solid_instances(
    inventory: &Inventory,
    scene: &_rust_core::scene_ir::NormalizedScene,
) -> (usize, usize, usize, usize) {
    use acadrust::entities::acis::{
        SatCoedge, SatEdge, SatEllipseCurve, SatIntCurve, SatPoint, SatStraightCurve, SatVertex,
        Sense,
    };
    use rstar::{primitives::Line, PointDistance};
    let mut expected: BTreeMap<_, _> = inventory
        .leaves
        .iter()
        .filter(|(_, source)| matches!(source.entity, EntityType::Solid3D(_)))
        .collect();
    let mut groups = BTreeMap::new();
    for e in scene.entities.iter().filter(|e| e.etype == "3DSOLID") {
        groups
            .entry((e.handle, &e.insert_handle_path))
            .or_insert_with(Vec::new)
            .push(e);
    }
    let mut checked = (0, 0, 0, 0);
    for ((handle, path), mut rows) in groups {
        let src = expected
            .remove(&(handle, path.to_vec()))
            .unwrap_or_else(|| panic!("unexpected or ambiguous solid {handle:X} {path:?}"));
        assert!(rows
            .iter()
            .all(|e| e.block_path.as_ref() == src.blocks && e.layer == src.layer));
        let EntityType::Solid3D(solid) = src.entity else {
            unreachable!()
        };
        let sat = solid.acis_data.parse().expect("public solid must parse");
        let mut uses = BTreeMap::new();
        for coedge in sat.records.iter().filter_map(SatCoedge::from_record) {
            *uses.entry(coedge.edge().index().unwrap()).or_insert(0usize) += 1;
        }
        assert!(!uses.is_empty());
        let (matrix, offset, scale) = sat.placement();
        let project = |(x, y, z): (f64, f64, f64)| {
            let axis = |i: usize| {
                offset[i] + scale * (x * matrix[0][i] + y * matrix[1][i] + z * matrix[2][i])
            };
            src.project(Vector3::new(axis(0), axis(1), axis(2)))
        };
        let world = |ptr| {
            let vertex = SatVertex::from_record(sat.resolve(ptr).unwrap()).unwrap();
            project(
                SatPoint::from_record(sat.resolve(vertex.point()).unwrap())
                    .unwrap()
                    .position(),
            )
        };
        checked.0 += 1;
        checked.1 += uses.len();
        // Match the most constrained rows first. A spline may project to a line.
        let mut uses: Vec<_> = uses.into_iter().collect();
        uses.sort_by_key(|&(id, _)| {
            let edge = SatEdge::from_record(sat.record(id).unwrap()).unwrap();
            SatStraightCurve::from_record(sat.resolve(edge.curve()).unwrap()).is_none()
        });
        for (id, count) in uses {
            assert_eq!(count, 2, "{handle:X} edge {id}");
            let edge = SatEdge::from_record(sat.record(id).unwrap()).unwrap();
            let a = world(edge.start_vertex());
            let b = world(edge.end_vertex());
            let same = |p: [f64; 2], q: [f64; 2]| close(p[0], q[0]) && close(p[1], q[1]);
            let curve = sat.resolve(edge.curve()).unwrap();
            let mut samples = vec![a, b];
            let straight = SatStraightCurve::from_record(curve).is_some();
            let ellipse = SatEllipseCurve::from_record(curve);
            let conic = ellipse.is_some();
            if let Some(el) = ellipse {
                checked.2 += 1;
                let v = |(x, y, z)| Vector3::new(x, y, z);
                let major = v(el.major_axis());
                let minor = v(el.normal()).normalize().cross(&major) * el.ratio();
                let sign = if edge.sense() == Sense::Reversed {
                    -1.
                } else {
                    1.
                };
                samples = (0..=1024)
                    .map(|i| {
                        let t = sign
                            * (edge.start_param()
                                + (edge.end_param() - edge.start_param()) * i as f64 / 1024.);
                        let p = v(el.center()) + major * t.cos() + minor * t.sin();
                        project((p.x, p.y, p.z))
                    })
                    .collect();
            } else if !straight {
                checked.3 += 1;
                let ic = SatIntCurve::from_record(curve).unwrap();
                samples = ic
                    .sample_range(edge.start_param(), edge.end_param(), 1024)
                    .into_iter()
                    .map(project)
                    .collect();
                assert_eq!(samples.len(), 1025, "{handle:X} missing reference {id}");
            }
            let length: f64 = samples
                .windows(2)
                .map(|w| (w[0][0] - w[1][0]).hypot(w[0][1] - w[1][1]))
                .sum();
            let tol = if straight { 1e-8 } else { 1e-6 + length * 1e-4 };
            let i = rows
                .iter()
                .position(|row| {
                    // A projected arc can share both endpoints and length with a line.
                    if row.projected_arc.is_some() != conic
                        || (straight && row.points.len() != 2)
                        || !row.length.is_finite()
                        || !length.is_finite()
                        || (row.length - length).abs() > tol
                    {
                        return false;
                    }
                    if row.closed {
                        return edge.start_vertex() == edge.end_vertex()
                            && row.projected_arc.is_some()
                            && samples.iter().all(|p| {
                                p[0] >= row.bbox[0] - tol
                                    && p[0] <= row.bbox[2] + tol
                                    && p[1] >= row.bbox[1] - tol
                                    && p[1] <= row.bbox[3] + tol
                            });
                    }
                    if let Some(arc) = &row.projected_arc {
                        let (x, y) = arc.point(arc.start + arc.sweep * 0.5);
                        if samples.len() != 1025 || !same([x, y], samples[512]) {
                            return false;
                        }
                    }
                    let (p, q) = (row.points[0], *row.points.last().unwrap());
                    if !((same(p, a) && same(q, b)) || (same(p, b) && same(q, a))) {
                        return false;
                    }
                    straight
                        || conic
                        || row.points.iter().all(|p| {
                            samples
                                .windows(2)
                                .any(|w| Line::new(w[0], w[1]).distance_2(p) <= tol * tol)
                        })
                })
                .unwrap_or_else(|| {
                    panic!(
                        "missing {handle:X} edge {id} {path:?} {} {a:?} {b:?} len={length}",
                        curve.entity_type
                    )
                });
            rows.swap_remove(i);
        }
        assert!(rows.is_empty(), "extra projected edges {handle:X} {path:?}");
    }
    assert!(
        expected.is_empty(),
        "lost source solids: {:?}",
        expected.keys()
    );
    checked
}

fn read_public(p: &Path) -> CadDocument {
    let raw = DwgReader::from_file(p).unwrap().read_with_stats().unwrap();
    assert!(raw.stats.stream_completed && raw.stats.record_stream_read);
    assert_eq!(raw.stats.skipped_source_records, 0);
    raw.document
}

#[test]
fn public_source_instances() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/public_dwgs");
    let mut files = Vec::new();
    for dir in [&root, &root.join("xref_office")] {
        files.extend(
            std::fs::read_dir(dir)
                .unwrap()
                .map(|f| f.unwrap().path())
                .filter(|p| p.extension().is_some_and(|s| s == "dwg")),
        );
    }
    assert_eq!(files.len(), 15);
    files.sort();
    for drawing in files {
        let name = drawing.file_name().unwrap().to_str().unwrap();
        if matches!(
            name,
            "lineweights.dwg" | "sample_AC1018.dwg" | "canteen.dwg"
        ) {
            continue;
        }
        let mut refs = HashMap::new();
        let office = name == "new-office-layout-with-xref.dwg";
        if office {
            let file = "Landscaping_REV1.dwg";
            refs.insert(file.to_owned(), read_public(&drawing.with_file_name(file)));
        }
        let doc = read_public(&drawing);
        let inventory = Inventory::read(&doc, &refs);
        let scene =
            load_or_build_scene_with_rotate(drawing.to_str().unwrap(), "Model", false).unwrap();
        let xrefs = inventory
            .leaves
            .values()
            .filter(|s| s.file != "host")
            .count();
        assert_eq!(xrefs, if office { 3 } else { 0 });
        let counts = check_single_instances(&inventory, &scene);
        if name == "ACadSharp_geoloc.dwg" {
            assert!(inventory.leaves.is_empty() && scene.entities.is_empty());
        } else {
            assert!(!counts.is_empty(), "{name}");
        }
        let solids = check_solid_instances(&inventory, &scene);
        println!(
            "{name} cells={} rows={} leaves={} xrefs={xrefs} single={} solids={solids:?}",
            inventory.cells,
            scene.entities.len(),
            inventory.leaves.len(),
            counts.values().sum::<usize>()
        );
    }
}

// Same local handles in two attached drawings, with distinct geometry and
// nested MINSERT transforms. Both paths must survive even at equal XY.
#[test]
fn nested_xref_instances() {
    use acadrust::{
        entities::{Circle, Insert, Line, Point, Spline},
        tables::BlockRecord,
        DxfReader, DxfWriter,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut host = CadDocument::new();
    let mut refs = HashMap::new();
    for (name, z) in [("LEFT", 7.), ("RIGHT", 17.)] {
        let mut child = CadDocument::new();
        child.header.model_space_insertion_base = Vector3::new(4., 5., 6.);
        let mut shape = BlockRecord::new("SHAPE");
        let owner = child.allocate_handle();
        shape.handle = owner;
        shape.base_point = Vector3::new(2., 3., 1.);
        child.block_records.add(shape).unwrap();
        for mut e in [
            EntityType::Line(Line::from_coords(3., 5., z, 9., 6., 2.)),
            EntityType::Circle(Circle::from_coords(3., 5., z, 2.)),
            EntityType::Point(Point::from_coords(8., 2., z)),
            EntityType::Spline(Box::new(Spline::from_control_points(2, vec![
                Vector3::new(0., 0., z),
                Vector3::new(1., 2., z),
                Vector3::new(2., 0., z),
            ]))),
        ] {
            e.as_entity_mut().common_mut().owner_handle = owner;
            child.add_entity(e).unwrap();
        }
        let mut inner = Insert::new("SHAPE", Vector3::new(20., 10., 4.));
        inner.row_count = 2;
        inner.column_count = 3;
        inner.column_spacing = 8.;
        inner.row_spacing = 11.;
        inner.rotation = 0.3;
        inner.set_x_scale(-2.);
        inner.set_y_scale(1.5);
        child.add_entity(EntityType::Insert(Box::new(inner))).unwrap();
        let mut xref = BlockRecord::new(name);
        xref.flags.is_xref = true;
        xref.xref_path = format!("{name}.dxf");
        let path = dir.path().join(&xref.xref_path);
        DxfWriter::new(&child).write_to_file(&path).unwrap();
        refs.insert(
            xref.xref_path.clone(),
            DxfReader::from_file(&path).unwrap().read().unwrap(),
        );
        host.block_records.add(xref).unwrap();
        let mut outer = Insert::new(name, Vector3::new(10., 40., 22.));
        outer.normal = Vector3::new(0., 0.6, 0.8);
        host.add_entity(EntityType::Insert(Box::new(outer))).unwrap();
    }
    let path = dir.path().join("host.dxf");
    DxfWriter::new(&host).write_to_file(&path).unwrap();
    let doc = DxfReader::from_file(&path).unwrap().read().unwrap();
    let inventory = Inventory::read(&doc, &refs);
    assert_eq!(inventory.cells, 14);
    assert_eq!(inventory.leaves.len(), 48);
    assert_eq!(
        inventory
            .leaves
            .keys()
            .map(|id| id.0)
            .collect::<HashSet<_>>()
            .len(),
        4
    );
    let mut scene = _rust_core::scene_ir::build_normalized_scene_with_opts(
        &doc,
        Some(&path),
        "Model",
        false,
        &[],
    )
    .unwrap();
    let counts = check_single_instances(&inventory, &scene);
    assert_eq!(
        counts,
        BTreeMap::from([("LINE", 12), ("POINT", 12), ("CIRCLE", 12), ("SPLINE", 12)])
    );
    let mut shared = BTreeMap::new();
    for e in scene.entities.iter().filter(|e| e.etype == "SPLINE") {
        let src = &inventory.leaves[&(e.handle, e.insert_handle_path.to_vec())];
        let EntityType::Spline(raw) = src.entity else { panic!("wrong source") };
        let _rust_core::scene_ir::spatial::Geometry::Spline { data } =
            e.spatial.as_ref().unwrap().geometry.as_ref() else { panic!("wrong type") };
        assert_eq!(data.definition.controls[0][2], raw.control_points[0].z);
        let ptr = std::sync::Arc::as_ptr(&data.definition);
        assert_eq!(*shared.entry(e.source_document_id).or_insert(ptr), ptr);
        let placed = data.placed_parts.as_ref().unwrap()[0][0];
        let first = src.world.apply(raw.control_points[0]);
        assert!(close(first.x, placed[0]) && close(first.y, placed[1]) && close(first.z, placed[2]));
    }
    assert_eq!(shared.len(), 2);
    assert_eq!(shared.values().collect::<HashSet<_>>().len(), 2);
    for block in &scene.block_instances {
        if block.insert_handle_path.len() == 1 {
            assert_eq!(block.source_document_id, 0);
            assert!(block.referenced_document_id.is_some());
        } else {
            assert_eq!(block.insert_handle_path.len(), 2);
            assert!(block.referenced_document_id.is_none());
            let parent = scene
                .block_instances
                .iter()
                .find(|b| b.insert_handle_path.as_ref() == &block.insert_handle_path[..1])
                .unwrap();
            assert_eq!(
                parent.referenced_document_id,
                Some(block.source_document_id)
            );
            assert!(scene
                .entities
                .iter()
                .any(|e| e.insert_handle_path == block.insert_handle_path
                    && e.source_document_id == block.source_document_id));
        }
    }
    let first = scene
        .entities
        .iter()
        .position(|e| e.etype == "LINE")
        .unwrap();
    let second = scene
        .entities
        .iter()
        .rposition(|e| e.etype == "LINE")
        .unwrap();
    scene.entities[second] = scene.entities[first].clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        check_single_instances(&inventory, &scene)
    }));
    let failure = result.expect_err("substituted instance must be detected");
    assert!(failure
        .downcast_ref::<String>()
        .is_some_and(|s| s.starts_with("extra or duplicate LINE")));
}
#[test]
fn query_document_provenance() {
    use acadrust::{
        entities::{Insert, MText, Point},
        tables::BlockRecord,
        DxfWriter,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut root = CadDocument::new();
    let mut middle = CadDocument::new();
    let mut leaf = CadDocument::new();
    for doc in [&mut root, &mut middle, &mut leaf] {
        doc.add_entity(EntityType::Point(Point::from_coords(0., 0., 0.)))
            .unwrap();
    }
    for (i, digit) in ["1", "2", "3"].iter().enumerate() {
        let mut text = MText::with_value(digit.to_string(), Vector3::new(i as f64 * 2., 1., 0.));
        text.height = 3.;
        leaf.add_entity(EntityType::MText(Box::new(text))).unwrap();
    }
    let attach = |doc: &mut CadDocument, name: &str| {
        let mut block = BlockRecord::new(name);
        block.flags.is_xref = true;
        block.xref_path = format!("{name}.dxf");
        doc.block_records.add(block).unwrap();
        doc.add_entity(EntityType::Insert(Box::new(Insert::new(name, Vector3::ZERO))))
            .unwrap();
    };
    attach(&mut middle, "LEAF");
    attach(&mut root, "LEAF");
    attach(&mut root, "MIDDLE");
    for (name, doc) in [("ROOT", &root), ("MIDDLE", &middle), ("LEAF", &leaf)] {
        DxfWriter::new(doc)
            .write_to_file(dir.path().join(format!("{name}.dxf")))
            .unwrap();
    }
    let query = |args: &[&str]| {
        let cli = std::env::var_os("CAD_BIN")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_maiyulao-cad").into());
        let output = Command::new(cli)
            .arg("query")
            .arg(dir.path().join("ROOT.dxf"))
            .args(["--json", "--layout", "Model", "--no-rotate"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(data["ok"], true);
        let rows = data[if args.contains(&"--instances") {
            "instances"
        } else {
            "entities"
        }]
        .as_array()
        .unwrap()
        .clone();
        assert!(!json!(rows)
            .to_string()
            .contains(dir.path().to_str().unwrap()));
        rows
    };
    let blocks = query(&["--instances"]);
    assert_eq!(blocks.len(), 3);
    let target = |name: &str| {
        blocks
            .iter()
            .find(|r| r["block_name"] == name && r["source_document_id"] == 0)
            .unwrap()["referenced_document_id"]
            .as_u64()
            .unwrap()
    };
    let middle_id = target("MIDDLE");
    let leaf_id = target("LEAF");
    assert!(middle_id != leaf_id && middle_id > 0 && leaf_id > 0);
    assert!(blocks.iter().any(|r| r["source_document_id"] == middle_id
        && r["referenced_document_id"] == leaf_id
        && r["insert_handle_path"].as_array().unwrap().len() == 2));
    let points = query(&["--type", "POINT"]);
    assert_eq!(points.len(), 4);
    let full = query(&["--type", "POINT", "--include-points"]);
    assert_eq!(full.len(), 4);
    for (a, b) in points.iter().zip(&full) {
        assert_eq!(a["handle"], points[0]["handle"]);
        assert_eq!(a["source_document_id"], b["source_document_id"]);
        assert_eq!(a["insert_handle_path"], b["insert_handle_path"]);
        let expected = match a["block_path"]
            .as_array()
            .unwrap()
            .last()
            .and_then(|v| v.as_str())
        {
            None => 0,
            Some("MIDDLE") => middle_id,
            Some("LEAF") => leaf_id,
            _ => panic!("unexpected block"),
        };
        assert_eq!(a["source_document_id"], expected);
    }
    assert_eq!(
        query(&["--type", "POINT", "--offset", "1", "--limit", "2"]),
        points[1..3]
    );
    let rows = query(&[]);
    let stitched: Vec<_> = rows
        .iter()
        .filter(|e| e["etype"] == "STITCHED_TOKEN")
        .collect();
    assert_eq!(stitched.len(), 2);
    assert_ne!(
        stitched[0]["insert_handle_path"],
        stitched[1]["insert_handle_path"]
    );
    for row in stitched {
        assert_eq!(row["text"], "123");
        assert_eq!(row["handle"], 0);
        assert_eq!(row["handle_hex"], "0");
        let mut glyphs = String::new();
        for part in row["contributors"].as_array().unwrap() {
            let mut matches = rows.iter().filter(|r| {
                r["source_document_id"] == row["source_document_id"]
                    && r["insert_handle_path"] == row["insert_handle_path"]
                    && r["space"] == row["space"]
                    && r["handle_hex"] == part["handle_hex"]
                    && r["etype"] == part["etype"]
                    && r["sub_id"] == part["sub_id"]
            });
            glyphs.push_str(matches.next().unwrap()["text"].as_str().unwrap());
            assert!(matches.next().is_none());
        }
        assert_eq!(glyphs, "123");
        assert_eq!(row["source_document_id"], leaf_id);
        assert!(rows.iter().any(|r| r["etype"] == "MTEXT"
            && r["insert_handle_path"] == row["insert_handle_path"]
            && r["block_path"] == row["block_path"]));
    }
}

#[test]
fn cylinder_projection() {
    use acadrust::entities::{acis::primitives::build_cylinder, Solid3D};
    use acadrust::{CadDocument, DxfWriter};
    let dir = tempfile::tempdir().unwrap();
    let drawing = dir.path().join("cylinder.dxf");
    let mut doc = CadDocument::new();
    let sat = build_cylinder([13., 17., 0.], 3., 5.);
    doc.add_entity(EntityType::Solid3D(Box::new(Solid3D::from_sat(&sat.to_sat_string()))))
        .unwrap();
    DxfWriter::new(&doc).write_to_file(&drawing).unwrap();
    let got = measured(&drawing);
    assert!(close(
        measured_with(&drawing, &["--bbox", "13,10,20,24"]),
        6. * std::f64::consts::PI
    ));
    assert!(
        close(got, 12. * std::f64::consts::PI),
        "cylinder length {got}"
    );
}

// Preserve multiplicity of projected segments and repeated block instances.
#[test]
fn trace_model_lengths() {
    for stem in ["lineweights", "sample_AC1018", "canteen"] {
        let drawing = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../tests/fixtures/public_dwgs/{stem}.dwg"));
        let doc = &read_public(&drawing);
        let refs = HashMap::new();
        let inventory = Inventory::read(doc, &refs);
        let scene =
            load_or_build_scene_with_rotate(drawing.to_str().unwrap(), "Model", false).unwrap();
        let singles = check_single_instances(&inventory, &scene);
        let (solid_instances, solid_edges, conics, splines) =
            check_solid_instances(&inventory, &scene);
        assert_eq!(
            (solid_instances, solid_edges, conics, splines),
            match stem {
                "canteen" => (204, 6012, 1276, 340),
                "sample_AC1018" => (2, 27, 0, 0),
                _ => (0, 0, 0, 0),
            }
        );
        let direct_lines = inventory
            .leaves
            .iter()
            .filter(|((_, p), s)| p.is_empty() && matches!(s.entity, EntityType::Line(_)))
            .count();
        assert!(direct_lines > 0);
        let dir = std::env::var_os("CAD_LENGTH_TRACE").map(std::path::PathBuf::from);
        let mut out = dir.as_ref().map(|root| {
            std::fs::create_dir_all(root).unwrap();
            BufWriter::new(std::fs::File::create_new(root.join(format!("{stem}.jsonl"))).unwrap())
        });
        let mut by_type = BTreeMap::new();
        let mut sources = HashSet::new();
        let mut total = 0.;
        let mut unresolved = 0;
        let mut checked_direct_lines = 0usize;
        for (index, e) in scene.entities.iter().enumerate() {
            let c = LengthPolicy::default().contribution(&scene.layers, e);
            let source = inventory
                .leaves
                .get(&(e.handle, e.insert_handle_path.to_vec()))
                .map(|src| src.entity);
            let direct = e.etype == "LINE" && e.insert_handle_path.is_empty();
            if direct {
                checked_direct_lines += 1;
                let len = e.length;
                let raw_layer = &source.unwrap().common().layer;
                assert_eq!(raw_layer, &e.layer);
                let plot = !raw_layer.eq_ignore_ascii_case("Defpoints")
                    && doc.layers.get(raw_layer).is_none_or(|l| l.is_plottable);
                if !e.occluded_by_wipeout {
                    assert!(
                        close(c.length, if plot { len } else { 0. }),
                        "{stem} contribution {}",
                        e.handle_hex
                    );
                }
            }
            if c.length > 0. {
                if source.is_none() {
                    unresolved += 1;
                }
                let counts = by_type.entry(&e.etype).or_insert((0usize, 0usize, 0.0));
                counts.0 += usize::from(sources.insert((&e.etype, e.handle)));
                counts.1 += 1;
                counts.2 += c.length;
            }
            total += c.length;
            if let Some(ref mut writer) = out {
                let raw_length = match source {
                    Some(EntityType::Line(l)) => Some(l.length()),
                    Some(EntityType::Circle(l)) => Some(l.circumference()),
                    Some(EntityType::Arc(l)) => Some(l.arc_length()),
                    _ => None,
                };
                let mut row = json!({
                    "index":index,"handle":e.handle_hex,"instance":e.insert_handle_path,
                    "source_document_id":e.source_document_id,
                    "block_path":e.block_path,"sub_id":e.sub_id,
                    "raw_type":source.map(|s|s.as_entity().entity_type()),
                    "raw_layer":source.map(|s|&s.common().layer),"raw_local_length":raw_length,
                    "ir_type":e.etype,"layer":e.layer,"ir_length":e.length,"bbox":e.bbox,
                    "direct_line_checked":direct,"contribution":c
                });
                if e.etype == "3DSOLID" {
                    row["points"] = json!(e.points);
                    row["closed"] = json!(e.closed);
                    row["analytic_conic"] = json!(e.projected_arc.is_some());
                }
                serde_json::to_writer(&mut *writer, &row).unwrap();
                writeln!(writer).unwrap();
            }
        }
        if let Some(mut out) = out {
            out.flush().unwrap();
        }
        assert_eq!(direct_lines, checked_direct_lines);
        let cli = measured(&drawing);
        let summary = json!({"build_id":_rust_core::BUILD_ID,"fixture":stem,
            "checked_solids":solid_instances,"conic_edges":conics,"spline_edges":splines,"checked_spatial_edges":solid_edges,
            "direct_lines":direct_lines,"missing_lines":direct_lines-checked_direct_lines,"unresolved_contributions":unresolved,
            "source_leaves":inventory.leaves.len(),"insert_cells":inventory.cells,"checked_single_instances":singles,
            "scene_rows":scene.entities.len(),"sum":total,"cli":cli,
            "columns":["distinct_source_handles","positive_rows","length"],"by_type":by_type});
        println!("{summary}");
        if let Some(root) = dir {
            serde_json::to_writer_pretty(
                std::fs::File::create_new(root.join(format!("{stem}.json"))).unwrap(),
                &summary,
            )
            .unwrap();
        }
        assert_eq!(unresolved, 0, "{stem}");
        assert!(close(total, cli), "{stem}: {total} != {cli}");
    }
}
