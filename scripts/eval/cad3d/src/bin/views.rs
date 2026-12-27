//! Controlled round trip. Split verified sections into plan, front and side
//! projections. Compare matching without and with a known base, never giving
//! the plan matcher an identifier, a top level or a component height.
#[path = "../../../../../rust/plugins/domains/component.rs"]
mod component;
use component::Component;
use geo::{BoundingRect, LineString};
use pathfinding::prelude::{kuhn_munkres, Matrix};
use serde_json::json;
use std::{
    error::Error,
    fs::File,
    io::{BufRead, BufReader},
};

type Span = [f64; 2];
type Plan = [Span; 2];

// Exact projection equality is intentional for a lossless, registered fixture.
// Dummy columns permit abstention. A chosen assignment alone does not prove identity.
fn assign<T: PartialEq>(plans: &[T], views: &[T]) -> Vec<Option<usize>> {
    let mut scores = Matrix::new(plans.len(), views.len() + plans.len(), 0i64);
    let mut rows = vec![0; plans.len()];
    let mut cols = vec![0; views.len()];
    for (i, p) in plans.iter().enumerate() {
        for (j, v) in views.iter().enumerate() {
            if p == v {
                scores[(i, j)] = 1;
                rows[i] += 1;
                cols[j] += 1;
            }
        }
    }
    let (_, choice) = kuhn_munkres(&scores);
    choice
        .into_iter()
        .enumerate()
        .map(|(i, j)| {
            (j < views.len() && scores[(i, j)] == 1 && rows[i] == 1 && cols[j] == 1).then_some(j)
        })
        .collect()
}

fn main() -> Result<(), Box<dyn Error>> {
    let file = std::env::args().nth(1).ok_or("expected components.jsonl")?;
    let mut plans: Vec<Plan> = vec![];
    let mut keys = vec![];
    let mut levels = vec![];
    let mut facts = vec![];
    let mut unique = std::collections::HashSet::new();
    for row in BufReader::new(File::open(file)?).lines() {
        let component: Component = serde_json::from_str(&row?)?;
        for (k, s) in component.sections.into_iter().enumerate() {
            if plans.len() >= 512 {
                return Err("partition limit".into());
            }
            let key = format!("{}/{k}", component.id);
            if !unique.insert(key.clone()) {
                return Err("duplicate reference".into());
            }
            let (bottom, top) = s.levels()?;
            let rect = LineString::from(s.outer.points)
                .bounding_rect()
                .ok_or("empty plan")?;
            plans.push([[rect.min().x, rect.max().x], [rect.min().y, rect.max().y]]);
            keys.push(key);
            levels.push([bottom, top]);
            facts.push((s.bottom_m, s.top_m));
        }
    }
    let n = plans.len();
    if n == 0 {
        return Err("empty plan".into());
    }
    let mut front: Vec<_> = (0..n).rev().collect();
    let mut side = front.clone();
    side.rotate_left(n / 2);
    front.rotate_left(n / 3);
    let compare = |axis: usize, order: &[usize], known_base: bool| {
        let spans: Vec<_> = plans
            .iter()
            .enumerate()
            .map(|(i, p)| (p[axis], known_base.then_some(levels[i][0])))
            .collect();
        let views: Vec<_> = order.iter().map(|&j| spans[j]).collect();
        assign(&spans, &views)
    };
    let x = compare(0, &front, false);
    let y = compare(1, &side, false);
    let xb = compare(0, &front, true);
    let yb = compare(1, &side, true);
    let mut with_base = 0;
    // Upper bound only: an oracle has already paired the two vertical views.
    let paired = assign(&plans, &front.iter().map(|&j| plans[j]).collect::<Vec<_>>());
    let mut accepted = 0;
    let mut wrong = 0;
    let mut details = vec![];
    for i in 0..n {
        let a = x[i].map(|j| front[j]);
        let b = y[i].map(|j| side[j]);
        let both = a.zip(b).filter(|&(j, k)| levels[j] == levels[k]);
        let oracle = paired[i].map(|j| front[j]);
        let ax = xb[i].map(|j| front[j]);
        let by = yb[i].map(|j| side[j]);
        let based = ax.zip(by).filter(|&(j, k)| levels[j] == levels[k]);
        if a.into_iter()
            .chain(b)
            .chain(oracle)
            .chain(ax)
            .chain(by)
            .any(|j| j != i)
        {
            wrong += 1;
        }
        accepted += usize::from(both.is_some());
        with_base += usize::from(based.is_some());
        let evidence = |(j, k): (usize, usize)| {
            json!({"front":keys[j],"side":keys[k],"bottom_top_m":levels[j],
              "front_facts":facts[j],"side_facts":facts[k]})
        };
        details.push(
            json!({"reference":keys[i],"plan":plans[i],"front":a.map(|j|&keys[j]),
          "side":b.map(|j|&keys[j]),"prelinked":oracle.map(|j|&keys[j]),"consensus":both.map(evidence),
          "known_base_m":levels[i][0],"with_base":based.map(evidence)}),
        );
    }
    println!(
        "{}",
        json!({"mode":"registered_same_source_projection","sections":n,
        "front_unique":x.iter().flatten().count(),"side_unique":y.iter().flatten().count(),
        "prelinked_unique":paired.iter().flatten().count(),"consensus":accepted,
        "review":n-accepted,"with_base":with_base,"review_with_base":n-with_base,"identity_errors":wrong,"details":details})
    );
    if wrong != 0 {
        return Err("incorrect correspondence".into());
    }
    Ok(())
}

#[test]
fn missing_repeated_and_permuted() {
    assert_eq!(
        assign(&[1, 1, 2, 3, 4], &[4, 1, 2, 2]),
        vec![None, None, None, None, Some(0)]
    );
    assert_eq!(assign(&[1, 2], &[2, 1]), vec![Some(1), Some(0)]);
    assert_eq!(assign(&[1], &[]), vec![None]);
}
