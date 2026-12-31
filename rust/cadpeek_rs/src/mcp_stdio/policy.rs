//! MCP security policies and output-path sandbox.

use crate::error_classify::CadError;
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_SYMLINK_DEPTH: usize = 32;

/// Runtime configuration and security boundaries for an MCP stdio server instance.
#[derive(Clone, Debug)]
pub struct McpServerConfig {
    pub workspace: Option<PathBuf>,
    pub allow_external_output: bool,
    pub allow_external_xrefs: bool,
    pub startup_cwd: PathBuf,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            workspace: None,
            allow_external_output: false,
            allow_external_xrefs: crate::fidelity_ext::allow_external_xrefs_enabled(),
            startup_cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputTargetKind {
    File,
    Directory,
}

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

/// Validate `--workspace <DIR>` passed to `maiyulao-cad mcp`.
pub fn validate_workspace_arg(raw: &str) -> Result<PathBuf, CadError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CadError::invalid_args("--workspace path cannot be empty"));
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let resolved = resolve_real_path(Path::new(trimmed), &cwd, 0)?;
    if let Ok(meta) = fs::metadata(&resolved) {
        if !meta.is_dir() {
            return Err(CadError::invalid_args(format!(
                "--workspace '{trimmed}' exists and is not a directory"
            )));
        }
    }
    Ok(resolved)
}

fn input_anchor_dir(raw_input: &str, base_cwd: &Path) -> Option<PathBuf> {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolved = resolve_real_path(Path::new(trimmed), base_cwd, 0).ok()?;
    if fs::metadata(&resolved).is_ok_and(|m| m.is_dir()) {
        Some(resolved)
    } else {
        resolved.parent().map(Path::to_path_buf)
    }
}

