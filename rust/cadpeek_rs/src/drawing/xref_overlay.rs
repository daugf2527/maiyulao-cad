//! Non-destructive XREF Overlay drawing builder (`annotate --overlay`, Issue #302 / #270).
//!
//! Creates a clean, minimal `.dwg` / `.dxf` overlay document that attaches the original
//! drawing strictly as an **XREF Overlay** (`is_xref = true`, `is_xref_overlay = true`) at
//! `(0, 0, 0)` with unit scale and zero rotation in `*Model_Space`, leaving the source file
//! byte-for-byte untouched and avoiding circular nesting on downstream references.

use acadrust::entities::Insert;
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, DxfVersion, Handle, Vector2, Vector3};
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Fallback XREF block name when the source filename yields no valid CAD symbol name.
const DEFAULT_XREF_BLOCK_NAME: &str = "XREF_BASE";

/// Metadata returned alongside a newly constructed XREF Overlay document.
#[derive(Debug, Clone)]
pub struct XrefOverlayBundle {
    pub doc: CadDocument,
    pub xref_block_name: String,
    pub xref_base_path: String,
    pub insert_handle: Handle,
}

fn is_windows_drive_prefix(raw: &str) -> Option<(char, &str)> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &raw[2..];
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            return Some((bytes[0].to_ascii_uppercase() as char, rest));
        }
    }
    None
}

fn normalize_slash_segments(raw: &str) -> Vec<&str> {
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = stack.last().copied() {
                if last != ".." {
                    stack.pop();
                    continue;
                }
            }
            stack.push("..");
        } else {
            stack.push(seg);
        }
    }
    stack
}

fn compute_windows_style_relative(overlay_dir: &str, base_source: &str) -> Option<String> {
    let (d_from, r_from) = is_windows_drive_prefix(overlay_dir)?;
    let (d_to, r_to) = is_windows_drive_prefix(base_source)?;
    if d_from != d_to {
        let cleaned = normalize_slash_segments(r_to).join("/");
        return Some(format!("{d_to}:/{cleaned}"));
    }
    let from_segs = normalize_slash_segments(r_from);
    let to_segs = normalize_slash_segments(r_to);
    let common = from_segs
        .iter()
        .zip(&to_segs)
        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
        .count();
    let mut rel: Vec<&str> = Vec::new();
    for _ in common..from_segs.len() {
        rel.push("..");
    }
    rel.extend_from_slice(&to_segs[common..]);
    if rel.is_empty() {
        to_segs.last().map(|s| (*s).to_string())
    } else {
        Some(rel.join("/"))
    }
}

fn resolve_best_effort_absolute(path: &Path) -> PathBuf {
    let anchored = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    };
    if let Ok(canon) = fs::canonicalize(&anchored) {
        return canon;
    }
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = anchored.as_path();
    while let Some(name) = cur.file_name() {
        let Some(parent) = cur.parent() else {
            break;
        };
        tail.push(name.to_os_string());
        if !parent.as_os_str().is_empty() {
            if let Ok(mut canon_parent) = fs::canonicalize(parent) {
                for seg in tail.into_iter().rev() {
                    canon_parent.push(seg);
                }
                return lexical_normalize(&canon_parent);
            }
        }
        cur = parent;
    }
    lexical_normalize(&anchored)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;
    let mut is_abs = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                is_abs = true;
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else if !is_abs {
                    out.push("..");
                }
            }
            Component::Normal(s) => {
                out.push(s);
                normal_depth += 1;
            }
        }
    }
    out
}

