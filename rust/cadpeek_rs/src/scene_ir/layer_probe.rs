//! Offline diagnostics for scripts/eval/layer_review.py. No release hooks.
use super::*;
use crate::fidelity_ext::ResolvedXref;
use acadrust::types::{Matrix3, Transform, Vector3};
use acadrust::{CadDocument, EntityType, SemanticNodeV1 as Node, SemanticPartV1 as Part, SemanticReferenceV1 as Ref};
use rustc_hash::FxHashMap;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::BufWriter;
use std::path::Path;

fn install_review_hooks() {
    review_hooks::register_review_hooks(review_hooks::ReviewProbeHooks {
        review_option,
        selected_inputs,
        spline_cuts,
        strict_ends,
    });
}

// One immutable list per drawing. Use a separate test process per policy so
// review switches and the trace writer cannot leak between trials.
#[test]
#[ignore = "requires a frozen mixed partition manifest and CADPEEK_TRACE_JSONL"]
fn trace_partitions() {
    install_review_hooks();
    let file = std::env::var("CAD_REVIEW_FILE").unwrap();
    let scene = load_or_build_scene_with_rotate(&file, "Model", false).unwrap();
    assert!(!scene.truncated && crate::cad_trace::is_enabled());
    let manifest = std::fs::read(std::env::var("CAD_REVIEW_GROUPS").unwrap()).unwrap();
    let groups: Vec<Vec<usize>> = serde_json::from_slice(&manifest).unwrap();
    let med = median_text_height_world(&scene);
    for rows in groups {
        let space = &scene.entities[rows[0]].space;
        assert!(rows.iter().all(|&i| scene.entities[i].space == *space));
        let input = collect_scene_area_inputs(&scene, Some(rows.clone()), &AreaCollectScope {
            layers: &[], frozen_layers: None, norm_bbox: None,
            include_nonplot_layers: true, include_occluded: true,
        });
        let bucket = &input.by_space[space];
        assert!(bucket.closed_contours.is_empty());
        let segments = &bucket.open_segments;
        let bbox = bbox_from_points(&rows.iter().flat_map(|&i| {
            scene.entities[i].points.iter().copied()
        }).collect::<Vec<_>>()).unwrap();
        let scale = scene.space_scale(space);
        // Explicit sensitivity trial at twice the partition's drafting tolerance.
        let gap = review_option("gap").then(|| {
            (bbox[2] - bbox[0]).hypot(bbox[3] - bbox[1]) * 2e-6 / scale
        });
        crate::cad_trace!("partition.begin", "rows" => rows, "gap" => gap,
            "sources" => rows.iter().map(|&i| source::identity(&scene.entities[i])).collect::<Vec<_>>());
        let result = stitch::stitch_for_probe(&scene, segments, scale, med, gap);
        assert!(!result.any_step_trunc && result.reasons.is_empty());
        assert_eq!(result.processed, segments.len());
        crate::cad_trace!("partition.end", "snapped" => result.gap_snapped,
            "input" => segments.len(), "walks" => result.stitched.iter().map(|f| {
                json!({"points":f.pts, "edges":f.origins.edges})
            }).collect::<Vec<_>>());
    }
}

pub(super) fn review_option(option: &str) -> bool {
    std::env::var_os("CAD_REVIEW_FILE").is_some()
        && std::env::var("CAD_REVIEW_LINES")
            .is_ok_and(|s| s.split(',').any(|tag| tag == option))
}

fn span_contacts(scene: &NormalizedScene, origins: &LoopOrigins) -> Option<Value> {
    let arc = origins.edges.iter().find_map(|(_, s)| {
        scene.entities[s.chord[0]].projected_arc.as_deref()
    })?;
    let mut spans = BTreeMap::new();
    for (_, s) in &origins.edges {
        let Some(map) = &scene.entities[s.chord[0]].spline_map else { continue };
        let index = s.spline_parameters(scene)?.span;
        if spans.contains_key(&index) { continue; }
        let span = &map.spans[map.spans.binary_search_by_key(&index, |s| s.index).ok()?];
        let record = match span.arc_crossings(arc) {
            Ok(hits) => json!({"span":index,"hits":hits}),
            Err(reason) => json!({"span":index,"error":reason}),
        };
        spans.insert(index, record);
    }
    Some(json!(spans.into_values().collect::<Vec<_>>()))
}

