//! Native AutoCAD `.dst` encrypted Sheet Set reader backed by `acadrust::sheet_set`.
//!
//! Decrypts binary `.dst` files via `acadrust::sheet_set::SheetSetDatabase` and
//! projects the XML hierarchy into a clean JSON-serializable [`SheetSetTree`].

use std::collections::BTreeMap;
use std::path::Path;

use acadrust::sheet_set::{self, ComponentKind, Element, SheetSetDatabase};
use serde::{Deserialize, Serialize};

use crate::StandardsError;

/// One sheet entry inside a `.dst` Sheet Set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetNode {
    pub id: String,
    pub number: String,
    pub title: String,
    pub description: String,
    pub layout_name: Option<String>,
    pub layout_handle: Option<String>,
    pub dwg_file_path: Option<String>,
    pub custom_props: BTreeMap<String, String>,
}

/// A hierarchical subset container (`AcSmSubset`) holding nested subsets and sheets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubsetNode {
    pub id: String,
    pub name: String,
    pub description: String,
    pub subsets: Vec<SubsetNode>,
    pub sheets: Vec<SheetNode>,
}

/// Complete decrypted `.dst` Sheet Set tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetSetTree {
    pub id: String,
    pub name: String,
    pub description: String,
    pub file_revision: i32,
    pub project_name: Option<String>,
    pub project_number: Option<String>,
    pub custom_properties: BTreeMap<String, String>,
    pub subsets: Vec<SubsetNode>,
    pub sheets: Vec<SheetNode>,
}

impl SheetSetTree {
    /// Return every sheet in the tree (both top-level sheets and sheets nested in subsets)
    /// in depth-first traversal order.
    pub fn all_sheets(&self) -> Vec<&SheetNode> {
        let mut out = Vec::new();
        out.extend(self.sheets.iter());
        for sub in &self.subsets {
            collect_subset_sheets(sub, &mut out);
        }
        out
    }
}

fn collect_subset_sheets<'a>(subset: &'a SubsetNode, out: &mut Vec<&'a SheetNode>) {
    collect_subset_sheets_rec(subset, out, 0);
}

fn collect_subset_sheets_rec<'a>(
    subset: &'a SubsetNode,
    out: &mut Vec<&'a SheetNode>,
    depth: usize,
) {
    const MAX_DST_DEPTH: usize = 64;
    if depth >= MAX_DST_DEPTH {
        return;
    }
    out.extend(subset.sheets.iter());
    for child in &subset.subsets {
        collect_subset_sheets_rec(child, out, depth + 1);
    }
}

/// Read and decrypt a binary AutoCAD `.dst` file from disk into a [`SheetSetTree`].
pub fn read_dst_file(path: impl AsRef<Path>) -> Result<SheetSetTree, StandardsError> {
    let db = read_dst_database(path)?;
    Ok(sheet_set_database_to_tree(&db))
}

/// Read and decrypt a binary AutoCAD `.dst` file into the underlying
/// [`acadrust::sheet_set::SheetSetDatabase`].
pub fn read_dst_database(path: impl AsRef<Path>) -> Result<SheetSetDatabase, StandardsError> {
    let path_str = path.as_ref().to_string_lossy();
    let db = SheetSetDatabase::read(&path_str)?;
    Ok(db)
}

/// Decrypt an in-memory binary `.dst` buffer into a [`SheetSetTree`].
pub fn read_dst_bytes(bytes: &[u8]) -> Result<SheetSetTree, StandardsError> {
    let db = SheetSetDatabase::from_bytes(bytes)?;
    Ok(sheet_set_database_to_tree(&db))
}

/// Convert an already-opened [`SheetSetDatabase`] into a JSON-ready [`SheetSetTree`].
pub fn sheet_set_database_to_tree(db: &SheetSetDatabase) -> SheetSetTree {
    let root_set = db.sheet_set();
    let mut custom_props = BTreeMap::new();
    for (k, v, _flags) in sheet_set::custom_properties(root_set) {
        custom_props.insert(k, v);
    }

    let mut subsets = Vec::new();
    let mut sheets = Vec::new();
    for child in &root_set.children {
        match ComponentKind::of(child) {
            Some(ComponentKind::Subset) => subsets.push(build_subset(db, child)),
            Some(ComponentKind::Sheet) => sheets.push(build_sheet(db, child)),
            _ => {}
        }
    }

    SheetSetTree {
        id: root_set.id().to_string(),
        name: db.name().to_string(),
        description: root_set.prop("Desc").unwrap_or("").to_string(),
        file_revision: db.file_revision(),
        project_name: root_set
            .prop("ProjectName")
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        project_number: root_set
            .prop("ProjectNumber")
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        custom_properties: custom_props,
        subsets,
        sheets,
    }
}

fn build_subset(db: &SheetSetDatabase, el: &Element) -> SubsetNode {
    build_subset_rec(db, el, 0)
}

fn build_subset_rec(db: &SheetSetDatabase, el: &Element, depth: usize) -> SubsetNode {
    const MAX_DST_DEPTH: usize = 64;
    let mut subsets = Vec::new();
    let mut sheets = Vec::new();
    if depth < MAX_DST_DEPTH {
        for child in &el.children {
            match ComponentKind::of(child) {
                Some(ComponentKind::Subset) => {
                    subsets.push(build_subset_rec(db, child, depth + 1))
                }
                Some(ComponentKind::Sheet) => sheets.push(build_sheet(db, child)),
                _ => {}
            }
        }
    }
    SubsetNode {
        id: el.id().to_string(),
        name: el.prop("Name").unwrap_or("").to_string(),
        description: el.prop("Desc").unwrap_or("").to_string(),
        subsets,
        sheets,
    }
}

fn build_sheet(db: &SheetSetDatabase, el: &Element) -> SheetNode {
    let id = el.id().to_string();
    let layout = db.layout_reference(&id, "Layout");
    let mut custom_props = BTreeMap::new();
    for (k, v, _flags) in sheet_set::custom_properties(el) {
        custom_props.insert(k, v);
    }

    SheetNode {
        id,
        number: el.prop("Number").unwrap_or("").to_string(),
        title: el.prop("Title").unwrap_or("").to_string(),
        description: el.prop("Desc").unwrap_or("").to_string(),
        layout_name: layout
            .as_ref()
            .map(|r| r.name.clone())
            .filter(|s| !s.is_empty()),
        layout_handle: layout
            .as_ref()
            .map(|r| r.handle.clone())
            .filter(|s| !s.is_empty()),
        dwg_file_path: layout
            .as_ref()
            .map(|r| r.file_name.clone())
            .filter(|s| !s.is_empty()),
        custom_props,
    }
}
