//! Offline evaluation only. Never invent elevations or mutate the measured scene.
use acadrust::{DxfReader, EntityType};
use geo::{Area, Validation};
use i_overlay::{
    core::{fill_rule::FillRule, overlay_rule::OverlayRule},
    float::overlay::FloatOverlay,
};
use sha2::{Digest, Sha256};
#[path = "../../../../rust/plugins/domains/component.rs"]
mod component;
use parry3d_f64::{
    math::{Pose, Vector},
    query::details::distance_segment_segment,
    shape::Segment,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
};
use truck_meshalgo::prelude::{CalcVolume, MeshableShape, MeshedShape};
use truck_modeling::{builder, Point3, ShellCondition, Solid, Vector3, Wire};
#[cfg(test)]
use truck_modeling::{Edge, Face};

type Check<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Deserialize)]
struct Profile {
    ring: Vec<[f64; 2]>,
    sources: Vec<String>,
    bottom: f64,
    height: f64,
    #[serde(default)]
    holes: Vec<Boundary>,
}

#[derive(Deserialize)]
struct Boundary {
    ring: Vec<[f64; 2]>,
    sources: Vec<String>,
}

fn validate(ring: &[[f64; 2]], sources: &[String]) -> Check<()> {
    if sources.len() < 3
        || ring.len() != sources.len() + 1
        || ring.first() != ring.last()
        || ring.windows(2).any(|s| s[0] == s[1])
        || sources.iter().any(|s| s.trim().is_empty())
    {
        return Err("expected one closed ring with one source per nonzero edge".into());
    }
    Ok(())
}

fn extrude(mut p: Profile) -> Check<Value> {
    validate(&p.ring, &p.sources)?;
    for h in &p.holes {
        validate(&h.ring, &h.sources)?;
    }
    let mut labels = HashSet::new();
    if p.sources
        .iter()
        .chain(p.holes.iter().flat_map(|h| &h.sources))
        .any(|source| !labels.insert(source))
    {
        return Err("duplicate edge source".into());
    }
    let top = p.bottom + p.height;
    if top <= p.bottom || !top.is_finite() {
        return Err("invalid height".into());
    }
    let polygon = geo::Polygon::new(
        geo::LineString::from(p.ring.clone()),
        p.holes
            .iter()
            .map(|h| geo::LineString::from(h.ring.clone()))
            .collect(),
    );
    if !polygon.is_valid() || !polygon.signed_area().is_finite() || polygon.signed_area() == 0. {
        return Err("invalid footprint".into());
    }
    let rings: Vec<_> = std::iter::once(&p.ring)
        .chain(p.holes.iter().map(|h| &h.ring))
        .cloned()
        .collect();
    let shapes = FloatOverlay::<[f64; 2], i64>::from_subj(&rings)
        .overlay(OverlayRule::Subject, FillRule::EvenOdd);
    if shapes.len() != 1 || shapes[0].len() != rings.len() {
        return Err("overlay topology disagreement".into());
    }
    let mut contours = shapes
        .into_iter()
        .next()
        .unwrap()
        .into_iter()
        .map(geo::LineString::from);
    let overlay_area =
        geo::Polygon::new(contours.next().unwrap(), contours.collect()).unsigned_area();
    if !overlay_area.is_finite()
        || (overlay_area - polygon.unsigned_area()).abs() > polygon.unsigned_area() * 1e-7
    {
        return Err("overlay area disagreement".into());
    }
    let mut wires = Vec::new();
    let mut origins = HashMap::new();
    let mut sources = vec![];
    p.holes.insert(
        0,
        Boundary {
            ring: p.ring,
            sources: p.sources,
        },
    );
    for (i, boundary) in p.holes.into_iter().enumerate() {
        let n = boundary.sources.len();
        let vertices: Vec<_> = boundary.ring[..n]
            .iter()
            .map(|&[x, y]| builder::vertex(Point3::new(x, y, p.bottom)))
            .collect();
        let mut wire =
            Wire::from_iter((0..n).map(|i| builder::line(&vertices[i], &vertices[(i + 1) % n])));
        let base = sources.len();
        sources.extend(boundary.sources);
        origins.extend(wire.iter().enumerate().map(|(k, e)| (e.id(), base + k)));
        let area = geo::Polygon::new(geo::LineString::from(boundary.ring), vec![]).signed_area();
        if (area < 0.) == (i == 0) {
            wire.invert();
        }
        wires.push(wire);
    }
    let n = sources.len();
    let face = builder::try_attach_plane(&wires)?;
    let solid: Solid = builder::tsweep(&face, Vector3::new(0., 0., p.height));
    let shells = solid.boundaries();
    if shells.len() != 1
        || shells[0].shell_condition() != ShellCondition::Closed
        || shells[0].len() != n + 2
    {
        return Err("invalid solid".into());
    }
    let mut sides = vec![];
    let mut seen = HashSet::new();
    for (i, f) in solid.face_iter().enumerate() {
        let ids: Vec<_> = f
            .edge_iter()
            .filter_map(|edge| origins.get(&edge.id()).copied())
            .collect();
        if let [k] = ids.as_slice() {
            if !seen.insert(*k) {
                return Err("repeated side".into());
            }
            sides.push(json!({"face":i,"edge":k,"source":sources[*k]}));
        }
    }
    if seen.len() != n {
        return Err("missing side source".into());
    }
    let base_area = polygon.unsigned_area();
    let prism_volume = base_area * p.height;
    let mesh = solid
        .triangulation(truck_modeling::TOLERANCE * 2.)
        .to_polygon();
    let mesh_volume = mesh.volume();
    if !prism_volume.is_finite()
        || !mesh_volume.is_finite()
        || mesh_volume <= 0.
        || (mesh_volume - prism_volume).abs() > prism_volume * 1e-7
    {
        return Err("volume disagreement".into());
    }
    let vertices: Vec<_> = mesh.positions().iter().map(|v| [v.x, v.y, v.z]).collect();
    let triangles: Vec<_> = mesh.tri_faces().iter().map(|t| t.map(|v| v.pos)).collect();
    Ok(
        json!({"closed":true,"faces":shells[0].len(),"sides":sides,"solid":solid,
        "vertices":vertices,"triangles":triangles,
        "base_area":base_area,"overlay_area":overlay_area,"prism_volume":prism_volume,"mesh_volume":mesh_volume}),
    )
}