/// Enforce MCP output path safety & directory sandboxing (`#25`).
///
/// Always blocks writing files onto existing directories or special device nodes / FIFOs / sockets.
/// Unless `config.allow_external_output` is `true`, restricts outputs to:
/// 1. Any input drawing's directory (or input directory) and its subdirectories,
/// 2. `config.workspace` and its subdirectories (when `--workspace` was supplied),
/// 3. `config.startup_cwd` (`$PWD` at server startup) and its subdirectories.
pub fn validate_mcp_output_path(
    raw_out: &str,
    kind: OutputTargetKind,
    input_anchors: &[&str],
    config: &McpServerConfig,
) -> Result<PathBuf, CadError> {
    let trimmed = raw_out.trim();
    if trimmed.is_empty() {
        return Err(CadError::invalid_args("output path cannot be empty"));
    }
    let resolved = resolve_real_path(Path::new(trimmed), &config.startup_cwd, 0)?;

    if let Ok(meta) = fs::metadata(&resolved) {
        match kind {
            OutputTargetKind::File => {
                if meta.is_dir() {
                    return Err(CadError::invalid_args(format!(
                        "output path '{trimmed}' is an existing directory, expected a file path"
                    )));
                }
                if !meta.file_type().is_file() {
                    return Err(CadError::invalid_args(format!(
                        "output path '{trimmed}' is a device node or special non-regular file"
                    )));
                }
            }
            OutputTargetKind::Directory => {
                if !meta.is_dir() {
                    return Err(CadError::invalid_args(format!(
                        "output directory '{trimmed}' already exists as a non-directory file"
                    )));
                }
            }
        }
    }

    if config.allow_external_output {
        return Ok(resolved);
    }

    let mut allowed_roots: Vec<PathBuf> = Vec::with_capacity(input_anchors.len() + 2);
    for anchor in input_anchors {
        if let Some(dir) = input_anchor_dir(anchor, &config.startup_cwd) {
            if !allowed_roots.contains(&dir) {
                allowed_roots.push(dir);
            }
        }
    }
    if let Some(ref ws) = config.workspace {
        if let Ok(canon_ws) = resolve_real_path(ws, &config.startup_cwd, 0) {
            if !allowed_roots.contains(&canon_ws) {
                allowed_roots.push(canon_ws);
            }
        }
    }
    if let Ok(canon_cwd) = resolve_real_path(&config.startup_cwd, &config.startup_cwd, 0) {
        if !allowed_roots.contains(&canon_cwd) {
            allowed_roots.push(canon_cwd);
        }
    }

    let check_dir = match kind {
        OutputTargetKind::Directory => resolved.as_path(),
        OutputTargetKind::File => resolved.parent().unwrap_or(resolved.as_path()),
    };
    let permitted = allowed_roots
        .iter()
        .any(|root| resolved.starts_with(root) && check_dir.starts_with(root));

    if !permitted {
        return Err(CadError::invalid_args(format!(
            "SandboxViolation: output path '{trimmed}' resolves outside allowed directories (input drawing directory, --workspace, or server working directory; start `maiyulao-cad mcp` with --workspace <DIR> or --allow-external-output to permit external writes)"
        )));
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error_classify::CadErrorCode;

    /// A drawing on disk, its directory and a config that allows only that directory.
    fn sandbox() -> (tempfile::TempDir, PathBuf, McpServerConfig) {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let file = root.join("a.dwg");
        fs::write(&file, b"x").unwrap();
        let config = McpServerConfig {
            startup_cwd: root,
            ..McpServerConfig::default()
        };
        (dir, file, config)
    }

    #[track_caller]
    fn assert_invalid_args(result: Result<PathBuf, CadError>, text: &str) {
        let error = result.unwrap_err();
        assert_eq!(error.code(), CadErrorCode::InvalidArgs);
        assert_eq!(error.to_string(), text);
    }

    #[test]
    fn workspace_must_be_a_directory() {
        assert_invalid_args(
            validate_workspace_arg("  "),
            "InvalidArgs: --workspace path cannot be empty",
        );
        let (_dir, file, config) = sandbox();
        let raw = file.to_str().unwrap();
        assert_invalid_args(
            validate_workspace_arg(raw),
            &format!("InvalidArgs: --workspace '{raw}' exists and is not a directory"),
        );
        let root = config.startup_cwd.to_str().unwrap();
        assert_eq!(validate_workspace_arg(root), Ok(config.startup_cwd.clone()));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loop_is_an_argument_error() {
        let (_dir, _, config) = sandbox();
        let root = &config.startup_cwd;
        std::os::unix::fs::symlink("b", root.join("a")).unwrap();
        std::os::unix::fs::symlink("a", root.join("b")).unwrap();
        assert_invalid_args(
            validate_workspace_arg(root.join("a").to_str().unwrap()),
            "InvalidArgs: too many symbolic link levels while resolving 'b'",
        );
    }

    #[test]
    fn output_path_kind_and_sandbox_are_enforced() {
        let (_dir, file, mut config) = sandbox();
        let check = |raw: &str, kind, config: &McpServerConfig| {
            validate_mcp_output_path(raw, kind, &[], config)
        };
        let root = config.startup_cwd.to_str().unwrap().to_owned();
        let raw = file.to_str().unwrap();
        assert_invalid_args(
            check(" ", OutputTargetKind::File, &config),
            "InvalidArgs: output path cannot be empty",
        );
        assert_invalid_args(
            check(&root, OutputTargetKind::File, &config),
            &format!(
                "InvalidArgs: output path '{root}' is an existing directory, expected a file path"
            ),
        );
        assert_invalid_args(
            check(raw, OutputTargetKind::Directory, &config),
            &format!(
                "InvalidArgs: output directory '{raw}' already exists as a non-directory file"
            ),
        );
        let outside = tempfile::tempdir().unwrap();
        let target = fs::canonicalize(outside.path()).unwrap().join("o.png");
        let raw = target.to_str().unwrap();
        assert_invalid_args(
            check(raw, OutputTargetKind::File, &config),
            &format!("InvalidArgs: SandboxViolation: output path '{raw}' resolves outside allowed directories (input drawing directory, --workspace, or server working directory; start `maiyulao-cad mcp` with --workspace <DIR> or --allow-external-output to permit external writes)"),
        );
        assert_eq!(
            check("new.png", OutputTargetKind::File, &config),
            Ok(config.startup_cwd.join("new.png"))
        );
        config.allow_external_output = true;
        assert_eq!(
            check(raw, OutputTargetKind::File, &config),
            Ok(target.clone())
        );
    }
}
