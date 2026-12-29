// Build script: fingerprints the sources (CADPEEK_GIT_HEAD, CADPEEK_SRC_HASH, CADPEEK_BUILD_ID)
// and writes $OUT_DIR/engine_versions.rs. CORE_VERSION and the engine versions reported by
// `doctor` come from Cargo.lock; a package without a unique version there reads "unknown"
// and the build prints a cargo warning for it.
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One `[[package]]` entry of Cargo.lock.
struct LockPackage {
    name: String,
    version: String,
    source: String,
    deps: Vec<String>,
}

fn unquote(value: &str) -> String {
    value.trim().trim_end_matches(',').trim_matches('"').to_string()
}

/// Splits Cargo.lock into `[[package]]` blocks (the header before the first block is skipped)
/// and reads `name`, `version`, `source` and the `dependencies` entries of each block.
fn parse_lock(text: &str) -> Vec<LockPackage> {
    let mut pkgs = Vec::new();
    for block in text.split("[[package]]").skip(1) {
        let mut pkg = LockPackage {
            name: String::new(),
            version: String::new(),
            source: String::new(),
            deps: Vec::new(),
        };
        let mut in_deps = false;
        for line in block.lines().map(str::trim) {
            if in_deps {
                if line == "]" {
                    in_deps = false;
                } else {
                    pkg.deps.push(unquote(line));
                }
            } else if line.starts_with('[') {
                // Another table, such as [[patch.unused]], ends the package.
                break;
            } else if let Some(value) = line.strip_prefix("name = ") {
                pkg.name = unquote(value);
            } else if let Some(value) = line.strip_prefix("version = ") {
                pkg.version = unquote(value);
            } else if let Some(value) = line.strip_prefix("source = ") {
                pkg.source = unquote(value);
            } else if line == "dependencies = [" {
                in_deps = true;
            }
        }
        pkgs.push(pkg);
    }
    pkgs
}

fn pinned_dep_version<'a>(pkg: &'a LockPackage, name: &str) -> Option<&'a str> {
    pkg.deps.iter().find_map(|dep| {
        let mut parts = dep.split_whitespace();
        if parts.next() != Some(name) {
            return None;
        }
        parts.next()
    })
}

/// The package `name` resolves to: the version named by a `"<name> <version>"` entry in the
/// root package's dependencies; if the root does not pin `name` directly, the unique version
/// pinned across workspace member packages (packages in `Cargo.lock` without a `source` field);
/// for a bare `"<name>"` entry or an unpinned transitive package, the only package of that name.
/// `None` when that is not unique.
fn lock_version<'a>(
    pkgs: &'a [LockPackage],
    root: &LockPackage,
    name: &str,
) -> Option<&'a LockPackage> {
    let pinned = pinned_dep_version(root, name).or_else(|| {
        let mut versions = pkgs
            .iter()
            .filter(|p| p.source.is_empty())
            .filter_map(|p| pinned_dep_version(p, name));
        let first = versions.next()?;
        versions.all(|v| v == first).then_some(first)
    });
    let mut found = pkgs
        .iter()
        .filter(|p| p.name == name && pinned.is_none_or(|v| p.version == v));
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Writes `$OUT_DIR/engine_versions.rs`: `CORE_VERSION` and the `engine_versions` constants,
/// with the full versions recorded in Cargo.lock (output precision is chosen by the caller).
/// Without Cargo.lock every constant reads "unknown" and each package prints a cargo warning.
fn write_engine_versions(manifest_dir: &Path) {
    let lock = fs::read_to_string(manifest_dir.join("Cargo.lock")).unwrap_or_default();
    let pkgs = parse_lock(&lock);
    let pkg_name = std::env::var("CARGO_PKG_NAME").unwrap_or_default();
    let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let root = pkgs
        .iter()
        .find(|p| p.name == pkg_name && p.version == pkg_version);
    let resolve = |name: &str| {
        let found = root.and_then(|root| lock_version(&pkgs, root, name));
        if found.is_none() {
            println!("cargo:warning=Cargo.lock: no unique version for {name}");
        }
        found
    };
    let version_of = |name: &str| {
        resolve(name).map_or_else(|| "unknown".to_string(), |p| p.version.clone())
    };
    let acadrust = resolve("acadrust");
    let acadrust_version = acadrust.map_or("unknown", |p| p.version.as_str());
    // The full commit hash after '#' of a git source; empty for a source without one.
    let acadrust_git_rev = acadrust.map_or("unknown", |p| {
        p.source.split_once('#').map_or("", |(_, rev)| rev)
    });
    let constants = [
        ("ACADRUST", acadrust_version.to_string()),
        ("ACADRUST_GIT_REV", acadrust_git_rev.to_string()),
        ("TINY_SKIA", version_of("tiny-skia")),
        ("TTF_PARSER", version_of("ttf-parser")),
        ("KRILLA", version_of("krilla")),
        ("I_OVERLAY", version_of("i_overlay")),
        ("RSTAR", version_of("rstar")),
        ("FONTDUE", version_of("fontdue")),
    ];
    let core_version = format!("{pkg_version}-pure-rust-acadrust-{acadrust_version}");
    let mut out = String::from("// Generated by build.rs from Cargo.lock.\n\n");
    out.push_str("/// Version reported by `--version`, `doctor` and `schema`.\n");
    out.push_str(&format!("pub const CORE_VERSION: &str = {core_version:?};\n\n"));
    out.push_str("/// Full versions of the bundled engines as recorded in Cargo.lock.\n");
    out.push_str("pub mod engine_versions {\n");
    for (name, value) in constants {
        out.push_str(&format!("    pub const {name}: &str = {value:?};\n"));
    }
    out.push_str("}\n");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    fs::write(out_dir.join("engine_versions.rs"), out).unwrap();
}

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