// Compare like-for-like stations only on edges whose contributors are all
// mapped splines. Preserve record indices even for repeated scene rows.
fn shared_sections(scene: &NormalizedScene, ring: &ClosedLoopRow) -> Vec<Value> {
    let mut sections = Vec::new();
    let mut start = 0;
    for group in ring.origins.edges.chunk_by(|a,b| a.0 == b.0) {
        let first = start;
        start += group.len();
        if group.len() < 2 || group.iter().any(|(_,s)| scene.entities[s.chord[0]].spline_map.is_none()) {
            continue;
        }
        let edge = group[0].0;
        let points = [ring.vertices[edge], ring.vertices[(edge + 1) % ring.vertices.len()]];
        let mut contributors = Vec::new();
        for (i, (_, source)) in group.iter().enumerate() {
            let entity = &scene.entities[source.chord[0]];
            let map = entity.spline_map.as_ref().unwrap();
            let range = source.spline_parameters(scene).unwrap();
            let span = &map.spans[map.spans.binary_search_by_key(&range.span, |s| s.index).unwrap()];
            let samples = [0.25, 0.5, 0.75].map(|t| {
                match span.section(range.local, points, t) {
                    Ok(hit) => json!(hit),
                    Err(reason) => json!({"error":reason}),
                }
            });
            contributors.push(json!({"source":first+i,"samples":samples}));
        }
        sections.push(json!({"edge":edge,"contributors":contributors}));
    }
    sections
}

fn xyz(p: Vector3) -> [f64; 3] {
    [p.x, p.y, p.z]
}

fn native(e: &EntityType) -> Value {
    match e {
        EntityType::Line(v) => json!({"start":xyz(v.start),"end":xyz(v.end)}),
        EntityType::Point(v) => json!({"location":xyz(v.location)}),
        EntityType::Circle(v) => {
            json!({"center":xyz(v.center),"radius":v.radius,"normal":xyz(v.normal)})
        }
        EntityType::Arc(v) => {
            json!({"center":xyz(v.center),"radius":v.radius,"normal":xyz(v.normal),"start":v.start_angle,"end":v.end_angle})
        }
        EntityType::Ellipse(v) => {
            json!({"center":xyz(v.center),"major":xyz(v.major_axis),"ratio":v.minor_axis_ratio,"normal":xyz(v.normal),"start":v.start_parameter,"end":v.end_parameter})
        }
        EntityType::LwPolyline(v) => {
            json!({"vertices":v.vertices.iter().map(|p|[p.location.x,p.location.y,p.bulge]).collect::<Vec<_>>(),"normal":xyz(v.normal),"elevation":v.elevation})
        }
        _ if cad_kernel::is_insert(e) => {
            let v = cad_kernel::as_insert(e).unwrap();
            json!({"block":v.block_name,"at":xyz(v.insert_point),"rows":v.row_count,"columns":v.column_count,"angle":v.rotation,"scale":[v.x_scale(),v.y_scale(),v.z_scale()],"attributes":v.attributes.iter().map(|a|json!([format!("{:X}",a.common.handle.value()),a.tag,a.value])).collect::<Vec<_>>()})
        }
        EntityType::Text(v) => {
            json!({"text":v.value,"at":xyz(v.insertion_point),"height":v.height})
        }
        EntityType::MText(v) => json!({"text":v.value,"at":xyz(v.insertion_point)}),
        EntityType::Dimension(v) => json!({"block":v.base().block_name,"text":v.base().text}),
        EntityType::Spline(v) => {
            json!({"degree":v.degree,"controls":v.control_points.iter().map(|p|xyz(*p)).collect::<Vec<_>>(),"weights":v.weights,"knots":v.knots,
                "fit":v.fit_points.iter().map(|p|xyz(*p)).collect::<Vec<_>>(),"parameterization":v.knot_parameterization,
                "closed":v.flags.closed,"periodic":v.flags.periodic,"tangents":[xyz(v.begin_tangent),xyz(v.end_tangent)]})
        }
        _ => Value::Null,
    }
}

