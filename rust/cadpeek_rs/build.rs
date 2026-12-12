use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn collect_files(root: &Path, dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.')
            || name_str == "target"
            || name_str.ends_with('~')
            || name_str.ends_with(".swp")
        {
            continue;
        }
        if path.is_dir() {
            collect_files(root, &path, prefix, out);
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let norm = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let key = if prefix.is_empty() {
                    norm
                } else {
                    format!("{prefix}/{norm}")
                };
                out.push((key, path));
            }
        }
    }
}

fn read_git_head(manifest_dir: &Path) -> String {
    let git_dir_out = Command::new("git")
        .args(["rev-parse", "--git-dir"])
        .current_dir(manifest_dir)
        .output();
    if let Ok(out) = git_dir_out {
        if out.status.success() {
            let git_dir_str = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let git_dir = if Path::new(&git_dir_str).is_absolute() {
                PathBuf::from(git_dir_str)
            } else {
                manifest_dir.join(git_dir_str)
            };
            let head_path = git_dir.join("HEAD");
            if head_path.is_file() {
                println!("cargo:rerun-if-changed={}", head_path.display());
                if let Ok(head_txt) = fs::read_to_string(&head_path) {
                    if let Some(ref_rel) = head_txt.trim().strip_prefix("ref: ") {
                        let ref_path = git_dir.join(ref_rel.trim());
                        if ref_path.is_file() {
                            println!("cargo:rerun-if-changed={}", ref_path.display());
                        }
                    }
                }
            }
        }
    }
    match Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(manifest_dir)
        .output()
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() {
                "nogit".to_string()
            } else {
                s
            }
        }
        _ => "nogit".to_string(),
    }
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for top in ["Cargo.toml", "Cargo.lock", "build.rs"] {
        let p = manifest_dir.join(top);
        if p.is_file() {
            files.push((top.to_string(), p));
        }
    }
    let src_dir = manifest_dir.join("src");
    println!("cargo:rerun-if-changed={}", src_dir.display());
    collect_files(&manifest_dir, &src_dir, "", &mut files);

    if let Some(rust_dir) = manifest_dir.parent() {
        let crates_root = rust_dir.join("crates");
        // Keep the fingerprint in sync when a new sibling crate joins the workspace.
        // The member directory name, not the checkout's absolute path, enters the hash.
        if crates_root.is_dir() {
            println!("cargo:rerun-if-changed={}", crates_root.display());
        }
        for entry in fs::read_dir(&crates_root).into_iter().flatten().flatten() {
            let member_dir = entry.path();
            if !member_dir.join("Cargo.toml").is_file() {
                continue;
            }
            let member = entry.file_name();
            let member = member.to_string_lossy();
            for top in ["Cargo.toml", "build.rs"] {
                let path = member_dir.join(top);
                if path.is_file() {
                    files.push((format!("crates/{member}/{top}"), path));
                }
            }
            let member_src = member_dir.join("src");
            if member_src.is_dir() {
                println!("cargo:rerun-if-changed={}", member_src.display());
                collect_files(
                    &member_dir,
                    &member_src,
                    &format!("crates/{member}"),
                    &mut files,
                );
            }
        }
    }

    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (rel, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        if let Ok(bytes) = fs::read(path) {
            hasher.update(&bytes);
        }
        hasher.update([0u8]);
    }
    let digest = hasher.finalize();
    let mut src_hash = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut src_hash, "{:02x}", b);
    }

    let git_head = read_git_head(&manifest_dir);
    let git_short: String = git_head.chars().take(12).collect();
    let src_short: String = src_hash.chars().take(16).collect();
    let build_id = format!("{git_short}-{src_short}");

    println!("cargo:rustc-env=CADPEEK_GIT_HEAD={git_head}");
    println!("cargo:rustc-env=CADPEEK_SRC_HASH={src_hash}");
    println!("cargo:rustc-env=CADPEEK_BUILD_ID={build_id}");
}
