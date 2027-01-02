//! Real-path resolution for sandbox boundaries (`--workspace`, the MCP output sandbox and
//! read-only rule-pack context files): one implementation so every boundary follows
//! symbolic links, dangling ones and loops included, the same way.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error_classify::CadError;

const MAX_SYMLINK_DEPTH: usize = 32;

/// Resolve a path against `base_cwd`, canonicalizing existing prefixes and following
/// symlinks (including dangling symlinks via `read_link`) before applying `..` so neither
/// lexical parent-traversal nor symlink chains can escape an allowed directory root.
pub fn resolve_real_path(
    path: &Path,
    base_cwd: &Path,
    symlink_depth: usize,
) -> Result<PathBuf, CadError> {
    if symlink_depth > MAX_SYMLINK_DEPTH {
        return Err(CadError::invalid_args(format!(
            "too many symbolic link levels while resolving '{}'",
            path.display()
        )));
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_cwd.join(path)
    };

    let mut acc = PathBuf::new();
    let mut missing_tail = false;

    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => acc.push(p.as_os_str()),
            Component::RootDir => acc.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !missing_tail {
                    if let Ok(canon) = fs::canonicalize(&acc) {
                        acc = canon;
                    }
                }
                acc.pop();
                missing_tail = fs::symlink_metadata(&acc).is_err();
            }
            Component::Normal(seg) => {
                let next = acc.join(seg);
                if missing_tail {
                    acc = next;
                    continue;
                }
                match fs::symlink_metadata(&next) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            match fs::canonicalize(&next) {
                                Ok(canon) => {
                                    acc = canon;
                                    missing_tail = false;
                                }
                                Err(_) => {
                                    let link_target = fs::read_link(&next).map_err(|e| {
                                        CadError::invalid_args(format!(
                                            "failed reading symbolic link '{}': {e}",
                                            next.display()
                                        ))
                                    })?;
                                    acc = resolve_real_path(&link_target, &acc, symlink_depth + 1)?;
                                    missing_tail = fs::symlink_metadata(&acc).is_err();
                                }
                            }
                        } else if meta.is_dir() {
                            acc = fs::canonicalize(&next).unwrap_or(next);
                        } else {
                            acc = next;
                        }
                    }
                    Err(_) => {
                        acc = next;
                        missing_tail = true;
                    }
                }
            }
        }
    }

    Ok(acc)
}

/// Resolve `path` (a relative one against `root`) to its real location and require it to
/// stay inside `root`, so neither `..` nor a symbolic link (dangling or looping) escapes.
pub fn resolve_within_root(root: &Path, path: &Path) -> Result<PathBuf, CadError> {
    let root_canon = fs::canonicalize(root).map_err(|e| {
        CadError::invalid_args(format!(
            "workspace directory '{}' cannot be resolved: {e}",
            root.display()
        ))
    })?;
    let resolved = resolve_real_path(path, &root_canon, 0)?;
    if !resolved.starts_with(&root_canon) {
        return Err(CadError::invalid_args(format!(
            "path '{}' escapes workspace boundary '{}'",
            path.display(),
            root_canon.display()
        )));
    }
    Ok(resolved)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = fs::canonicalize(dir.path()).expect("canonical tempdir").join("ws");
        fs::create_dir_all(&ws).expect("create ws");
        (dir, ws)
    }

    #[test]
    fn paths_inside_the_root_resolve_to_their_real_location() {
        let (_dir, ws) = root();
        fs::create_dir_all(ws.join("sub")).unwrap();
        fs::write(ws.join("sub/a.dxf"), b"x").unwrap();
        symlink(ws.join("sub"), ws.join("link")).unwrap();
        assert_eq!(resolve_within_root(&ws, Path::new("sub/a.dxf")).unwrap(), ws.join("sub/a.dxf"));
        assert_eq!(resolve_within_root(&ws, Path::new("link/a.dxf")).unwrap(), ws.join("sub/a.dxf"));
        // A file still to be written, under a missing directory, stays allowed.
        assert_eq!(resolve_within_root(&ws, Path::new("new/out.dxf")).unwrap(), ws.join("new/out.dxf"));
        assert_eq!(resolve_within_root(&ws, &ws.join("sub/../sub/a.dxf")).unwrap(), ws.join("sub/a.dxf"));
    }

    #[test]
    fn dotdot_absolute_and_dangling_symlinks_cannot_leave_the_root() {
        let (dir, ws) = root();
        let outside = fs::canonicalize(dir.path()).unwrap().join("outside");
        fs::create_dir_all(&outside).unwrap();
        // Dangling: its target does not exist yet, so `exists()` on the link is false.
        symlink(outside.join("missing.toml"), ws.join("dangling.toml")).unwrap();
        symlink(outside.join("missing_dir"), ws.join("dangling_dir")).unwrap();
        for raw in [
            PathBuf::from("../outside/x.toml"),
            PathBuf::from("missing/../../outside/x.toml"),
            outside.join("x.toml"),
            PathBuf::from("dangling.toml"),
            PathBuf::from("dangling_dir/new.toml"),
        ] {
            let err = resolve_within_root(&ws, &raw).expect_err(&raw.display().to_string());
            assert!(err.to_string().contains("escapes workspace boundary"), "{raw:?}: {err}");
        }
    }

    #[test]
    fn symlink_loops_are_refused() {
        let (_dir, ws) = root();
        symlink(ws.join("b"), ws.join("a")).unwrap();
        symlink(ws.join("a"), ws.join("b")).unwrap();
        let err = resolve_within_root(&ws, Path::new("a/x.toml")).unwrap_err();
        assert!(err.to_string().contains("too many symbolic link levels"), "{err}");
    }
}
