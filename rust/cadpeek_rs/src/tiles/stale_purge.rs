//! Purge the tile-pyramid outputs a previous export left in the same directory (#1293).
//!
//! `render --tiles` writes into a caller-chosen directory that may already hold an earlier
//! export. Coordinates the new run culls as empty are never written, so without a purge the
//! viewer's `{z}/{x}/{y}` template would keep loading the previous drawing's pixels there.
//! Only files the previous `tilemap.json` itself lists are removed: tiles rebuilt from its
//! numeric `tiles_index` z/x/y plus its `format`, and the fixed `features.geojson` /
//! `index.html` names. Nothing is deleted recursively and no other file is touched.
//! The manifest is read only when it is a regular file and through a byte cap, so a FIFO or an
//! oversized file at that name can neither block the export nor exhaust memory. Its tile list is
//! kept only up to `MAX_TILES_HARD_CAP` in-range entries while it streams in, so a forged list
//! can never turn into millions of allocations or `remove_file` calls.
//! Something at the manifest name that cannot be used (not a regular file, unreadable, or not a
//! tile manifest this reader understands) purges nothing but is reported as degraded, so a
//! directory whose earlier outputs could not be identified is never reported as clean.
//! The caller purges only after the new `tilemap.json` is published (#1293), so a failed export
//! leaves the previous manifest and everything it lists in place for the next run to purge.

use super::{MAX_EXPORT_ZOOM, MAX_TILES_HARD_CAP};
use serde::de::{Deserializer, SeqAccess, Visitor};
use serde::Deserialize;
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{BufReader, ErrorKind, Read};
use std::path::Path;

const GEOJSON_FILE: &str = "features.geojson";
const INDEX_HTML_FILE: &str = "index.html";
const MANIFEST_FILE: &str = "tilemap.json";
/// Byte cap for the previous manifest. A tile export lists at most `MAX_TILES_HARD_CAP` (4096)
/// tiles with up to 12 labels each, far below this; a larger file is never read to its end.
const MAX_PRIOR_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
struct PriorTileEntry {
    z: u32,
    x: u32,
    y: u32,
}

/// `tiles_index` as it streams in: entries deeper than `MAX_EXPORT_ZOOM` are dropped one by one
/// (an export never writes them), and only the first `MAX_TILES_HARD_CAP` in-range entries are
/// kept. A real export lists at most that many tiles, so anything beyond is only counted.
#[derive(Default)]
struct PriorTiles {
    kept: Vec<(u32, u32, u32)>,
    over_cap: usize,
}

struct PriorTilesVisitor;

impl<'de> Visitor<'de> for PriorTilesVisitor {
    type Value = PriorTiles;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list of tile coordinates")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PriorTiles, A::Error> {
        let mut tiles = PriorTiles::default();
        while let Some(t) = seq.next_element::<PriorTileEntry>()? {
            if t.z > MAX_EXPORT_ZOOM {
                continue;
            }
            if tiles.kept.len() < MAX_TILES_HARD_CAP {
                tiles.kept.push((t.z, t.x, t.y));
            } else {
                tiles.over_cap = tiles.over_cap.saturating_add(1);
            }
        }
        Ok(tiles)
    }
}

impl<'de> Deserialize<'de> for PriorTiles {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(PriorTilesVisitor)
    }
}

