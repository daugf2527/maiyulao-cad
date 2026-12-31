// Build script for `cad-web`: embeds built frontend assets from `MAIYULAO_WEB_DIST`
// or `../../web/dist` (when present) into `$OUT_DIR/embedded_assets.rs` with SHA-256 ETags
// and RFC 1952 GZIP frames for text assets. Falls back to an empty asset slice otherwise.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
        }
    }
    !crc
}

fn gzip_rfc1952(raw: &[u8]) -> Vec<u8> {
    let deflated = miniz_oxide::deflate::compress_to_vec(raw, 9);
    let mut out = Vec::with_capacity(10 + deflated.len() + 8);
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff]);
    out.extend_from_slice(&deflated);
    out.extend_from_slice(&crc32_ieee(raw).to_le_bytes());
    out.extend_from_slice(&((raw.len() as u64) as u32).to_le_bytes());
    out
}

fn sha256_etag(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(raw);
    let mut hex = String::with_capacity(66);
    hex.push('"');
    for b in digest {
        hex.push(HEX[usize::from(b >> 4)] as char);
        hex.push(HEX[usize::from(b & 0x0f)] as char);
    }
    hex.push('"');
    hex
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "json" => "application/json; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn should_gzip_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "js" | "mjs" | "css" | "svg" | "json" | "txt")
}

fn collect_dist_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || name_str.ends_with('~') || name_str.ends_with(".swp") {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_dist_files(root, &path, out);
        } else if ft.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let mut url_path = String::from("/");
                let joined = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                url_path.push_str(&joined);
                out.push((url_path, path));
            }
        }
    }
}

fn resolve_dist_dir(manifest_dir: &Path) -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("MAIYULAO_WEB_DIST") {
        let p = PathBuf::from(env_dir);
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    let workspace_dist = manifest_dir.join("../../web/dist");
    if workspace_dist.join("index.html").is_file() {
        return Some(workspace_dist);
    }
    None
}

const PACK_MAGIC: &[u8; 8] = b"CWPK\x01\x00\x00\x00";

struct PreparedAsset {
    path: String,
    mime: String,
    etag: String,
    is_gzip: bool,
    payload: Vec<u8>,
}

fn read_u32_le(blob: &[u8], pos: &mut usize) -> Result<usize, String> {
    if *pos + 4 > blob.len() {
        return Err("truncated web-ui.pack length prefix".to_string());
    }
    let len = u32::from_le_bytes([blob[*pos], blob[*pos + 1], blob[*pos + 2], blob[*pos + 3]]) as usize;
    *pos += 4;
    Ok(len)
}

fn read_utf8_field(blob: &[u8], pos: &mut usize) -> Result<String, String> {
    let len = read_u32_le(blob, pos)?;
    if *pos + len > blob.len() {
        return Err("truncated web-ui.pack string field".to_string());
    }
    let s = std::str::from_utf8(&blob[*pos..*pos + len])
        .map_err(|e| format!("invalid UTF-8 in web-ui.pack: {e}"))?
        .to_string();
    *pos += len;
    Ok(s)
}

fn load_assets_from_pack(pack_path: &Path) -> Result<Vec<PreparedAsset>, String> {
    let blob = fs::read(pack_path)
        .map_err(|e| format!("failed reading {}: {e}", pack_path.display()))?;
    if blob.len() < PACK_MAGIC.len() + 4 || &blob[..PACK_MAGIC.len()] != PACK_MAGIC {
        return Err(format!("invalid pack header in {}", pack_path.display()));
    }
    let mut pos = PACK_MAGIC.len();
    let count = read_u32_le(&blob, &mut pos)?;
    let mut assets = Vec::with_capacity(count);
    for _ in 0..count {
        let path = read_utf8_field(&blob, &mut pos)?;
        let mime = read_utf8_field(&blob, &mut pos)?;
        let etag = read_utf8_field(&blob, &mut pos)?;
        if pos >= blob.len() {
            return Err("truncated gzip flag in web-ui.pack".to_string());
        }
        let is_gzip = match blob[pos] {
            0 => false,
            1 => true,
            other => return Err(format!("invalid gzip flag {other} in web-ui.pack")),
        };
        pos += 1;
        let payload_len = read_u32_le(&blob, &mut pos)?;
        if pos + payload_len > blob.len() {
            return Err("truncated asset payload in web-ui.pack".to_string());
        }
        let payload = blob[pos..pos + payload_len].to_vec();
        pos += payload_len;
        assets.push(PreparedAsset {
            path,
            mime,
            etag,
            is_gzip,
            payload,
        });
    }
    if pos != blob.len() {
        return Err("trailing bytes in web-ui.pack".to_string());
    }
    Ok(assets)
}