fn lexical_relative_path(from_dir: &Path, to_file: &Path) -> Option<PathBuf> {
    let from_comps: Vec<Component<'_>> = from_dir.components().collect();
    let to_comps: Vec<Component<'_>> = to_file.components().collect();

    if from_comps.first() != to_comps.first() {
        let from_rooted = matches!(
            from_comps.first(),
            Some(Component::Prefix(_) | Component::RootDir)
        );
        let to_rooted = matches!(
            to_comps.first(),
            Some(Component::Prefix(_) | Component::RootDir)
        );
        if from_rooted || to_rooted {
            return None;
        }
    }

    let common = from_comps
        .iter()
        .zip(&to_comps)
        .take_while(|(a, b)| a == b)
        .count();

    let mut rel = PathBuf::new();
    for comp in &from_comps[common..] {
        match comp {
            Component::Normal(_) => rel.push(".."),
            Component::ParentDir => return None,
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    for comp in &to_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        to_file.file_name().map(PathBuf::from)
    } else {
        Some(rel)
    }
}

fn path_to_forward_slash_string(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut has_root = false;
    let mut prefix_str: Option<String> = None;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                prefix_str = Some(p.as_os_str().to_string_lossy().replace('\\', "/"));
            }
            Component::RootDir => has_root = true,
            Component::CurDir => {}
            Component::ParentDir => parts.push("..".to_string()),
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
        }
    }
    let joined = parts.join("/");
    match (prefix_str, has_root) {
        (Some(pref), true) => format!("{pref}/{joined}"),
        (Some(pref), false) => format!("{pref}{joined}"),
        (None, true) => format!("/{joined}"),
        (None, false) => joined,
    }
}

/// Compute a portable relative XREF path from `overlay_out_path`'s directory to `base_source_path`.
///
/// Falls back to a canonicalized/normalized path when the two paths do not share a common root
/// (for example across different Windows drive letters).
pub fn compute_relative_xref_path(overlay_out_path: &Path, base_source_path: &Path) -> String {
    let raw_out = overlay_out_path.to_string_lossy();
    let raw_base = base_source_path.to_string_lossy();
    if is_windows_drive_prefix(&raw_out).is_some() || is_windows_drive_prefix(&raw_base).is_some() {
        let out_dir_str = match raw_out.rfind(['/', '\\']) {
            Some(idx) => &raw_out[..idx],
            None => raw_out.as_ref(),
        };
        if let Some(win_rel) = compute_windows_style_relative(out_dir_str, &raw_base) {
            return win_rel;
        }
    }

    let overlay_dir = overlay_out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let abs_overlay_dir = resolve_best_effort_absolute(overlay_dir);
    let abs_base = resolve_best_effort_absolute(base_source_path);

    if let Some(rel) = lexical_relative_path(&abs_overlay_dir, &abs_base) {
        let rendered = path_to_forward_slash_string(&rel);
        if !rendered.is_empty() {
            return rendered;
        }
    }
    path_to_forward_slash_string(&abs_base)
}

/// Sanitize a candidate block name so it complies with CAD symbol-table naming constraints.
///
/// Uses the same extended-name character set and UTF-16 length limit that `audit --spec`
/// enforces, so an overlay built from any source filename (e.g. `A,B plan.dwg`) never
/// fails its own spec audit with a `symbol_name_*` finding.
pub(crate) fn sanitize_xref_block_name(candidate: Option<&str>, source_path: &Path) -> String {
    let raw = candidate
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            source_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_XREF_BLOCK_NAME.to_string());

    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if crate::writeback::spec_audit::is_illegal_symbol_char(ch) {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_start_matches('*').trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("Model_Space")
        || trimmed.eq_ignore_ascii_case("Paper_Space")
    {
        return DEFAULT_XREF_BLOCK_NAME.to_string();
    }

    let mut bounded = String::new();
    let mut utf16_len = 0usize;
    for ch in trimmed.chars() {
        let w = ch.len_utf16();
        if utf16_len + w > crate::writeback::spec_audit::SYMBOL_LEN_EXTNAMES {
            break;
        }
        bounded.push(ch);
        utf16_len += w;
    }
    if bounded.trim().is_empty() {
        DEFAULT_XREF_BLOCK_NAME.to_string()
    } else {
        bounded
    }
}