#[derive(Deserialize)]
struct Source {
    row: usize,
    document: usize,
    path: Vec<String>,
    handle: String,
    world: Vec<[f64; 3]>,
}
#[derive(Deserialize)]
struct Pair {
    rows: [usize; 2],
    instances: [Value; 2],
    index: usize,
    sha256: String,
    epsilon: f64,
    status: String,
}
fn nearest(a: &Source, b: &Source) -> Check<(f64, [usize; 2])> {
    let mut best = (f64::INFINITY, [0, 0]);
    let seg = |s: &[[f64; 3]]| Segment::new(Vector::from_array(s[0]), Vector::from_array(s[1]));
    for (i, x) in a.world.windows(2).enumerate() {
        let first = seg(x);
        for (j, y) in b.world.windows(2).enumerate() {
            let d = distance_segment_segment(&Pose::IDENTITY, &first, &seg(y));
            if !d.is_finite() {
                return Err("nonfinite distance".into());
            }
            if d < best.0 {
                best = (d, [i, j]);
            }
        }
    }
    if !best.0.is_finite() {
        return Err("missing segments".into());
    }
    Ok(best)
}
fn check_pairs(raw: &str, pairs: &str) -> Check<()> {
    let mut map = HashMap::new();
    for line in BufReader::new(File::open(raw)?).lines() {
        let s: Source = serde_json::from_str(&line?)?;
        if map.insert(s.row, s).is_some() {
            return Err("repeated row".into());
        }
    }
    for line in BufReader::new(File::open(pairs)?).lines() {
        let p: Pair = serde_json::from_str(&line?)?;
        for (row, key) in p.rows.iter().zip(&p.instances) {
            let s = map.get(row).ok_or("missing row")?;
            if *key != json!([s.document, s.path, s.handle]) {
                return Err("wrong source".into());
            }
        }
        let (gap, chords) = nearest(&map[&p.rows[0]], &map[&p.rows[1]])?;
        // These distances concern samples only, not analytic intersection proofs.
        println!(
            "{}",
            json!({"sha256":p.sha256,"index":p.index,"rows":p.rows,"instances":p.instances,"previous":p.status,
            "chords":chords,"sample_distance":gap,"within_epsilon":gap<=p.epsilon})
        );
    }
    Ok(())
}

#[derive(Deserialize)]
struct Job {
    id: String,
    handles: Vec<String>,
}