fn collect_assets_from_dist(dist_dir: &Path) -> Result<Vec<PreparedAsset>, String> {
    println!("cargo:rerun-if-changed={}", dist_dir.display());
    let mut files = Vec::new();
    collect_dist_files(dist_dir, dist_dir, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::with_capacity(files.len());
    for (url_path, disk_path) in files {
        println!("cargo:rerun-if-changed={}", disk_path.display());
        let raw = fs::read(&disk_path)
            .map_err(|err| format!("failed reading {}: {err}", disk_path.display()))?;
        let ext = disk_path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let is_gzip = should_gzip_ext(&ext);
        out.push(PreparedAsset {
            path: url_path,
            mime: mime_for_ext(&ext).to_string(),
            etag: sha256_etag(&raw),
            is_gzip,
            payload: if is_gzip { gzip_rfc1952(&raw) } else { raw },
        });
    }
    Ok(out)
}

fn write_empty_assets(out_dir: &Path) -> Result<(), std::io::Error> {
    let code = "// Generated by build.rs (no web/dist or web-ui.pack found at build time).\n\
                pub static EMBEDDED_ASSETS: &[EmbeddedAsset] = &[];\n";
    fs::write(out_dir.join("embedded_assets.rs"), code)
}

fn main() {
    println!("cargo:rerun-if-env-changed=MAIYULAO_WEB_DIST");
    let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        eprintln!("cad-web build.rs: missing CARGO_MANIFEST_DIR");
        std::process::exit(1);
    };
    let Some(out_dir) = std::env::var_os("OUT_DIR").map(PathBuf::from) else {
        eprintln!("cad-web build.rs: missing OUT_DIR");
        std::process::exit(1);
    };

    let pack_path = manifest_dir.join("assets/web-ui.pack");
    println!("cargo:rerun-if-changed={}", pack_path.display());

    let assets = if let Some(dist_dir) = resolve_dist_dir(&manifest_dir) {
        match collect_assets_from_dist(&dist_dir) {
            Ok(list) => list,
            Err(err) => {
                eprintln!("cad-web build.rs: {err}");
                std::process::exit(1);
            }
        }
    } else if pack_path.is_file() {
        match load_assets_from_pack(&pack_path) {
            Ok(list) => list,
            Err(err) => {
                eprintln!("cad-web build.rs: {err}");
                std::process::exit(1);
            }
        }
    } else {
        if let Err(err) = write_empty_assets(&out_dir) {
            eprintln!("cad-web build.rs: failed writing empty embedded_assets.rs: {err}");
            std::process::exit(1);
        }
        return;
    };

    let mut code = String::from(
        "// Generated by build.rs from web assets.\n\npub static EMBEDDED_ASSETS: &[EmbeddedAsset] = &[\n",
    );
    for (idx, asset) in assets.iter().enumerate() {
        let blob_name = format!("embedded_asset_{idx}.bin");
        if let Err(err) = fs::write(out_dir.join(&blob_name), &asset.payload) {
            eprintln!("cad-web build.rs: failed writing {blob_name}: {err}");
            std::process::exit(1);
        }
        code.push_str(&format!(
            "    EmbeddedAsset {{\n        path: {:?},\n        mime: {:?},\n        etag: {:?},\n        is_gzip: {},\n        bytes: include_bytes!(concat!(env!(\"OUT_DIR\"), \"/{blob_name}\")),\n    }},\n",
            asset.path, asset.mime, asset.etag, asset.is_gzip
        ));
    }
    code.push_str("];\n");
    if let Err(err) = fs::write(out_dir.join("embedded_assets.rs"), code) {
        eprintln!("cad-web build.rs: failed writing embedded_assets.rs: {err}");
        std::process::exit(1);
    }
}