fn inventory(doc: &CadDocument, id: usize) -> Value {
    let mut relations = BTreeMap::new();
    let mut unresolved = Vec::new();
    let mut tables = 0;
    let mut classes = 0;
    let mut unsupported = 0;
    let mut delimiters = Vec::new();
    let objects: HashMap<_, _> = doc
        .objects
        .iter()
        .map(|(h, v)| (std::ptr::from_ref(v), format!("{:X}", h.value())))
        .collect();
    let reference = |r: Ref<'_>| match r {
        Ref::Resolved(Node::Entity(e)) => format!("entity:{:X}", e.common().handle.value()),
        Ref::Resolved(Node::Object(o)) => format!(
            "object:{}",
            objects
                .get(&std::ptr::from_ref(o))
                .map_or("?", String::as_str)
        ),
        Ref::Resolved(Node::TableRecord(_)) => "table".to_owned(),
        Ref::Resolved(Node::Document) => "document".to_owned(),
        Ref::Unresolved => "unresolved".to_owned(),
    };
    doc.semantic_inventory_v1().visit(|part| match part {
        Part::Relationship {
            kind,
            source,
            target,
        } => {
            let kind = format!("{kind:?}");
            *relations.entry(kind.clone()).or_insert(0usize) += 1;
            if matches!(source, Ref::Unresolved) || matches!(target, Ref::Unresolved) {
                unresolved
                    .push(json!({"kind":kind,"from":reference(source),"to":reference(target)}));
            }
        }
        Part::Entity(acadrust::SemanticEntityV1::Typed(e)) => {
            let kind = match e {
                EntityType::Block(_) => "BLOCK",
                EntityType::BlockEnd(_) => "ENDBLK",
                _ => return,
            };
            delimiters.push(
                json!({"type":kind,"h":format!("{:X}",e.common().handle.value()),
                "owner":format!("{:X}",e.common().owner_handle.value())}),
            );
        }
        Part::Entity(acadrust::SemanticEntityV1::Unsupported { .. }) => unsupported += 1,
        Part::Class(_) => classes += 1,
        Part::TableRecord(_) => tables += 1,
        _ => {}
    });
    let entities:Vec<_>=doc.entities().map(|e|{
        let c=e.common();
        json!({"h":format!("{:X}",c.handle.value()),"owner":format!("{:X}",c.owner_handle.value()),
               "type":crate::dxftype_name(e),"layer":c.layer,"hidden":c.invisible,"data":native(e)})
    }).collect();
    let layers:Vec<_>=doc.layers.iter().map(|l|json!({"name":l.name,"off":l.flags.off,"frozen":l.flags.frozen,"plot":l.is_plottable})).collect();
    let blocks:Vec<_>=doc.block_records.iter().map(|b|{
        let bp = cad_kernel::block_base_point(doc, &b.name);
        json!({"name":b.name,"h":format!("{:X}",b.handle.value()),"base":xyz(bp),"xref":b.flags.is_xref||b.flags.is_xref_overlay,"members":b.entity_handles.len()})
    }).collect();
    json!({"id":id,"version":format!("{:?}",doc.version),"entities":entities,"relations":relations,"unresolved":unresolved,
           "delimiters":delimiters,"unsupported":unsupported,"objects":objects.len(),"tables":tables,"classes":classes,"layers":layers,"blocks":blocks})
}

// Reference placement follows the upstream transform API, independent of BuildCtx.
fn reference_points(e: &EntityType, world: Transform) -> (Vec<[f64; 2]>, &'static str) {
    let xy = |p| {
        let q = world.apply(p);
        [q.x, q.y]
    };
    let conic = |f: &dyn Fn(f64) -> Vector3| (0..=64).map(|i| xy(f(i as f64 / 64.0))).collect();
    let tau = std::f64::consts::TAU;
    match e {
        EntityType::Line(v) => (vec![xy(v.start), xy(v.end)], "points"),
        EntityType::Point(v) => (vec![xy(v.location)], "points"),
        EntityType::Circle(v) => (conic(&|u| v.point_at_angle_wcs(tau * u)), "conic"),
        EntityType::Arc(v) => (
            conic(&|u| v.point_at_angle_wcs(v.start_angle + v.sweep_angle() * u)),
            "conic",
        ),
        EntityType::Ellipse(v) => {
            let minor = cad_kernel::normalize_ocs_normal(v.normal).cross(&v.major_axis) * v.minor_axis_ratio;
            let span = if v.is_full() {
                tau
            } else {
                (v.end_parameter - v.start_parameter).rem_euclid(tau)
            };
            (
                conic(&|u| {
                    let t = v.start_parameter + span * u;
                    v.center + v.major_axis * t.cos() + minor * t.sin()
                }),
                "conic",
            )
        }
        EntityType::LwPolyline(p) => {
            let m = Matrix3::arbitrary_axis(cad_kernel::normalize_ocs_normal(p.normal));
            (
                p.vertices
                    .iter()
                    .map(|v| xy(m * Vector3::new(v.location.x, v.location.y, p.elevation)))
                    .collect(),
                "vertices",
            )
        }
        EntityType::Polyline2D(p) => {
            let m = Matrix3::arbitrary_axis(cad_kernel::normalize_ocs_normal(p.normal));
            (
                cad_kernel::entity_geom::polyline::polyline2d_curve(p)
                    .iter()
                    .map(|v| xy(m * Vector3::new(v.location.x, v.location.y, p.elevation)))
                    .collect(),
                "vertices",
            )
        }
        EntityType::Polyline3D(p) => (
            cad_kernel::entity_geom::polyline::polyline3d_curve(p).iter().map(|v| xy(v.position)).collect(),
            "points",
        ),
        _ => (Vec::new(), "identity"),
    }
}

