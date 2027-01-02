//! ACIS expansions shared by the passes of one request over one document. Tessellating a curved
//! solid can take seconds, and block boxes, the sheet box and the scene all need the result.
use super::expand_checked;
use acadrust::{CadDocument, EntityType};
use cad_kernel::request_ctx::ScopedThreadSlot;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// Result of [`expand_checked`].
#[derive(Default)]
pub struct Expansion {
    pub items: Vec<EntityType>,
    pub complete: bool,
    /// SAT record number of each item, empty when the items do not come from solid edges.
    pub records: Vec<usize>,
    /// Faces of a planar REGION, empty for every other entity.
    pub faces: Vec<super::RegionFace>,
    /// Whether the area solver reads the rings of [`Self::faces`] the way the area rows do.
    /// Holds for every placement, so the first one decides it.
    pub(crate) rings_verified: OnceLock<bool>,
}

impl Expansion {
    fn compute(e: &EntityType) -> Arc<Self> {
        Arc::new(expand_checked(None, e))
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let rings = self.faces.iter().flat_map(|face| &face.rings);
        let faces = std::mem::size_of_val(self.faces.as_slice())
            + rings.map(|r| std::mem::size_of_val(r) + std::mem::size_of_val(r.as_slice())).sum::<usize>();
        self.items.iter().fold(128 + faces, |sum: usize, item| {
            let points = match item {
                EntityType::Polyline3D(p) => std::mem::size_of_val(p.vertices.as_slice()),
                EntityType::Spline(s) => std::mem::size_of_val(s.control_points.as_slice())
                    .saturating_add(std::mem::size_of_val(s.fit_points.as_slice()))
                    .saturating_add(std::mem::size_of_val(s.knots.as_slice())),
                _ => 0,
            };
            sum.saturating_add(std::mem::size_of::<EntityType>()).saturating_add(points)
        })
    }
}

struct Scope {
    doc: usize,
    /// Every ACIS entity of the document by address. The document stays borrowed while the
    /// scope is active, so no other entity can take one of these addresses.
    entries: HashMap<usize, Option<Arc<Expansion>>>,
    remaining: usize,
}

static ACTIVE: ScopedThreadSlot<Scope> = ScopedThreadSlot::new();

fn is_acis(e: &EntityType) -> bool {
    matches!(
        e,
        EntityType::Solid3D(_) | EntityType::Region(_) | EntityType::Surface(_) | EntityType::Body(_)
    )
}

/// Let [`expand_shared`] keep the expansions of `doc`'s ACIS entities while `run` is active on
/// this thread, within the surface cache budget. An outer scope for the same document stays in
/// use; one for another document is restored afterwards.
pub fn with_shared_expansions<T>(doc: &CadDocument, run: impl FnOnce() -> T) -> T {
    let budget = cad_runtime::runtime_config::RuntimeConfig::from_env().surface_cache_bytes();
    with_budget(doc, budget, run)
}

fn with_budget<T>(doc: &CadDocument, remaining: usize, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<Scope>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = ACTIVE.replace(self.0.take());
        }
    }
    let address = std::ptr::from_ref(doc) as usize;
    if ACTIVE.with(|scope| scope.is_some_and(|s| s.doc == address)) {
        return run();
    }
    let entries: HashMap<_, _> = doc
        .entities()
        .filter(|e| is_acis(e))
        .map(|e| (std::ptr::from_ref(e) as usize, None))
        .collect();
    if entries.is_empty() || remaining == 0 {
        return run();
    }
    let _restore = Restore(ACTIVE.replace(Some(Scope { doc: address, entries, remaining })));
    run()
}

/// [`expand_checked`] without a document, reusing the result inside [`with_shared_expansions`].
pub fn expand_shared(e: &EntityType) -> Arc<Expansion> {
    if !is_acis(e) {
        return Expansion::compute(e);
    }
    let key = std::ptr::from_ref(e) as usize;
    let known = ACTIVE.with(|scope| scope.and_then(|s| s.entries.get(&key).cloned().flatten()));
    if let Some(expansion) = known {
        crate::cad_trace!("acis.reuse", "parts" => expansion.items.len());
        return expansion;
    }
    let start = std::time::Instant::now();
    let expansion = Expansion::compute(e);
    let bytes = expansion.estimated_bytes();
    let kept = ACTIVE.with_mut(|scope| {
        let Some(scope) = scope else { return false };
        let Some(entry) = scope.entries.get_mut(&key) else { return false };
        let Some(left) = scope.remaining.checked_sub(bytes) else { return false };
        scope.remaining = left;
        *entry = Some(Arc::clone(&expansion));
        true
    });
    crate::cad_trace!("acis.expand", "parts" => expansion.items.len(),
        "complete" => expansion.complete, "us" => start.elapsed().as_micros(), "bytes" => bytes,
        "kept" => kept);
    expansion
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::{acis::primitives::build_box, Solid3D};

    const BUDGET: usize = 1 << 20;

    fn doc_with_box(size: f64) -> CadDocument {
        let mut doc = CadDocument::new();
        let sat = build_box([0.0, 0.0, 0.0], size, size, size);
        doc.add_entity(EntityType::Solid3D(Box::new(Solid3D::from_sat(&sat.to_sat_string()))))
            .unwrap();
        doc
    }

    fn solid(doc: &CadDocument) -> &EntityType {
        doc.entities().find(|e| is_acis(e)).unwrap()
    }

    fn reused(e: &EntityType) -> bool {
        let (first, second) = (expand_shared(e), expand_shared(e));
        assert_eq!(first.items.len(), 12);
        assert_eq!(first.records, second.records);
        Arc::ptr_eq(&first, &second)
    }

    #[test]
    fn expansions_are_shared_only_for_the_document_in_scope() {
        let (doc, other) = (doc_with_box(3.0), doc_with_box(5.0));
        assert!(!reused(solid(&doc)));
        with_budget(&doc, BUDGET, || {
            assert!(reused(solid(&doc)));
            // Same handle and content, but not an entity of the document in scope.
            assert!(!reused(&solid(&doc).clone()));
            assert!(!reused(solid(&other)));
            let outer = expand_shared(solid(&doc));
            with_budget(&other, BUDGET, || {
                assert!(reused(solid(&other)));
                assert!(!reused(solid(&doc)));
            });
            with_budget(&doc, BUDGET, || {
                assert!(Arc::ptr_eq(&outer, &expand_shared(solid(&doc))));
            });
            assert!(Arc::ptr_eq(&outer, &expand_shared(solid(&doc))));
        });
        assert!(!reused(solid(&doc)));
    }

    #[test]
    fn expansions_over_budget_are_not_kept() {
        let doc = doc_with_box(3.0);
        for budget in [0, 256] {
            with_budget(&doc, budget, || assert!(!reused(solid(&doc))));
        }
    }
}