fn select_overlay_version(source_version: DxfVersion) -> DxfVersion {
    if source_version >= DxfVersion::AC1021 && source_version != DxfVersion::Unknown {
        source_version
    } else {
        DxfVersion::AC1032
    }
}

fn finite_vec3(v: Vector3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

fn finite_vec2(v: Vector2) -> bool {
    v.x.is_finite() && v.y.is_finite()
}

fn copy_source_header_metadata(target: &mut CadDocument, source_doc: &CadDocument) {
    target.header.insertion_units = source_doc.header.insertion_units;
    target.header.measurement = source_doc.header.measurement;

    let emin = source_doc.header.model_space_extents_min;
    let emax = source_doc.header.model_space_extents_max;
    if finite_vec3(emin) && finite_vec3(emax) && emin.x <= emax.x && emin.y <= emax.y {
        target.header.model_space_extents_min = emin;
        target.header.model_space_extents_max = emax;
    }

    let lmin = source_doc.header.model_space_limits_min;
    let lmax = source_doc.header.model_space_limits_max;
    if finite_vec2(lmin) && finite_vec2(lmax) && lmin.x <= lmax.x && lmin.y <= lmax.y {
        target.header.model_space_limits_min = lmin;
        target.header.model_space_limits_max = lmax;
    }
}

/// Build a clean XREF Overlay `CadDocument` along with its resolved block name, relative XREF
/// path, and ModelSpace `Insert` handle.
pub fn build_xref_overlay_bundle(
    source_doc: &CadDocument,
    source_path: &Path,
    overlay_out_path: &Path,
    base_block_name: Option<&str>,
) -> Result<XrefOverlayBundle, String> {
    let version = select_overlay_version(source_doc.version);
    let mut doc = CadDocument::with_version(version);
    copy_source_header_metadata(&mut doc, source_doc);

    let mut block_name = sanitize_xref_block_name(base_block_name, source_path);
    if doc.block_records.contains(&block_name) {
        block_name = format!("{block_name}_XREF");
    }

    let xref_base_path = compute_relative_xref_path(overlay_out_path, source_path);

    let mut br = BlockRecord::new(block_name.clone());
    br.handle = doc.allocate_handle();
    br.block_entity_handle = doc.allocate_handle();
    br.block_end_handle = doc.allocate_handle();
    // Strictly Overlay (never Attach) so downstream referencing avoids circular XREF nesting.
    br.flags.is_xref = true;
    br.flags.is_xref_overlay = true;
    br.flags.is_xref_unloaded = false;
    br.xref_path = xref_base_path.clone();
    br.base_point = Vector3::ZERO;
    br.units = source_doc.header.insertion_units;
    doc.block_records
        .add(br)
        .map_err(|e| format!("Failed registering XREF overlay BlockRecord '{block_name}': {e}"))?;

    let mut insert = Insert::new(block_name.clone(), Vector3::ZERO);
    insert.common.layer = "0".to_string();
    insert.rotation = 0.0;
    let insert_handle = doc
        .add_entity(crate::expander::insert_entity(insert))
        .map_err(|e| format!("Failed inserting XREF overlay reference '{block_name}': {e}"))?;

    Ok(XrefOverlayBundle {
        doc,
        xref_block_name: block_name,
        xref_base_path,
        insert_handle,
    })
}

/// Build a clean standalone XREF Overlay `CadDocument` pointing to `source_path`.
///
/// The returned document copies essential unit/extents header metadata from `source_doc`,
/// registers an **Overlay** `BlockRecord` (`is_xref = true`, `is_xref_overlay = true`) using a
/// relative XREF path from `overlay_out_path` to `source_path`, and inserts a single
/// `(0, 0, 0)` unit-scale, zero-rotation `Insert` entity into `*Model_Space` on layer `"0"`.
pub fn build_xref_overlay_document(
    source_doc: &CadDocument,
    source_path: &Path,
    overlay_out_path: &Path,
    base_block_name: Option<&str>,
) -> Result<CadDocument, String> {
    build_xref_overlay_bundle(source_doc, source_path, overlay_out_path, base_block_name)
        .map(|bundle| bundle.doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{DwgReader, DwgWriter, DxfReader, DxfWriter, EntityType, Line};

    #[test]
    fn compute_relative_xref_path_handles_same_parent_child_cjk_and_cross_drive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base_same = dir.path().join("base.dwg");
        let out_same = dir.path().join("review_overlay.dwg");
        fs::write(&base_same, b"stub").expect("write stub");
        assert_eq!(compute_relative_xref_path(&out_same, &base_same), "base.dwg");

        // Overlay in child subdir -> ../base.dwg
        let sub_dir = dir.path().join("reviews");
        fs::create_dir_all(&sub_dir).expect("mkdir reviews");
        let out_in_sub = sub_dir.join("overlay.dwg");
        assert_eq!(
            compute_relative_xref_path(&out_in_sub, &base_same),
            "../base.dwg"
        );

        // Base in child subdir -> sub/floor1.dwg
        let base_sub = dir.path().join("base_drawings");
        fs::create_dir_all(&base_sub).expect("mkdir base_drawings");
        let base_in_sub = base_sub.join("建筑一层平面图.dwg");
        fs::write(&base_in_sub, b"stub").expect("write cjk stub");
        assert_eq!(
            compute_relative_xref_path(&out_same, &base_in_sub),
            "base_drawings/建筑一层平面图.dwg"
        );

        // Sibling directories -> ../base_drawings/建筑一层平面图.dwg
        assert_eq!(
            compute_relative_xref_path(&out_in_sub, &base_in_sub),
            "../base_drawings/建筑一层平面图.dwg"
        );

        // Windows same drive vs cross-drive fallback
        assert_eq!(
            compute_relative_xref_path(
                Path::new(r"C:\proj\reviews\out.dwg"),
                Path::new(r"C:\proj\base\plan.dwg"),
            ),
            "../base/plan.dwg"
        );
        assert_eq!(
            compute_relative_xref_path(
                Path::new(r"D:\reviews\out.dwg"),
                Path::new(r"C:\proj\base\plan.dwg"),
            ),
            "C:/proj/base/plan.dwg"
        );
    }

    #[test]
    fn build_xref_overlay_roundtrips_dwg_and_dxf_and_resolves_via_fidelity_ext() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base_path = dir.path().join("底图_arch.dwg");
        let out_dwg = dir.path().join("review_overlay.dwg");
        let out_dxf = dir.path().join("review_overlay.dxf");

        let mut src_doc = CadDocument::with_version(DxfVersion::AC1015);
        src_doc.header.insertion_units = 4; // millimeters
        src_doc.header.measurement = 1; // metric
        src_doc.header.model_space_extents_min = Vector3::new(0.0, 0.0, 0.0);
        src_doc.header.model_space_extents_max = Vector3::new(12_000.0, 8_000.0, 0.0);
        src_doc
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 12_000.0, 8_000.0, 0.0,
            )))
            .expect("add source line");
        DwgWriter::write_to_file(&base_path, &src_doc).expect("write source dwg");

        // 1. DWG overlay roundtrip
        let dwg_bundle =
            build_xref_overlay_bundle(&src_doc, &base_path, &out_dwg, None).expect("build dwg");
        assert_eq!(dwg_bundle.xref_base_path, "底图_arch.dwg");
        assert_eq!(dwg_bundle.xref_block_name, "底图_arch");
        assert_eq!(dwg_bundle.doc.version, DxfVersion::AC1032);
        assert_eq!(dwg_bundle.doc.header.insertion_units, 4);
        DwgWriter::write_to_file(&out_dwg, &dwg_bundle.doc).expect("write overlay dwg");

        let reread_dwg = DwgReader::from_file(&out_dwg)
            .expect("open overlay dwg")
            .read()
            .expect("read overlay dwg");
        let br = reread_dwg
            .block_records
            .get("底图_arch")
            .expect("xref block record in DWG");
        assert!(br.flags.is_xref, "DWG XREF block must set is_xref=true");
        assert!(
            br.flags.is_xref_overlay,
            "DWG XREF block must set is_xref_overlay=true"
        );
        assert!(!br.flags.is_xref_unloaded);
        assert_eq!(br.xref_path, "底图_arch.dwg");
        assert_eq!(reread_dwg.header.insertion_units, 4);

        let ins = reread_dwg
            .entities()
            .find_map(|e| match e {
                EntityType::Insert(i) if i.block_name == "底图_arch" => Some(i),
                _ => None,
            })
            .expect("ModelSpace Insert referencing XREF in DWG");
        assert_eq!(ins.common.layer, "0");
        assert_eq!(ins.insert_point, Vector3::ZERO);
        assert!((ins.x_scale() - 1.0).abs() < 1e-9);
        assert!((ins.y_scale() - 1.0).abs() < 1e-9);
        assert!((ins.z_scale() - 1.0).abs() < 1e-9);
        assert!(ins.rotation.abs() < 1e-9);

        // Closed-loop check: our own fidelity_ext XREF resolver mounts the base drawing back!
        let statuses = crate::fidelity_ext::collect_xref_status_rs(&reread_dwg, &out_dwg);
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].found, "overlay XREF must resolve: {statuses:?}");
        assert!(statuses[0].is_overlay);
        assert_eq!(statuses[0].block_name, "底图_arch");
        let resolved = crate::fidelity_ext::resolve_xrefs_rs(&reread_dwg, &out_dwg, 2);
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].is_overlay);
        assert_eq!(resolved[0].doc.entities().count(), 1);

        // 2. DXF overlay roundtrip
        let dxf_doc =
            build_xref_overlay_document(&src_doc, &base_path, &out_dxf, None).expect("build dxf");
        DxfWriter::new(&dxf_doc)
            .write_to_file(&out_dxf)
            .expect("write overlay dxf");

        let reread_dxf = DxfReader::from_file(&out_dxf)
            .expect("open overlay dxf")
            .read()
            .expect("read overlay dxf");
        let br_dxf = reread_dxf
            .block_records
            .get("底图_arch")
            .expect("xref block record in DXF");
        assert!(br_dxf.flags.is_xref);
        assert!(br_dxf.flags.is_xref_overlay);
        assert_eq!(br_dxf.xref_path, "底图_arch.dwg");
        assert_eq!(reread_dxf.header.insertion_units, 4);
        assert!(reread_dxf.entities().any(|e| matches!(
            e,
            EntityType::Insert(i) if i.block_name == "底图_arch" && i.insert_point == Vector3::ZERO
        )));
        let dxf_statuses = crate::fidelity_ext::collect_xref_status_rs(&reread_dxf, &out_dxf);
        assert_eq!(dxf_statuses.len(), 1);
        assert!(dxf_statuses[0].found);
        assert!(dxf_statuses[0].is_overlay);
    }

    fn symbol_name_findings(doc: &CadDocument) -> Vec<String> {
        crate::writeback::spec_audit::audit_dxf_spec(doc)
            .findings
            .iter()
            .filter(|f| f.code.starts_with("symbol_name_"))
            .map(|f| format!("{}: {}", f.code, f.message))
            .collect()
    }

    #[test]
    fn illegal_char_filename_overlay_passes_spec_audit_symbol_names_1300() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base_path = dir.path().join("Owner's A,B=plan.dwg");
        let mut src_doc = CadDocument::with_version(DxfVersion::AC1015);
        src_doc
            .add_entity(EntityType::Line(Line::from_coords(0.0, 0.0, 0.0, 10.0, 5.0, 0.0)))
            .expect("add source line");
        DwgWriter::write_to_file(&base_path, &src_doc).expect("write source dwg");

        let out_dwg = dir.path().join("overlay.dwg");
        let out_dxf = dir.path().join("overlay.dxf");
        let bundle =
            build_xref_overlay_bundle(&src_doc, &base_path, &out_dwg, None).expect("build overlay");
        // Only the symbol-table name is sanitized; the XREF path keeps the real filename.
        assert_eq!(bundle.xref_block_name, "Owner's A_B_plan");
        assert_eq!(bundle.xref_base_path, "Owner's A,B=plan.dwg");
        assert_eq!(symbol_name_findings(&bundle.doc), Vec::<String>::new());

        DwgWriter::write_to_file(&out_dwg, &bundle.doc).expect("write overlay dwg");
        let reread_dwg = DwgReader::from_file(&out_dwg)
            .expect("open overlay dwg")
            .read()
            .expect("read overlay dwg");
        assert!(reread_dwg.block_records.get("Owner's A_B_plan").is_some());
        assert_eq!(symbol_name_findings(&reread_dwg), Vec::<String>::new());
        let statuses = crate::fidelity_ext::collect_xref_status_rs(&reread_dwg, &out_dwg);
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].found, "overlay XREF must still resolve: {statuses:?}");

        let dxf_doc = build_xref_overlay_document(&src_doc, &base_path, &out_dxf, None)
            .expect("build dxf overlay");
        DxfWriter::new(&dxf_doc).write_to_file(&out_dxf).expect("write overlay dxf");
        let reread_dxf = DxfReader::from_file(&out_dxf)
            .expect("open overlay dxf")
            .read()
            .expect("read overlay dxf");
        assert!(reread_dxf.block_records.get("Owner's A_B_plan").is_some());
        assert_eq!(symbol_name_findings(&reread_dxf), Vec::<String>::new());

        // An explicit --base-block-name candidate goes through the same charset.
        let named =
            build_xref_overlay_bundle(&src_doc, &base_path, &out_dwg, Some("Bob's \"A\""))
                .expect("build named overlay");
        assert_eq!(named.xref_block_name, "Bob's _A_");
        assert_eq!(symbol_name_findings(&named.doc), Vec::<String>::new());
    }

    #[test]
    fn xref_block_names_follow_the_spec_audit_charset_1300() {
        let src = Path::new("plan.dwg");
        for c in crate::writeback::spec_audit::ILLEGAL_SYMBOL_CHARS
            .chars()
            .chain(['\t', '\u{7f}'])
        {
            let got = sanitize_xref_block_name(Some(&format!("A{c}B")), src);
            assert_eq!(got, "A_B", "{c:?}");
            assert!(crate::drawing::valid_name(&got), "{got:?}");
        }
        // Legal extended-name characters stay untouched (no over-sanitizing).
        for name in ["云 墙-1", "$PLAN_01", "#1 (B)", "Café-€", "a.b+c~d"] {
            assert_eq!(sanitize_xref_block_name(Some(name), src), name);
        }
        // Filename fallback, reserved names and empty results.
        assert_eq!(sanitize_xref_block_name(None, Path::new("dir/O'Neil.dxf")), "O'Neil");
        assert_eq!(sanitize_xref_block_name(Some("  "), Path::new("x,y.dwg")), "x_y");
        assert_eq!(sanitize_xref_block_name(Some("*Model_Space"), src), "_Model_Space");
        assert_eq!(sanitize_xref_block_name(Some("Paper_Space"), src), DEFAULT_XREF_BLOCK_NAME);
        assert_eq!(sanitize_xref_block_name(None, Path::new("")), DEFAULT_XREF_BLOCK_NAME);
        // Length is bounded in UTF-16 units at the spec_audit limit.
        let commas = ",".repeat(300);
        assert_eq!(sanitize_xref_block_name(Some(&commas), src), "_".repeat(255));
        let emoji = "😀".repeat(200);
        let got = sanitize_xref_block_name(Some(&emoji), src);
        assert_eq!(got.encode_utf16().count(), 254);
        assert!(crate::drawing::valid_name(&got));
    }
}