#[derive(Clone, Copy)]
struct Placement<'a> {
    doc: &'a CadDocument,
    id: usize,
    refs: &'a [ResolvedXref],
    world: Transform,
    layer: &'a str,
}

struct Walker<'a> {
    ids: BTreeMap<&'a Path, usize>,
    path: Vec<String>,
    leaves: Vec<Value>,
    cells: Vec<Value>,
    notes: Vec<Value>,
    visits: usize,
}

impl Walker<'_> {
    fn visit(&mut self, mut src: Placement<'_>, e: &EntityType) {
        self.visits += 1;
        assert!(
            self.visits <= 2_000_000,
            "reference traversal budget exceeded"
        );
        let c = e.common();
        let h = format!("{:X}", c.handle.value());
        let layer = if matches!(c.layer.as_str(), "" | "0") {
            src.layer
        } else {
            c.layer.as_str()
        };
        let mut note = |reason: &str| {
            self.notes
                .push(json!({"doc":src.id,"h":h,"path":self.path,"reason":reason}))
        };
        if c.invisible
            || src
                .doc
                .layers
                .get(layer)
                .is_some_and(|l| l.flags.off || l.flags.frozen)
        {
            note("hidden");
            return;
        }
        let Some(ins) = cad_kernel::as_insert(e) else {
            let (points, mode) = reference_points(e, src.world);
            self.leaves.push(json!({"doc":src.id,"h":h,"path":self.path,"layer":layer,"type":crate::dxftype_name(e),"points":points,"check":mode}));
            return;
        };
        if self.path.len() >= 64 {
            note("depth");
            return;
        }
        let Some(b) = cad_kernel::resolve_insert_block(src.doc, ins) else {
            note("missing_block");
            return;
        };
        let host_base = cad_kernel::block_base_point(src.doc, &ins.block_name);
        let owner = src.id;
        let (block, base) = if b.flags.is_xref || b.flags.is_xref_overlay {
            let Some(x) = src
                .refs
                .iter()
                .find(|x| x.block_name.eq_ignore_ascii_case(&ins.block_name))
            else {
                note("missing_xref");
                return;
            };
            let Some(child) = x.doc.block_records.get("*Model_Space") else {
                note("missing_model");
                return;
            };
            src.doc = &x.doc;
            src.id = self.ids[x.resolved_path.as_path()];
            src.refs = &x.children;
            (
                child,
                host_base + src.doc.header.model_space_insertion_base,
            )
        } else {
            (b, host_base)
        };
        let mut cell = ins.clone();
        cell.row_count = cell.row_count.max(1);
        cell.column_count = cell.column_count.max(1);
        let count = cell.instance_count();
        assert!(count <= 40_000, "array budget exceeded");
        let cols = cell.column_count as usize;
        let origins = cell.array_points();
        assert_eq!(origins.len(), count);
        for (i, origin) in origins.into_iter().enumerate() {
            self.path.push(if count > 1 {
                format!("{h}[{},{}]", i / cols, i % cols)
            } else {
                h.clone()
            });
            cell.insert_point = origin;
            let world = src.world * cell.get_transform() * Transform::from_translation(-base);
            self.cells.push(json!({"doc":owner,"h":h,"path":self.path,"child":src.id,"block":ins.block_name,
              "basis":([Vector3::ZERO,Vector3::UNIT_X,Vector3::UNIT_Y,Vector3::UNIT_Z].map(|v|xyz(world.apply(v))))}));
            for &key in &block.entity_handles {
                if let Some(child) = src.doc.get_entity(key) {
                    self.visit(
                        Placement {
                            layer,
                            world,
                            ..src
                        },
                        child,
                    );
                } else {
                    self.notes.push(json!({"doc":src.id,"h":format!("{:X}",key.value()),"path":self.path,"reason":"missing_child"}));
                }
            }
            self.path.pop();
        }
    }
}
fn collect<'a>(refs: &'a [ResolvedXref], docs: &mut BTreeMap<&'a Path, &'a CadDocument>) {
    for x in refs {
        docs.insert(x.resolved_path.as_path(), &x.doc);
        collect(&x.children, docs);
    }
}