// Single-purpose audit exchange. DXF holds all coordinates and thicknesses.
// The job declares ring ownership, outer first, with no geometric guessing.
fn drawing(file: &str) -> Check<()> {
    use component::{Component, Fact, Section};
    let sha256 = format!("{:x}", Sha256::digest(std::fs::read(file)?));
    let raw = DxfReader::from_file(file)?.read_with_stats()?;
    if !raw.stats.stream_completed
        || raw.stats.skipped_source_records != 0
        || raw.document.header.insertion_units != 6
    {
        return Err("expected complete metre DXF".into());
    }
    let mut entities = HashMap::new();
    for e in raw.document.model_space_entities() {
        let EntityType::LwPolyline(p) = e else {
            return Err("expected only polylines".into());
        };
        let handle = format!("{:X}", p.common.handle.value());
        if entities.insert(handle, p).is_some() {
            return Err("duplicate handle".into());
        }
    }
    let jobs: Vec<Job> = serde_json::from_reader(std::io::stdin().lock())?;
    let mut ids = HashSet::new();
    let mut todo = Vec::new();
    for job in jobs {
        if job.handles.is_empty() || job.id.is_empty() || !ids.insert(job.id.clone()) {
            return Err("missing boundary or duplicate id".into());
        }
        let mut bounds = vec![];
        let mut plane = None;
        let mut inputs = vec![];
        let mut contours = vec![];
        for handle in job.handles {
            let source = |field: String| component::Source {
                sha256: sha256.clone(),
                insert_path: vec![],
                handle: handle.clone(),
                field,
            };
            let p = entities
                .remove(&handle)
                .ok_or("missing or repeated handle")?;
            if !p.is_closed
                || p.normal.x != 0.
                || p.normal.y != 0.
                || p.normal.z != 1.
                || p.constant_width != 0.
                || p.vertices
                    .iter()
                    .any(|v| v.bulge != 0. || v.start_width != 0. || v.end_width != 0.)
            {
                return Err("unsupported boundary".into());
            }
            let z = (p.elevation, p.thickness);
            if plane.replace(z).is_some_and(|other| other != z) {
                return Err("inconsistent heights".into());
            }
            let mut ring: Vec<_> = p
                .vertices
                .iter()
                .map(|v| [v.location.x, v.location.y])
                .collect();
            if ring.len() < 3 {
                return Err("short ring".into());
            }
            if ring.first() != ring.last() {
                ring.push(ring[0]);
            }
            let sources = (0..ring.len() - 1)
                .map(|i| format!("{handle}/{i}"))
                .collect();
            inputs.push(source("LWPOLYLINE".into()));
            contours.push(component::Boundary {
                points: ring.clone(),
                edges: (0..ring.len() - 1)
                    .map(|i| vec![source(format!("edge/{i}"))])
                    .collect(),
            });
            bounds.push(Boundary { ring, sources });
        }
        let (bottom, height) = plane.ok_or("no elevation")?;
        let field = |field: &str| {
            inputs
                .iter()
                .map(|s| component::Source {
                    field: field.into(),
                    ..s.clone()
                })
                .collect()
        };
        let section = Section {
            outer: contours.remove(0),
            holes: Some(Fact {
                value: contours,
                evidence: field("job.handles"),
            }),
            bottom_m: Some(Fact {
                value: bottom,
                evidence: field("elevation"),
            }),
            top_m: (height > 0.).then(|| Fact {
                value: bottom + height,
                evidence: field("elevation+thickness"),
            }),
        };
        let record = Component {
            id: job.id.clone(),
            kind: None,
            material: None,
            storey: None,
            sources: inputs,
            sections: vec![section],
        };
        let outer = bounds.remove(0);
        todo.push((
            record,
            Profile {
                ring: outer.ring,
                sources: outer.sources,
                holes: bounds,
                bottom,
                height,
            },
        ));
    }
    if !entities.is_empty() {
        return Err("unassigned DXF entities".into());
    }
    for (record, p) in todo {
        let item = match record.sections[0]
            .levels()
            .map_err(Into::into)
            .and_then(|_| extrude(p))
        {
            Ok(shape) => json!({"id":record.id,"component":record,"shape":shape}),
            Err(reason) => json!({"id":record.id,"component":record,"review":reason.to_string()}),
        };
        println!("{item}");
    }
    Ok(())
}

