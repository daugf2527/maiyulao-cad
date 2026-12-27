//! Evidence attached to a building component. All lengths are metres.
//! A missing value and an explicitly empty set of openings are distinct.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Source {
    pub sha256: String,
    pub insert_path: Vec<String>,
    pub handle: String,
    pub field: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fact<T> {
    pub value: T,
    pub evidence: Vec<Source>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Boundary {
    pub points: Vec<[f64; 2]>,
    /// Same order as the segments. A shared edge retains all contributors.
    pub edges: Vec<Vec<Source>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Section {
    pub outer: Boundary,
    pub holes: Option<Fact<Vec<Boundary>>>,
    pub bottom_m: Option<Fact<f64>>,
    pub top_m: Option<Fact<f64>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Component {
    pub id: String,
    pub kind: Option<Fact<String>>,
    pub material: Option<Fact<String>>,
    pub storey: Option<Fact<String>>,
    pub sources: Vec<Source>,
    pub sections: Vec<Section>,
}

impl Source {
    pub fn valid(&self) -> bool {
        self.sha256.len() == 64
            && self.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            && !self.handle.trim().is_empty()
            && !self.field.trim().is_empty()
            && self.insert_path.iter().all(|s| !s.trim().is_empty())
    }
}
impl<T> Fact<T> {
    pub fn supported(&self) -> bool {
        !self.evidence.is_empty() && self.evidence.iter().all(Source::valid)
    }
}
impl Boundary {
    fn linked(&self) -> bool {
        self.points.len() >= 4
            && self.points.first() == self.points.last()
            && self.points.iter().flatten().all(|v| v.is_finite())
            && self.edges.len() + 1 == self.points.len()
            && self
                .edges
                .iter()
                .all(|group| !group.is_empty() && group.iter().all(Source::valid))
    }
}
impl Section {
    /// Require explicit topology and both levels before dispatching a prism.
    pub fn levels(&self) -> Result<(f64, f64), &'static str> {
        let holes = self
            .holes
            .as_ref()
            .filter(|h| h.supported())
            .ok_or("unknown openings")?;
        if !self.outer.linked() || !holes.value.iter().all(Boundary::linked) {
            return Err("unlinked ring");
        }
        let lo = self
            .bottom_m
            .as_ref()
            .filter(|f| f.supported())
            .ok_or("unknown bottom")?
            .value;
        let hi = self
            .top_m
            .as_ref()
            .filter(|f| f.supported())
            .ok_or("unknown top")?
            .value;
        if !(hi > lo && (hi - lo).is_finite()) {
            return Err("invalid levels");
        }
        Ok((lo, hi))
    }
}