fn upstream(doc: &CadDocument) -> Value {
    let options = acadrust::render::CompileOptions {
        max_vertices: Some(4_000_000),
        ..Default::default()
    };
    let scene = acadrust::render::compile(doc, &options);
    let paths = scene
        .strokes
        .iter()
        .map(|s| {
            json!([
                format!("{:X}", s.source.handle.value()),
                s.points.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>(),
                s.closed
            ])
        })
        .collect::<Vec<_>>();
    let fills = scene
        .fills
        .iter()
        .map(|s| {
            json!([
                format!("{:X}", s.source.handle.value()),
                s.triangles.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>()
            ])
        })
        .collect::<Vec<_>>();
    let skipped: Vec<_> = scene
        .skipped
        .iter()
        .map(|s| json!([format!("{:X}", s.source.handle.value()), s.kind, s.reason]))
        .collect();
    json!({"paths":paths,"fills":fills,"skipped":skipped,"fallbacks":scene.fallbacks.len(),"fonts":scene.missing_fonts,"pictures":scene.pictures.len(),"glyphs":scene.glyphs.len()})
}

/// Narrow only the selected original chord ends, including every noded copy.
type SplineCut = ([[usize; 2]; 2], [f64; 2], [f64; 2]);

pub(super) fn spline_cuts() -> Option<Vec<SplineCut>> {
    let requested = std::env::var("CAD_REVIEW_SPLINE_CUTS").ok()?;
    assert!(review_option("boundaries") && crate::cad_trace::is_enabled());
    let cuts: Vec<SplineCut> = serde_json::from_str(&requested).unwrap();
    assert!(!cuts.is_empty());
    Some(cuts)
}

pub(super) fn strict_ends(segments: &[OpenSeg]) -> Option<HashSet<usize>> {
    let requested = std::env::var("CAD_REVIEW_STRICT_ENDS").ok()?;
    if !review_option("boundaries") {
        return None;
    }
    let ends: Vec<[usize; 3]> = serde_json::from_str(&requested).unwrap();
    assert!(ends.iter().all(|end| end[2] <= 1));
    Some(matching_ends(segments, &ends))
}

fn matching_ends(segments: &[OpenSeg], ends: &[[usize; 3]]) -> HashSet<usize> {
    let mut selected = HashSet::new();
    for (i, seg) in segments.iter().enumerate() {
        let Some(src) = seg.origin else { continue };
        for &[row, chord, end] in ends {
            if src.chord != [row, chord] { continue; }
            for (k, &t) in src.interval.iter().enumerate() {
                if t == end as f64 {
                    selected.insert(2 * i + k);
                }
            }
        }
    }
    selected
}

#[test]
fn selected_chord_ends_follow_split_intervals_and_direction() {
    let mut segments = Vec::new();
    for (row, chord, t0, t1) in [
        (1, 2, 0., 0.7), (1, 2, 0.7, 1.), (1, 2, 0.7, 0.),
        (2, 2, 0., 1.), (1, 3, 0., 1.),
    ] {
        let mut line = OpenSeg::straight((0., 0.), (1., 0.), "0");
        line.origin = Some(EdgeSource::whole(row, chord).portion(t0, t1));
        segments.push(line);
    }
    assert_eq!(matching_ends(&segments, &[[1, 2, 0]]), HashSet::from([0, 5]));
    assert_eq!(matching_ends(&segments, &[[1, 2, 1]]), HashSet::from([3]));
}

pub(super) fn selected_inputs(space: &str) -> BTreeMap<usize, String> {
    let Some(path) = std::env::var_os("CAD_REVIEW_SELECTION") else {
        return BTreeMap::new();
    };
    let mut requested: BTreeMap<String, BTreeMap<usize, String>> =
        serde_json::from_reader(std::fs::File::open(path).unwrap()).unwrap();
    requested.remove(space).unwrap_or_default()
}

fn create_review_raw() -> std::fs::File {
    std::fs::File::create_new(std::env::var_os("CAD_REVIEW_RAW").unwrap()).unwrap()
}