#[derive(Deserialize, Default)]
struct PriorManifest {
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    tiles_index: PriorTiles,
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
    /// The manifest exceeded `MAX_PRIOR_MANIFEST_BYTES`, so what it lists is unknown.
    manifest_too_large: bool,
    /// Something exists at the manifest name but could not be read as a tile manifest.
    manifest_unreadable: bool,
    /// In-range tiles listed past `MAX_TILES_HARD_CAP`; they were neither kept nor purged.
    tiles_over_cap: usize,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct PurgeReport {
    pub removed_files: usize,
    pub failed_files: usize,
    /// The previous manifest was too large to read; its outputs were left in place.
    pub manifest_too_large: bool,
    /// A file at the manifest name could not be read as a tile manifest; nothing was purged.
    pub manifest_unreadable: bool,
    /// Output root was missing, non-directory, or a symlink during purge.
    pub out_root_unsafe: bool,
    /// The previous manifest listed more tiles than an export can write; the excess was left in place.
    pub tiles_over_cap: usize,
}

impl PurgeReport {
    /// Degradation reasons, one per cause, when stale outputs may still be served.
    pub(super) fn degraded_reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.out_root_unsafe {
            reasons.push("stale_tile_outputs_not_purged(out_root_unsafe)".to_string());
        }
        if self.failed_files > 0 {
            reasons.push(format!("stale_tile_outputs_not_purged({})", self.failed_files));
        }
        if self.manifest_too_large {
            reasons.push(format!(
                "stale_tile_outputs_not_purged(manifest_over_{MAX_PRIOR_MANIFEST_BYTES}_bytes)"
            ));
        }
        if self.manifest_unreadable {
            reasons.push("stale_tile_outputs_not_purged(manifest_unreadable)".to_string());
        }
        if self.tiles_over_cap > 0 {
            reasons.push(format!("stale_tile_outputs_not_purged(manifest_tiles_over_{MAX_TILES_HARD_CAP})"));
        }
        reasons
    }
}

enum ManifestRead {
    Parsed(PriorManifest),
    /// Nothing exists at the manifest name: a fresh directory, nothing to purge or report.
    Missing,
    TooLarge,
    /// Something exists at the name but is not a readable tile manifest.
    Unusable,
}

/// Stream-parse the manifest through a byte cap. Only a regular file is opened (checked without
/// following links, then again on the open handle), so a FIFO or device at the name is never read.
fn read_prior_manifest(path: &Path, max_bytes: u64) -> ManifestRead {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return ManifestRead::Missing,
        _ => return ManifestRead::Unusable,
    }
    let Ok(file) = File::open(path) else {
        return ManifestRead::Unusable;
    };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return ManifestRead::Unusable;
    }
    let mut capped = BufReader::new(file.take(max_bytes.saturating_add(1)));
    // `from_reader` consumes up to EOF to reject trailing data, and labels are skipped without
    // being buffered, so memory stays bounded by the tile list. An exhausted cap means the file
    // holds more than `max_bytes`, whether the capped prefix parsed or not.
    let parsed = serde_json::from_reader::<_, PriorManifest>(&mut capped);
    match parsed {
        _ if capped.get_ref().limit() == 0 => ManifestRead::TooLarge,
        Ok(manifest) => ManifestRead::Parsed(manifest),
        Err(_) => ManifestRead::Unusable,
    }
}

impl PriorExport {
    /// Read the previous manifest. A missing one lists nothing and is not reported. One that is
    /// non-regular, unreadable, unparsable or over the byte cap also purges nothing, but is
    /// reported as degraded because outputs it may list could still be served.
    pub(super) fn read(out_root: &Path) -> Self {
        match check_real_dir(out_root) {
            DirState::Missing => return Self::default(),
            DirState::Real => {}
            DirState::Unsafe => {
                return Self { manifest_unreadable: true, ..Self::default() };
            }
        }
        let path = out_root.join(MANIFEST_FILE);
        let manifest = match read_prior_manifest(&path, MAX_PRIOR_MANIFEST_BYTES) {
            ManifestRead::Parsed(manifest) => manifest,
            ManifestRead::Missing => return Self::default(),
            ManifestRead::TooLarge => return Self { manifest_too_large: true, ..Self::default() },
            ManifestRead::Unusable => return Self { manifest_unreadable: true, ..Self::default() },
        };
        let tile_ext = match manifest.format.as_deref() {
            Some("png") => Some("png"),
            Some("jpg") => Some("jpg"),
            _ => None,
        };
        // Without a raster format nothing in the list names a file, so it is neither purged nor
        // reported as left behind.
        let (tiles, tiles_over_cap) = match tile_ext {
            Some(_) => (manifest.tiles_index.kept, manifest.tiles_index.over_cap),
            None => (Vec::new(), 0),
        };
        Self {
            tiles,
            tile_ext,
            geojson: manifest.geojson_path.as_deref() == Some(GEOJSON_FILE),
            index_html: manifest.index_html_path.as_deref() == Some(INDEX_HTML_FILE),
            manifest_too_large: false,
            manifest_unreadable: false,
            tiles_over_cap,
        }
    }

