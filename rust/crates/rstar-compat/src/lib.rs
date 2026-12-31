//! Forward `geo-polygonize-core 1.3`'s `rstar 0.12` calls to `rstar 0.14` (which depends on
//! patched `heapless >= 0.9.4`, eliminating RUSTSEC-2026-0574..0582 from `heapless 0.8.0`).
//! Remove when `geo-polygonize-core` accepts `rstar 0.14` directly.
pub use rstar_014::{
    AABB, Envelope, Point, PointDistance, RTreeObject, SelectionFunction, primitives,
};

#[derive(Clone, Debug, Default)]
pub struct RTree<T: RTreeObject>(rstar_014::RTree<T>);

impl<T: RTreeObject> RTree<T> {
    #[inline]
    pub fn bulk_load(elements: Vec<T>) -> Self {
        Self(rstar_014::RTree::bulk_load(elements))
    }

    #[inline]
    pub fn locate_with_selection_function<S: SelectionFunction<T>>(
        &self,
        selection_function: S,
    ) -> impl Iterator<Item = &T> {
        self.0.locate_with_selection_function(selection_function)
    }

    /// `rstar 0.12` takes `&T::Envelope`; `rstar 0.14` takes `T::Envelope` by value.
    #[inline]
    pub fn locate_in_envelope_intersecting<'a>(
        &'a self,
        envelope: &T::Envelope,
    ) -> impl Iterator<Item = &'a T>
    where
        T::Envelope: Copy,
    {
        self.0.locate_in_envelope_intersecting(*envelope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug)]
    struct BoxItem {
        aabb: AABB<[f64; 2]>,
        id: usize,
    }

    impl RTreeObject for BoxItem {
        type Envelope = AABB<[f64; 2]>;
        fn envelope(&self) -> Self::Envelope {
            self.aabb
        }
    }

    struct Contains(AABB<[f64; 2]>);
    impl SelectionFunction<BoxItem> for Contains {
        fn should_unpack_parent(&self, parent: &AABB<[f64; 2]>) -> bool {
            parent.contains_envelope(&self.0)
        }
        fn should_unpack_leaf(&self, leaf: &BoxItem) -> bool {
            leaf.aabb.contains_envelope(&self.0)
        }
    }

    #[test]
    fn forwards_intersect_and_selection_queries() {
        let tree = RTree::bulk_load(vec![
            BoxItem { aabb: AABB::from_corners([0.0, 0.0], [10.0, 10.0]), id: 0 },
            BoxItem { aabb: AABB::from_corners([2.0, 2.0], [3.0, 3.0]), id: 1 },
            BoxItem { aabb: AABB::from_corners([2.5, 2.5], [4.0, 4.0]), id: 2 },
        ]);
        let q = AABB::from_corners([2.0, 2.0], [3.0, 3.0]);
        assert_eq!(tree.locate_in_envelope_intersecting(&q).count(), 3);
        let mut containing: Vec<_> = tree.locate_with_selection_function(Contains(q)).map(|x| x.id).collect();
        containing.sort_unstable();
        assert_eq!(containing, vec![0, 1]);
    }
}