fn export_selected_rings(path: &Path, rows: &str) {
    let ids: Vec<usize> = serde_json::from_str(rows).unwrap();
    assert!(!ids.is_empty());
    let version = crate::verify_file_snapshot_version(path, None).unwrap();
    let scene = load_or_build_scene_with_rotate(path.to_str().unwrap(), "Model", false).unwrap();
    let summary = scene.try_closed_loops_all().unwrap();
    let mut rings = BTreeMap::new();
    let mut sources = BTreeMap::new();
    for id in ids {
        let ring = summary.rows.iter().find(|r| r.id == id).expect("unknown ring");
        let o = &ring.origins;
        for &row in o.contours.iter().chain(&o.duplicates).chain(o.edges.iter().map(|(_, e)| &e.chord[0])) {
            sources.entry(row).or_insert_with(|| {
                let e = &scene.entities[row];
                let mut src = if e.handle == 0 {
                    source::identity(e)
                } else {
                    source::evidence(&scene, e, &source::key(&version, &scene, e))
                };
                src["points"] = json!(e.points);
                src["spline_map"] = json!(e.spline_map);
                src["closed"] = json!(e.closed);
                src
            });
        }
        let splines: Vec<_> = o.edges.iter().enumerate().filter_map(|(k, (_, edge))| {
            Some((k, edge.spline_parameters(&scene)?))
        }).collect();
        assert!(rings.insert(id, json!({
            "ring":ring, "origins":o, "inputs":o.area_inputs, "splines":splines,
        })).is_none());
    }
    crate::verify_file_snapshot_version(path, Some(&version)).unwrap();
    let out = create_review_raw();
    let mut writer = BufWriter::new(out);
    serde_json::to_writer(&mut writer, &json!({
        "version":version, "total":summary.rows.len(), "rings":rings, "sources":sources,
        "strict":FacePolicy::measurement().strict_cluster, "truncated":scene.truncated,
        "missing_xrefs":scene.missing_xref_blocks,
    })).unwrap();
    std::io::Write::flush(&mut writer).unwrap();
}

fn export_boundaries(path: &Path) {
    let file = path.to_str().unwrap();
    let version = crate::verify_file_snapshot_version(path, None).unwrap();
    let scene = load_or_build_scene_with_rotate(file, "Model", false).unwrap();
    let loops = extract_closed_loops_in_scene(&scene, &[], None, 0., false, 0);
    let cache = scene.try_closed_loops_all().unwrap();
    let links: Vec<_> = loops.loops.iter().map(|r| &r.origins.area_inputs).collect();
    let samples: BTreeMap<_, _> = cache.traces.iter().flat_map(|space| &space.boundaries)
        .filter_map(|b| b.sample).map(|[row, _]| {
            let e = &scene.entities[row];
            (row, json!([e.source_document_id, e.space, e.insert_handle_path, e.handle_hex,
                         e.etype, e.sub_id, e.layer]))
        }).collect();
    let mut writer = BufWriter::new(create_review_raw());
    let mut state = xxhash_rust::xxh3::Xxh3::new();
    let mut buffer = Vec::new();
    for entity in &scene.entities {
        buffer.clear();
        serde_json::to_writer(&mut buffer, entity).unwrap();
        state.update(&buffer);
    }
    let scene_key = area_trace::digest(&(state.digest128().to_le_bytes(), &scene.units, scene.ucs_deg));
    crate::verify_file_snapshot_version(path, Some(&version)).unwrap();
    let mut report = json!({
        "version":version, "scene_key":scene_key, "strict":FacePolicy::measurement().strict_cluster,
        "truncated":scene.truncated, "missing_xrefs":scene.missing_xref_blocks,
        "areas":cache.traces, "loops":loops, "ring_inputs":links, "samples":samples,
    });
    if let Ok(rows) = std::env::var("CAD_REVIEW_ROWS") {
        let mut sources = BTreeMap::new();
        for row in serde_json::from_str::<Vec<usize>>(&rows).unwrap() {
            let e = &scene.entities[row];
            assert_ne!(e.handle, 0, "unresolved source");
            let id = source::key(&version, &scene, e);
            assert!(sources.insert(row, source::evidence(&scene, e, &id)).is_none());
        }
        report["sources"] = json!(sources);
    }
    if let Ok(ends) = std::env::var("CAD_REVIEW_STRICT_ENDS") {
        report["strict_ends"] = serde_json::from_str(&ends).unwrap();
    }
    if let Some(cuts) = spline_cuts() {
        report["spline_cuts"] = json!(cuts);
    }
    if let Ok(ids) = std::env::var("CAD_REVIEW_CHORDS") {
        let chords: HashSet<[usize; 2]> = serde_json::from_str(&ids).unwrap();
        let mut affected = BTreeMap::new();
        for ring in &cache.rows {
            let o = &ring.origins;
            if o.edges.iter().any(|(_, src)| chords.contains(&src.chord)) {
                affected.insert(ring.id, json!({"ring":ring,"origins":o,"inputs":o.area_inputs}));
            }
        }
        report["affected"] = json!(affected);
    }
    serde_json::to_writer(&mut writer, &report).unwrap();
    std::io::Write::flush(&mut writer).unwrap();
}

