//! Purge the tile-pyramid outputs a previous export left in the same directory (#1293).
//!
//! `render --tiles` writes into a caller-chosen directory that may already hold an earlier
//! export. Coordinates the new run culls as empty are never written, so without a purge the
//! viewer's `{z}/{x}/{y}` template would keep loading the previous drawing's pixels there.
//! Only files the previous `tilemap.json` itself lists are removed: tiles rebuilt from its
//! numeric `tiles_index` z/x/y plus its `format`, and the fixed `features.geojson` /
//! `index.html` names. Nothing is deleted recursively and no other file is touched.

use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const GEOJSON_FILE: &str = "features.geojson";
const INDEX_HTML_FILE: &str = "index.html";
/// Deepest zoom a tile export can emit (`generate_tiles_*` clamps `max_zoom` to 22).
const MAX_EXPORT_ZOOM: u32 = 22;

#[derive(Deserialize)]
struct PriorTileEntry {
    z: u32,
    x: u32,
    y: u32,
}

#[derive(Deserialize, Default)]
struct PriorManifest {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    tiles_index: Vec<PriorTileEntry>,
    #[serde(default)]
    geojson_path: Option<String>,
    #[serde(default)]
    index_html_path: Option<String>,
}

/// What the export about to be written will own in the output directory.
pub(super) struct NewExport<'a> {
    pub tiles: &'a HashSet<(u32, u32, u32)>,
    /// Tile file extension (`png` / `jpg`), or `None` when no raster tiles are written.
    pub tile_ext: Option<&'a str>,
    pub writes_geojson: bool,
    pub writes_index_html: bool,
}

/// Outputs listed by the `tilemap.json` already present in an export directory.
#[derive(Default)]
pub(super) struct PriorExport {
    tiles: Vec<(u32, u32, u32)>,
    tile_ext: Option<&'static str>,
    geojson: bool,
    index_html: bool,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct PurgeReport {
    pub removed_files: usize,
    pub failed_files: usize,
}

impl PurgeReport {
    /// Degradation reason when stale outputs could not be removed and may still be served.
    pub(super) fn degraded_reason(&self) -> Option<String> {
        (self.failed_files > 0).then(|| format!("stale_tile_outputs_not_purged({})", self.failed_files))
    }
}

impl PriorExport {
    /// Read the previous manifest; a missing or unparsable one lists nothing, so nothing is purged.
    pub(super) fn read(out_root: &Path) -> Self {
        let Ok(text) = fs::read_to_string(out_root.join("tilemap.json")) else {
            return Self::default();
        };
        let Ok(manifest) = serde_json::from_str::<PriorManifest>(&text) else {
            return Self::default();
        };
        let tile_ext = match manifest.format.as_deref() {
            Some("png") => Some("png"),
            Some("jpg") => Some("jpg"),
            _ => None,
        };
        let tiles = if tile_ext.is_some() {
            manifest
                .tiles_index
                .iter()
                .filter(|t| t.z <= MAX_EXPORT_ZOOM)
                .map(|t| (t.z, t.x, t.y))
                .collect()
        } else {
            Vec::new()
        };
        Self {
            tiles,
            tile_ext,
            geojson: manifest.geojson_path.as_deref() == Some(GEOJSON_FILE),
            index_html: manifest.index_html_path.as_deref() == Some(INDEX_HTML_FILE),
        }
    }

    /// Remove every previously listed output the new export does not rewrite.
    pub(super) fn purge_superseded(&self, out_root: &Path, next: &NewExport<'_>) -> PurgeReport {
        let mut report = PurgeReport::default();
        let mut touched_dirs: HashSet<(u32, u32)> = HashSet::new();
        if let Some(ext) = self.tile_ext {
            let same_ext = next.tile_ext == Some(ext);
            for &(z, x, y) in &self.tiles {
                if same_ext && next.tiles.contains(&(z, x, y)) {
                    continue;
                }
                let tile = out_root.join(z.to_string()).join(x.to_string()).join(format!("{y}.{ext}"));
                remove_owned_file(&tile, &mut report);
                touched_dirs.insert((z, x));
            }
        }
        if self.geojson && !next.writes_geojson {
            remove_owned_file(&out_root.join(GEOJSON_FILE), &mut report);
        }
        if self.index_html && !next.writes_index_html {
            remove_owned_file(&out_root.join(INDEX_HTML_FILE), &mut report);
        }
        prune_empty_tile_dirs(out_root, &touched_dirs);
        report
    }
}

fn remove_owned_file(path: &Path, report: &mut PurgeReport) {
    // `symlink_metadata` so a directory squatting on a tile name is never descended into.
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => report.failed_files += 1,
        Ok(_) => match fs::remove_file(path) {
            Ok(()) => report.removed_files += 1,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => report.failed_files += 1,
        },
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => report.failed_files += 1,
    }
}