    fn superseded_tiles(&self, next: &NewExport<'_>) -> HashSet<(u32, u32, u32)> {
        let Some(ext) = self.tile_ext else {
            return HashSet::new();
        };
        let same_ext = next.tile_ext == Some(ext);
        self.tiles
            .iter()
            .copied()
            .filter(|t| !(same_ext && next.tiles.contains(t)))
            .collect()
    }

    /// Remove every previously listed output the new export does not rewrite.
    pub(super) fn purge_superseded(&self, out_root: &Path, next: &NewExport<'_>) -> PurgeReport {
        let mut report = PurgeReport {
            manifest_too_large: self.manifest_too_large,
            manifest_unreadable: self.manifest_unreadable,
            tiles_over_cap: self.tiles_over_cap,
            ..PurgeReport::default()
        };
        let superseded = self.superseded_tiles(next);
        if !is_real_dir(out_root) {
            report.out_root_unsafe = true;
            report.failed_files = superseded.len()
                + usize::from(self.geojson && !next.writes_geojson)
                + usize::from(self.index_html && !next.writes_index_html);
            return report;
        }
        let mut touched_dirs: HashSet<(u32, u32)> = HashSet::new();
        if let Some(ext) = self.tile_ext {
            for (z, x, y) in superseded {
                let z_dir = out_root.join(z.to_string());
                let x_dir = z_dir.join(x.to_string());
                match (check_real_dir(&z_dir), check_real_dir(&x_dir)) {
                    (DirState::Missing, _) | (DirState::Real, DirState::Missing) => continue,
                    (DirState::Real, DirState::Real) => {
                        let tile = x_dir.join(format!("{y}.{ext}"));
                        remove_owned_file(&tile, &mut report);
                        touched_dirs.insert((z, x));
                    }
                    _ => {
                        report.failed_files += 1;
                    }
                }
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

enum DirState {
    Real,
    Missing,
    Unsafe,
}

/// Strip trailing slashes and `.` segments so `lstat` always inspects the link entry itself
/// on Linux (where `/link/` and `/link/.` resolve through the symlink instead of returning it).
fn normalize_lexical(path: &Path) -> std::path::PathBuf {
    let normalized: std::path::PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        std::path::PathBuf::from(".")
    } else {
        normalized
    }
}

fn check_real_dir(path: &Path) -> DirState {
    let normalized = normalize_lexical(path);
    match fs::symlink_metadata(&normalized) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => DirState::Real,
        Ok(_) => DirState::Unsafe,
        Err(e) if e.kind() == ErrorKind::NotFound => DirState::Missing,
        Err(_) => DirState::Unsafe,
    }
}

fn is_real_dir(path: &Path) -> bool {
    matches!(check_real_dir(path), DirState::Real)
}

/// Unified directory contract shared by `PriorExport::read`, `purge_superseded`, and atomic
/// `tilemap.json` publication: rejects missing, non-directory, and symlinked export roots.
pub(super) fn require_real_dir(out_root: &Path) -> Result<(), crate::CadError> {
    match check_real_dir(out_root) {
        DirState::Real => Ok(()),
        DirState::Missing => Err(crate::CadError::runtime(format!(
            "tile output directory missing: {}",
            out_root.display()
        ))),
        DirState::Unsafe => Err(crate::CadError::runtime(format!(
            "tile output directory must be a real directory (not a symlink): {}",
            out_root.display()
        ))),
    }
}

fn remove_owned_file(path: &Path, report: &mut PurgeReport) {
    // `symlink_metadata` so neither a directory nor a symlink squatting on an output name is touched.
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() || meta.file_type().is_symlink() => report.failed_files += 1,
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
    if !is_real_dir(out_root) {
        return;
    }
    let mut zooms: HashSet<u32> = HashSet::new();
    for &(z, x) in touched {
        let z_dir = out_root.join(z.to_string());
        if is_real_dir(&z_dir) {
            remove_dir_if_empty(&z_dir.join(x.to_string()));
            zooms.insert(z);
        }
    }
    for z in zooms {
        remove_dir_if_empty(&out_root.join(z.to_string()));
    }
}

/// `true` when `dir` was a real empty directory and is gone; symlinks are never descended into.
fn remove_dir_if_empty(dir: &Path) -> bool {
    is_real_dir(dir)
        && fs::read_dir(dir).is_ok_and(|mut it| it.next().is_none())
        && fs::remove_dir(dir).is_ok()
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
        assert_eq!(report, PurgeReport { removed_files: 2, ..PurgeReport::default() });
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

    fn unreadable() -> PurgeReport {
        PurgeReport { manifest_unreadable: true, ..PurgeReport::default() }
    }

    #[test]
    fn missing_or_foreign_manifest_purges_nothing() {
        let root = scratch("foreign");
        put(&root, "0/0/0.png", "keep");
        put(&root, "features.geojson", "keep");
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        // No manifest at all is a fresh directory: nothing purged and nothing to report.
        let fresh = PriorExport::read(&root).purge_superseded(&root, &next);
        assert_eq!(fresh, PurgeReport::default());
        assert!(fresh.degraded_reasons().is_empty());
        // A file that is not JSON purges nothing but is reported, since what it owned is unknown.
        manifest(&root, "not json");
        let garbage = PriorExport::read(&root).purge_superseded(&root, &next);
        assert_eq!(garbage, unreadable());
        assert_eq!(garbage.degraded_reasons(), vec!["stale_tile_outputs_not_purged(manifest_unreadable)".to_string()]);
        // An empty file is present but unparsable, too.
        manifest(&root, "");
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), unreadable());
        // Parsable JSON in a foreign format lists nothing this reader can own: not reported.
        manifest(&root, r#"{"format":"webp","tiles_index":[{"z":0,"x":0,"y":0}]}"#);
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        // Path-like or out-of-range entries are never turned into a filesystem path.
        manifest(
            &root,
            r#"{"format":"../png","geojson_path":"../features.geojson","tiles_index":[{"z":0,"x":0,"y":0}]}"#,
        );
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        // A negative coordinate is not a u32: the whole manifest is unusable, so nothing is purged,
        // and that is reported rather than passed off as a clean re-export.
        manifest(&root, r#"{"format":"png","tiles_index":[{"z":0,"x":0,"y":0},{"z":-1,"x":0,"y":0}]}"#);
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), unreadable());
        // One past u32::MAX is equally out of type.
        manifest(&root, r#"{"format":"png","tiles_index":[{"z":0,"x":4294967296,"y":0}]}"#);
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), unreadable());
        // u32::MAX itself is in type; at z=0 it names a path no export writes, which is absent.
        manifest(&root, r#"{"format":"png","tiles_index":[{"z":0,"x":4294967295,"y":0}]}"#);
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), PurgeReport::default());
        assert!(root.join("0/0/0.png").exists());
        assert!(root.join("features.geojson").exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn out_of_range_zoom_is_dropped_per_entry() {
        let root = scratch("zoom_filter");
        put(&root, "0/0/0.png", "old");
        put(&root, "22/0/0.png", "old");
        put(&root, "23/0/0.png", "not an export output");
        put(&root, "99/0/0.png", "not an export output");
        manifest(
            &root,
            r#"{"format":"png","tiles_index":[
                {"z":99,"x":0,"y":0},{"z":0,"x":0,"y":0},{"z":23,"x":0,"y":0},{"z":22,"x":0,"y":0}]}"#,
        );
        let prior = PriorExport::read(&root);
        assert_eq!(prior.tiles, vec![(0, 0, 0), (MAX_EXPORT_ZOOM, 0, 0)], "only the deep entries are dropped");
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        let report = prior.purge_superseded(&root, &next);
        assert_eq!(report, PurgeReport { removed_files: 2, ..PurgeReport::default() });
        assert!(report.degraded_reasons().is_empty());
        assert!(!root.join("0").exists());
        assert!(!root.join("22").exists());
        assert!(root.join("23/0/0.png").exists());
        assert!(root.join("99/0/0.png").exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    fn tile_list(n: usize, z: u32) -> String {
        (0..n).map(|i| format!(r#"{{"z":{z},"x":0,"y":{i}}}"#)).collect::<Vec<_>>().join(",")
    }

    #[test]
    fn tile_list_is_capped_while_it_streams_in() {
        let root = scratch("tile_cap");
        // Exactly at the cap: everything is kept and nothing is reported.
        manifest(&root, &format!(r#"{{"format":"png","tiles_index":[{}]}}"#, tile_list(MAX_TILES_HARD_CAP, 5)));
        let at_cap = PriorExport::read(&root);
        assert_eq!((at_cap.tiles.len(), at_cap.tiles_over_cap), (MAX_TILES_HARD_CAP, 0));
        // Out-of-range entries do not use up the cap, and one entry past it is counted, not kept.
        manifest(
            &root,
            &format!(
                r#"{{"format":"png","tiles_index":[{},{}]}}"#,
                tile_list(3, 30),
                tile_list(MAX_TILES_HARD_CAP + 1, 5)
            ),
        );
        let over = PriorExport::read(&root);
        assert_eq!((over.tiles.len(), over.tiles_over_cap), (MAX_TILES_HARD_CAP, 1));
        assert_eq!(over.tiles.last(), Some(&(5, 0, MAX_TILES_HARD_CAP as u32 - 1)));
        put(&root, "5/0/0.png", "old");
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        let report = over.purge_superseded(&root, &next);
        assert_eq!(report, PurgeReport { removed_files: 1, tiles_over_cap: 1, ..PurgeReport::default() });
        assert_eq!(
            report.degraded_reasons(),
            vec![format!("stale_tile_outputs_not_purged(manifest_tiles_over_{MAX_TILES_HARD_CAP})")]
        );
        // Without a raster format the list names no file: nothing kept, nothing reported.
        manifest(&root, &format!(r#"{{"format":"geojson","tiles_index":[{}]}}"#, tile_list(MAX_TILES_HARD_CAP + 1, 5)));
        let no_raster = PriorExport::read(&root);
        assert_eq!((no_raster.tiles.len(), no_raster.tiles_over_cap), (0, 0));
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn manifest_read_is_capped_at_the_byte_limit() {
        let root = scratch("cap");
        let path = root.join(MANIFEST_FILE);
        let body = r#"{"format":"png","tiles_index":[{"z":0,"x":0,"y":0}]}"#;
        let len = body.len() as u64;
        fs::write(&path, body).expect("write manifest");
        assert!(matches!(read_prior_manifest(&path, len), ManifestRead::Parsed(m) if m.tiles_index.kept.len() == 1));
        assert!(matches!(read_prior_manifest(&path, len - 1), ManifestRead::TooLarge));
        // Valid JSON followed by padding past the cap is still too large, not silently parsed.
        fs::write(&path, format!("{body}{}", " ".repeat(64))).expect("write padded manifest");
        assert!(matches!(read_prior_manifest(&path, len + 63), ManifestRead::TooLarge));
        assert!(matches!(read_prior_manifest(&path, len + 64), ManifestRead::Parsed(_)));
        // A truncated prefix that fails to parse is still reported as too large.
        assert!(matches!(read_prior_manifest(&path, len / 2), ManifestRead::TooLarge));
        // Garbage within the cap is merely unusable.
        fs::write(&path, "not json").expect("write garbage");
        assert!(matches!(read_prior_manifest(&path, 1024), ManifestRead::Unusable));
        fs::remove_file(&path).expect("remove manifest");
        assert!(matches!(read_prior_manifest(&path, 1024), ManifestRead::Missing));
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn labels_are_skipped_without_counting_against_the_tile_list() {
        let root = scratch("labels");
        let path = root.join(MANIFEST_FILE);
        let label = "L".repeat(4096);
        let body = format!(
            r#"{{"format":"jpg","tiles_index":[{{"z":3,"x":1,"y":2,"path":"3/1/2.jpg","label_count":1,"labels":["{label}"]}}]}}"#
        );
        fs::write(&path, &body).expect("write manifest");
        let ManifestRead::Parsed(m) = read_prior_manifest(&path, body.len() as u64) else {
            panic!("manifest with long labels must parse within its own size");
        };
        assert_eq!(m.tiles_index.kept, vec![(3, 1, 2)]);
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn oversized_manifest_purges_nothing_and_reports_degraded() {
        let root = scratch("oversized");
        put(&root, "0/0/0.png", "old");
        let prior = PriorExport { manifest_too_large: true, ..PriorExport::default() };
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        let report = prior.purge_superseded(&root, &next);
        assert_eq!(report, PurgeReport { manifest_too_large: true, ..PurgeReport::default() });
        let reasons = report.degraded_reasons();
        assert_eq!(reasons.len(), 1, "an unread manifest is one degradation: {reasons:?}");
        assert!(reasons[0].starts_with("stale_tile_outputs_not_purged("), "{reasons:?}");
        assert!(root.join("0/0/0.png").exists());
        assert!(PurgeReport::default().degraded_reasons().is_empty());
        let failed = PurgeReport { removed_files: 1, failed_files: 2, ..PurgeReport::default() };
        assert_eq!(failed.degraded_reasons(), vec!["stale_tile_outputs_not_purged(2)".to_string()]);
        // Independent causes are each reported rather than one hiding the other.
        let both = PurgeReport { failed_files: 1, tiles_over_cap: 7, ..PurgeReport::default() };
        assert_eq!(both.degraded_reasons().len(), 2);
        let unread = PurgeReport { manifest_unreadable: true, ..PurgeReport::default() };
        assert_eq!(unread.degraded_reasons(), vec!["stale_tile_outputs_not_purged(manifest_unreadable)".to_string()]);
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn non_regular_manifest_is_never_opened() {
        let root = scratch("nonregular");
        put(&root, "0/0/0.png", "keep");
        let kept: HashSet<_> = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: true };
        // A directory squatting on the manifest name: never read, reported as unreadable.
        fs::create_dir(root.join(MANIFEST_FILE)).expect("mkdir manifest");
        assert!(matches!(read_prior_manifest(&root.join(MANIFEST_FILE), 1024), ManifestRead::Unusable));
        assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), unreadable());
        fs::remove_dir(root.join(MANIFEST_FILE)).expect("rmdir manifest");
        #[cfg(unix)]
        {
            // A symlink to a real manifest elsewhere is not this export's own file.
            let elsewhere = root.join("elsewhere.json");
            fs::write(&elsewhere, r#"{"format":"png","tiles_index":[{"z":0,"x":0,"y":0}]}"#).expect("write");
            std::os::unix::fs::symlink(&elsewhere, root.join(MANIFEST_FILE)).expect("symlink");
            assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), unreadable());
            fs::remove_file(root.join(MANIFEST_FILE)).expect("unlink symlink");
            // A FIFO would block `open` forever if it were ever opened for reading.
            let made = std::process::Command::new("mkfifo")
                .arg(root.join(MANIFEST_FILE))
                .status()
                .is_ok_and(|s| s.success());
            if made {
                assert!(matches!(read_prior_manifest(&root.join(MANIFEST_FILE), 1024), ManifestRead::Unusable));
                assert_eq!(PriorExport::read(&root).purge_superseded(&root, &next), unreadable());
            }
        }
        assert!(root.join("0/0/0.png").exists());
        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_parent_dirs_and_symlinked_outputs() {
        let root = scratch("symlink_parents");
        let outside = scratch("symlink_outside");
        put(&outside, "0/0.png", "keep");
        let out_root = root.join("out");
        fs::create_dir_all(&out_root).expect("mkdir out");
        std::os::unix::fs::symlink(&outside, out_root.join("1")).expect("symlink z dir");
        put(&out_root, "2/0/0.png", "old");
        let link_tile = out_root.join("3/0/0.png");
        fs::create_dir_all(link_tile.parent().unwrap()).expect("mkdir 3/0");
        std::os::unix::fs::symlink(outside.join("0/0.png"), &link_tile).expect("symlink leaf");

        let prior = PriorExport {
            tiles: vec![(1, 0, 0), (2, 0, 0), (3, 0, 0)],
            tile_ext: Some("png"),
            ..PriorExport::default()
        };
        let kept = HashSet::new();
        let next = NewExport { tiles: &kept, tile_ext: Some("png"), writes_geojson: false, writes_index_html: false };
        let report = prior.purge_superseded(&out_root, &next);
        assert_eq!((report.removed_files, report.failed_files), (1, 2), "{report:?}");
        assert!(outside.join("0/0.png").exists(), "target outside out_root must survive");
        assert!(!out_root.join("2/0/0.png").exists());
        assert!(out_root.join("1").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(link_tile.symlink_metadata().unwrap().file_type().is_symlink());
        let linked_root = root.join("linked_out");
        std::os::unix::fs::symlink(&out_root, &linked_root).expect("symlink out_root");
        assert!(PriorExport::read(&linked_root).manifest_unreadable, "symlinked out_root must report unreadable");
        assert!(require_real_dir(&linked_root).is_err(), "symlinked out_root must fail dir contract");
        // Trailing `/` and `/.` must preserve symlink identity instead of resolving via POSIX lstat.
        let with_slash = PathBuf::from(format!("{}/", linked_root.display()));
        let with_dot = linked_root.join(".");
        for variant in [&linked_root, &with_slash, &with_dot] {
            assert!(matches!(check_real_dir(variant), DirState::Unsafe), "variant={}", variant.display());
            assert!(require_real_dir(variant).is_err(), "variant={}", variant.display());
        }
        let unsafe_report = prior.purge_superseded(&linked_root, &next);
        assert!(unsafe_report.out_root_unsafe);
        assert_eq!(unsafe_report.failed_files, 3, "must count every superseded output, not cap at 1");
        assert!(unsafe_report.degraded_reasons().contains(&"stale_tile_outputs_not_purged(out_root_unsafe)".to_string()));
        // Duplicate manifest coordinates map to one file on disk, so failed_files must deduplicate.
        let dup_prior = PriorExport {
            tiles: vec![(1, 0, 0), (1, 0, 0)],
            tile_ext: Some("png"),
            ..PriorExport::default()
        };
        assert_eq!(dup_prior.purge_superseded(&linked_root, &next).failed_files, 1);
        fs::remove_dir_all(&root).expect("cleanup");
        fs::remove_dir_all(&outside).expect("cleanup");
    }
}