// Small, controlled knot-spline fixtures only. Keep the placement stages
// separate so the oracle can identify the first change in intersection count.
fn export_spline_stages(path: &Path) {
    use curvo::prelude::{Decompose, NurbsCurve2D};
    use nalgebra::Point3;

    let version = crate::verify_file_snapshot_version(path, None).unwrap();
    let scene = load_or_build_scene_with_rotate(path.to_str().unwrap(), "Model", false).unwrap();
    assert!(!scene.truncated && scene.missing_xref_blocks.is_empty());
    let mut rows = Vec::new();
    for e in &scene.entities {
        let Some(spatial) = e.spatial.as_ref() else { continue };
        let spatial::Geometry::Spline { data } = spatial.geometry.as_ref() else { continue };
        let raw = &data.definition;
        let map = e.spline_map.as_ref().unwrap();
        assert_eq!(map.basis, crate::curves::SplineBasis::Knots);
        assert!(!raw.periodic && (1..=3).contains(&raw.degree) && raw.controls.len() <= 64);
        let mat = spatial.matrix();
        let project = |translate: bool| {
            raw.controls.iter().map(|&[x, y, z]| {
                let point = Vector3::new(x, y, z);
                let q = if translate { mat.transform_point(point) } else { mat.transform_vector(point) };
                [q.x, q.y, q.z]
            }).collect::<Vec<_>>()
        };
        let local = project(false);
        let controls = local.iter().enumerate().map(|(i, p)| {
            let w = raw.weights.get(i).copied().unwrap_or(1.);
            Point3::new(p[0] * w, p[1] * w, w)
        }).collect();
        let curve = NurbsCurve2D::<f64>::try_new(raw.degree as usize, controls, raw.knots.to_vec()).unwrap();
        let blocks = curve.try_decompose().unwrap();
        assert_eq!(blocks.len(), map.spans.len());
        let mut parts = Vec::new();
        for (block, span) in blocks.iter().zip(&map.spans) {
            assert_eq!(block.knots_domain(), (span.domain[0], span.domain[1]));
            parts.extend(block.control_points().iter().map(|p| [p.x / p.z, p.y / p.z, 0., p.z]));
        }
        let mut row = source::evidence(&scene, e, &source::key(&version, &scene, e));
        row["linear"] = json!(local);
        row["world"] = json!(project(true));
        row["curvo_local"] = json!([parts]);
        rows.push(row);
    }
    assert!(!rows.is_empty());
    crate::verify_file_snapshot_version(path, Some(&version)).unwrap();
    let out = create_review_raw();
    serde_json::to_writer(out, &json!({"version":version, "rows":rows})).unwrap();
}