fn git_path(manifest_dir: &Path, name: &str) -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--git-path", name])
        .current_dir(manifest_dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    let path = path.trim_end();
    (!path.is_empty()).then(|| manifest_dir.join(path))
}

fn read_git_head(manifest_dir: &Path) -> String {
    // A linked checkout owns HEAD but ordinary branch refs live in the
    // common git directory. Let Git resolve both locations.
    if let Some(head) = git_path(manifest_dir, "HEAD").filter(|p| p.is_file()) {
        println!("cargo:rerun-if-changed={}", head.display());
        if let Ok(text) = fs::read_to_string(head) {
            if let Some(name) = text.trim().strip_prefix("ref: ") {
                if let Some(branch) = git_path(manifest_dir, name) {
                    if branch.is_file() {
                        println!("cargo:rerun-if-changed={}", branch.display());
                    } else {
                        // A commit can create a loose ref without updating packed-refs.
                        if let Some(parent) = branch.ancestors().find(|p| p.is_dir()) {
                            println!("cargo:rerun-if-changed={}", parent.display());
                        }
                        if let Some(packed) = git_path(manifest_dir, "packed-refs").filter(|p| p.is_file()) {
                            println!("cargo:rerun-if-changed={}", packed.display());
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

fn pack_stdlib() -> std::io::Result<()> {
    use miniz_oxide::deflate::{compress_to_vec_zlib, CompressionLevel};
    let path = "src/compiler_host/cad_stdlib.js";
    println!("cargo:rerun-if-changed={path}");
    let bytes = fs::read(path)?;
    let packed = compress_to_vec_zlib(&bytes, CompressionLevel::BestCompression as u8);
    let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or_else(|| {
        std::io::Error::other("missing build directory")
    })?);
    fs::write(out.join("cad_stdlib.zlib"), packed)
}

fn main() {
    if std::env::var_os("CARGO_FEATURE_AGENT_COMPILER").is_some() {
        pack_stdlib().expect("pack embedded CAD standard library");
    }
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
        // The domain modules are included via #[path] outside the crate tree.
        let plugins = rust_dir.join("plugins");
        if plugins.is_dir() {
            println!("cargo:rerun-if-changed={}", plugins.display());
            collect_files(rust_dir, &plugins, "", &mut files);
        }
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

    write_engine_versions(&manifest_dir);

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        println!("cargo:rustc-link-arg-bins=-Wl,--icf=all");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Match Linux/macOS 8 MiB default main-thread stack so unoptimized dev builds
        // and deep nested-block/XREF DWGs do not overflow Windows' 1 MiB default stack.
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
}
