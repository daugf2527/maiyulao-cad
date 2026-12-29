//! A path budget can discard geometry without dropping the entire source entity.
use acadrust::Handle;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Count a source handle once across INSERTs, viewports and pages. Handles in
/// different XREFs are independent. Source paths stay internal.
#[derive(Clone, Debug, Default)]
pub(crate) struct HatchLimits(HashMap<PathBuf, HashSet<Handle>>);

impl HatchLimits {
    pub(super) fn record(&mut self, source: &Path, handle: Handle) {
        if let Some(handles) = self.0.get_mut(source) {
            handles.insert(handle);
        } else {
            self.0.insert(source.to_owned(), HashSet::from([handle]));
        }
    }

    pub(crate) fn include(&mut self, page: &Self) {
        for (path, handles) in &page.0 {
            self.0.entry(path.clone()).or_default().extend(handles);
        }
    }

    pub(crate) fn append_reason(&self, reasons: &mut Vec<String>) {
        let count: usize = self.0.values().map(HashSet::len).sum();
        if count != 0 {
            reasons.push(format!("hatch_path_limit({count})"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hatch_limit_counts_distinct_sources_across_pages() {
        let mut page = HatchLimits::default();
        let mut book = HatchLimits::default();
        page.record(Path::new("a.dxf"), Handle::new(7));
        book.include(&page);
        page.record(Path::new("a.dxf"), Handle::new(7));
        page.record(Path::new("b.dxf"), Handle::new(7));
        page.record(Path::new("b.dxf"), Handle::new(8));
        book.include(&page);
        let mut reasons = Vec::new();
        book.append_reason(&mut reasons);
        assert_eq!(reasons, ["hatch_path_limit(3)"]);
    }
}