#[test]
#[ignore = "invoked by scripts/eval/layer_review.py"]
fn export_layers() {
    install_review_hooks();
    if let Ok(raw_pairs) = std::env::var("CAD_REVIEW_PAIRS") {
        type Input = (Vec<[f64; 3]>, [f64; 2]);
        let cases: Vec<[Input; 2]> = serde_json::from_str(&raw_pairs).unwrap();
        let rows = spline_nodes::replay_pair_cases(&cases).unwrap();
        let out = create_review_raw();
        serde_json::to_writer(out, &rows).unwrap();
        return;
    }
    let file = std::env::var("CAD_REVIEW_FILE").unwrap();
    let path = Path::new(&file);
    if review_option("spline_stages") {
        return export_spline_stages(path);
    }
    if let Ok(rows) = std::env::var("CAD_REVIEW_RINGS") {
        return export_selected_rings(path, &rows);
    }
    if review_option("boundaries") {
        return export_boundaries(path);
    }
    let (doc, probe) = crate::load_cad_doc(path).unwrap();
    let refs = crate::fidelity_ext::resolve_xrefs_rs(
        &doc,
        path,
        crate::fidelity_ext::DEFAULT_XREF_MAX_DEPTH,
    );
    let mut docs = BTreeMap::new();
    collect(&refs, &mut docs);
    let mut documents = vec![inventory(&doc, 0)];
    let mut walker = Walker {
        ids: BTreeMap::new(),
        path: vec![],
        leaves: vec![],
        cells: vec![],
        notes: vec![],
        visits: 0,
    };
    for (p, d) in docs {
        let id = documents.len();
        documents.push(inventory(d, id));
        walker.ids.insert(p, id);
    }
    for e in doc.model_space_entities() {
        walker.visit(
            Placement {
                doc: &doc,
                id: 0,
                refs: &refs,
                world: Transform::identity(),
                layer: "0",
            },
            e,
        );
    }
    let display = upstream(&doc);
    let scene = build_scene_with_references(&doc, Some(path), "Model", false, &[], &refs).unwrap();
    let mut entities = Vec::new();
    for e in &scene.entities {
        let samples = e.projected_arc.as_ref().map(|a| {
            (0..=64)
                .map(|i| a.point(a.start + a.sweep * i as f64 / 64.))
                .collect::<Vec<_>>()
        });
        let length = length::LengthPolicy::default().contribution(&scene.layers, e);
        entities.push(json!({"doc":e.source_document_id,"h":e.handle_hex,"type":e.etype,"path":e.insert_handle_path,"sub":e.sub_id,"layer":e.layer,"space":e.space,"points":e.points,"samples":samples,"closed":e.closed,"bbox":e.bbox,"length":length,"text":e.text}));
        if let Some(map) = &e.spline_map {
            entities.last_mut().unwrap()["spline"] = json!(map);
        }
    }
    let scope = AreaCollectScope {
        layers: &[],
        frozen_layers: None,
        norm_bbox: None,
        include_nonplot_layers: false,
        include_occluded: false,
    };
    let inputs = collect_scene_area_inputs(&scene, None, &scope);
    let mut open = vec![];
    let mut arc_chords = FxHashMap::default();
    let mut closed = vec![];
    for (_, bucket) in BTreeMap::from_iter(inputs.by_space) {
        for seg in bucket.open_segments {
            if let (Some(origin), Some(arc)) = (seg.origin, seg.src_arc) {
                assert!(arc_chords.insert(origin.chord, arc).is_none());
            }
            open.push(json!([
                seg.a,
                seg.b,
                seg.layer.as_ref(),
                seg.is_approx,
                seg.src_arc.is_some(),
                seg.origin.map(|s| s.chord)
            ]));
        }
        for contour in bucket.closed_contours {
            closed.push(json!([
                contour.pts,
                contour.layer,
                contour.src,
                contour.rows
            ]));
        }
    }
    let loops = extract_closed_loops_in_scene(&scene, &[], None, 0., true, 0);
    let output = std::fs::File::create(std::env::var_os("CAD_REVIEW_RAW").unwrap()).unwrap();
    let mut writer = BufWriter::new(output);
    let origins: Vec<_> = loops.loops.iter().map(|row| {
        let o = &row.origins;
        let edges: Vec<_> = o.edges.iter().map(|(i, s)| (*i, s.chord)).collect();
        let spans: Vec<_> = o.edges.iter().map(|(_, s)| s.interval).collect();
        let arcs: Vec<_> = o.edges.iter().enumerate().filter_map(|(k, (_, s))| {
            let arc = arc_chords.get(&s.chord)?;
            Some((k, s.arc_parameters(arc).expect("invalid arc interval")))
        }).collect();
        let splines: Vec<_> = o.edges.iter().enumerate().filter_map(|(k, (_, s))| {
            Some((k, s.spline_parameters(&scene)?))
        }).collect();
        let mut record = json!({"edges":edges,"spans":spans,"arcs":arcs,"splines":splines,"contours":o.contours,"duplicates":o.duplicates});
        if o.edges.len() > row.vertices.len() {
            let shared = shared_sections(&scene, row);
            if !shared.is_empty() {
                record["shared_sections"] = Value::Array(shared);
            }
        }
        if let Some(result) = row.check_arc_spline(&scene) {
            record["curve_check"] = match result {
                Ok(lens) => json!({"status":"two_crossings","hits":lens.hits,"area":lens.area}),
                Err("multiple_spline_chords") => json!({"status":"multiple_spline_chords",
                    "span_contacts":span_contacts(&scene, o).expect("missing spline span")}),
                Err(reason) => json!({"status":reason}),
            };
        }
        record
    }).collect();
    let ring_inputs: Vec<_> = loops.loops.iter().map(|row| &row.origins.area_inputs).collect();
    let traces = scene.try_closed_loops_all().map(|c| &c.traces).ok();
    let data = json!({"schema":7,"areas":traces,"ring_inputs":ring_inputs,"origins":origins,"documents":documents,"probe":probe,"display":display,
        "reference":walker.leaves,"cells":walker.cells,"notes":walker.notes,"scene":entities,"blocks":scene.block_instances,
        "diagnostics":{"truncated":scene.truncated,"invalid":scene.invalid_entities_skipped,"depth":scene.depth_truncated_count,"cycles":scene.cycle_refs_count,"missing_xrefs":scene.missing_xref_blocks,"projection":scene.projection_errors,"splines":scene.spline_errors},
        "open":open,"closed":closed,"loops":loops});
    serde_json::to_writer(&mut writer, &data).unwrap();
    std::io::Write::flush(&mut writer).unwrap();
}