fn main() -> Check<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [mode,file] if mode=="drawing"=>drawing(file),
        [mode] if mode == "extrude" => {
            let profile = serde_json::from_reader(std::io::stdin().lock())?;
            println!("{}", extrude(profile)?);
            Ok(())
        }
        [mode, raw, pairs] if mode == "distance" => check_pairs(raw, pairs),
        _ => Err("expected drawing plan.dxf < jobs.json, extrude < profile.json or distance inventory.jsonl pairs.jsonl".into()),
    }
}

#[test]
fn explicit_height() {
    let origin = builder::vertex(Point3::new(0., 0., 0.));
    let line: Edge = builder::tsweep(&origin, Vector3::new(4., 0., 0.));
    let face: Face = builder::tsweep(&line, Vector3::new(0., 3., 0.));
    let solid: Solid = builder::tsweep(&face, Vector3::new(0., 0., 2.));
    assert_eq!(solid.boundaries().len(), 1);
    assert_eq!(solid.boundaries()[0].len(), 6);
}

#[test]
fn side_provenance() {
    for reverse in [false, true] {
        let mut ring = vec![
            [0., 0.],
            [3., 0.],
            [3., 1.],
            [1., 1.],
            [1., 3.],
            [0., 3.],
            [0., 0.],
        ];
        if reverse {
            ring.reverse();
        }
        let profile = Profile {
            holes: vec![],
            ring,
            sources: (0..6).map(|i| format!("L{i}")).collect(),
            bottom: 12.,
            height: 2.,
        };
        let result = extrude(profile).unwrap();
        assert_eq!(result["faces"], 8);
        assert_eq!(result["base_area"], 5.);
        assert!((result["mesh_volume"].as_f64().unwrap() - 10.).abs() < 1e-10);
        assert_eq!(result["sides"].as_array().unwrap().len(), 6);
    }
}

#[test]
fn rejects_open_and_crossed() {
    for ring in [
        vec![[0., 0.], [2., 2.], [2., 0.], [0., 2.], [0., 0.]],
        vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.], [0., 2.]],
    ] {
        assert!(extrude(Profile {
            holes: vec![],
            ring,
            sources: (0..4).map(|i| format!("e{i}")).collect(),
            bottom: 0.,
            height: 3.
        })
        .is_err());
    }
}
#[test]
fn same_plan_different_height() {
    let model = |z| Source {
        row: 0,
        document: 0,
        path: vec![],
        handle: "A".into(),
        world: vec![[0., 0., z], [4., 0., z]],
    };
    assert_eq!(nearest(&model(1.), &model(4.)).unwrap().0, 3.);
}

#[cfg(test)]
fn courtyard() -> Profile {
    Profile {
        ring: vec![[0., 0.], [4., 0.], [4., 4.], [0., 4.], [0., 0.]],
        sources: (0..4).map(|i| format!("outer/{i}")).collect(),
        bottom: -1.,
        height: 2.,
        holes: vec![Boundary {
            ring: vec![[1., 1.], [2., 1.], [2., 2.], [1., 2.], [1., 1.]],
            sources: (0..4).map(|i| format!("inner/{i}")).collect(),
        }],
    }
}

#[test]
fn subtract_hole_and_keep_its_sides() {
    let r = extrude(courtyard()).unwrap();
    assert_eq!(r["base_area"], 15.);
    assert!((r["overlay_area"].as_f64().unwrap() - 15.).abs() < 1e-9);
    assert_eq!(r["faces"], 10);
    assert!((r["mesh_volume"].as_f64().unwrap() - 30.).abs() < 1e-9);
    let sides = r["sides"].as_array().unwrap();
    let labels: HashSet<_> = sides
        .iter()
        .map(|s| s["source"].as_str().unwrap())
        .collect();
    assert_eq!(labels.len(), 8);
    for i in 0..4 {
        assert!(labels.contains(format!("inner/{i}").as_str()));
    }
}

#[test]
fn reject_missing_or_nonpositive_height() {
    let no_height = json!({"ring":[[0,0],[1,0],[0,1],[0,0]],"sources":["a","b","c"],"bottom":1});
    assert!(serde_json::from_value::<Profile>(no_height).is_err());
    for height in [0., -1., f64::NAN] {
        assert_eq!(
            extrude(Profile {
                height,
                ..courtyard()
            })
            .unwrap_err()
            .to_string(),
            "invalid height"
        );
    }
}

#[test]
fn repeated_edge_across_boundaries_is_ambiguous() {
    let mut p = courtyard();
    p.holes[0].sources[0] = p.sources[2].clone();
    assert_eq!(extrude(p).unwrap_err().to_string(), "duplicate edge source");
}