/// Drop `z/x` and then `z` directories the purge emptied; non-empty directories stay.
fn prune_empty_tile_dirs(out_root: &Path, touched: &HashSet<(u32, u32)>) {
    let mut zooms: HashSet<u32> = HashSet::new();
    for &(z, x) in touched {
        remove_dir_if_empty(&out_root.join(z.to_string()).join(x.to_string()));
        zooms.insert(z);
    }
    for z in zooms {
        remove_dir_if_empty(&out_root.join(z.to_string()));
    }
}

/// `true` when `dir` was empty and is gone; a writer racing to repopulate it keeps it in place.
fn remove_dir_if_empty(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut it| it.next().is_none()) && fs::remove_dir(dir).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cadpeek_stale_purge_{name}_{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).expect("reset scratch dir");
        }
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn put(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, body).expect("write");
    }

    fn manifest(root: &Path, json: &str) {
        fs::write(root.join("tilemap.json"), json).expect("write manifest");
    }

    #[test]
    fn purges_only_listed_tiles_not_regenerated() {
        let root = scratch("listed");
        put(&root, "1/0/0.png", "old");
        put(&root, "1/0/1.png", "old");
        put(&root, "2/3/3.png", "old");
        put(&root, "1/0/9.png", "user file not in manifest");
        put(&root, "notes.txt", "user");
        manifest(
            &root,
            r#"{"format":"png","index_html_path":"index.html","tiles_index":[
                {"z":1,"x":0,"y":0},{"z":1,"x":0,"y":1},{"z":2,"x":3,"y":3}]}"#,
        );
        let prior = PriorExport::read(&root);
        let kept: HashSet<_> = [(1, 0, 0)].into_iter().collect();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        let report = prior.purge_superseded(&root, &next);
        assert_eq!(report, PurgeReport { removed_files: 2, failed_files: 0 });
        assert!(root.join("1/0/0.png").exists());
        assert!(!root.join("1/0/1.png").exists());
        assert!(!root.join("2").exists(), "emptied zoom dir is pruned");
        assert!(root.join("1/0/9.png").exists(), "unlisted file survives");
        assert!(root.join("notes.txt").exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn format_change_purges_old_extension_and_viewer_artifacts() {
        let root = scratch("fmt");
        put(&root, "0/0/0.png", "old");
        put(&root, "index.html", "old viewer");
        manifest(&root, r#"{"format":"png","index_html_path":"index.html","tiles_index":[{"z":0,"x":0,"y":0}]}"#);
        let prior = PriorExport::read(&root);
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: None, writes_geojson: true, writes_index_html: false };
        assert_eq!(prior.purge_superseded(&root, &next).removed_files, 2);
        assert!(!root.join("0").exists());
        assert!(!root.join("index.html").exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn missing_or_foreign_manifest_purges_nothing() {
        let root = scratch("foreign");
        put(&root, "0/0/0.png", "keep");
        put(&root, "features.geojson", "keep");
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        manifest(&root, "not json");
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        // Path-like or out-of-range entries are never turned into a filesystem path.
        manifest(
            &root,
            r#"{"format":"../png","geojson_path":"../features.geojson","tiles_index":[{"z":0,"x":0,"y":0}]}"#,
        );
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        manifest(&root, r#"{"format":"png","tiles_index":[{"z":99,"x":0,"y":0},{"z":-1,"x":0,"y":0}]}"#);
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        assert!(root.join("0/0/0.png").exists());
        assert!(root.join("features.geojson").exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }
}
