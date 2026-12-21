//! Pure lexical path operations and UTF-8 encoding for the CAD VM.
//! No filesystem, environment, URL, YAML, or base64 crate dependencies.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

const INPUT_LIMIT: usize = 64 * 1024;
const OUTPUT_LIMIT: usize = 256 * 1024;
const TEXT_LIMIT: usize = 4 * 1024 * 1024;

pub(super) fn arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "path.join" | "path.resolve" => (1, 32),
        "path.isAbsolute" => (1, 1),
        "path.relative" => (2, 2),
        "path.basename" => (1, 2),
        "path.normalize" | "path.dirname" | "path.extname" => (1, 1),
        "TextEncoder.encode" => (0, 1),
        _ => return None,
    })
}

fn separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

fn normalize(input: &str, preserve_trailing: bool) -> String {
    let mut prefix = PathBuf::new();
    let mut parts: Vec<String> = Vec::new();
    let mut rooted = false;
    for component in Path::new(input).components() {
        match component {
            Component::Prefix(p) => prefix.push(p.as_os_str()),
            Component::RootDir => {
                prefix.push(std::path::MAIN_SEPARATOR.to_string());
                rooted = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.last().is_some_and(|p| p != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..".into());
                }
            }
            Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
        }
    }
    for part in parts {
        prefix.push(part);
    }
    let mut result = prefix.to_string_lossy().into_owned();
    if result.is_empty() {
        result.push('.');
    }
    if preserve_trailing
        && !input.is_empty()
        && input.chars().last().is_some_and(separator)
        && !result.chars().last().is_some_and(separator)
    {
        result.push(std::path::MAIN_SEPARATOR);
    }
    result
}

fn basename(input: &str) -> &str {
    let trimmed = input.trim_end_matches(separator);
    match trimmed.rfind(separator) {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

#[cfg(windows)]
fn dirname(input: &str) -> String {
    if input.is_empty() {
        return ".".into();
    }
    let path = Path::new(input);
    if path.parent().is_none() && path.has_root() {
        return normalize(input, false);
    }
    let parent = path.parent().unwrap_or(Path::new(""));
    let text = parent.to_string_lossy();
    if text.is_empty() {
        ".".into()
    } else {
        text.into_owned()
    }
}

#[cfg(not(windows))]
fn dirname(input: &str) -> String {
    if input.is_empty() {
        return ".".into();
    }
    let root = input.starts_with(separator);
    let mut seen_non_separator = false;
    let mut end = None;
    for (index, ch) in input.char_indices().rev() {
        if index == 0 {
            break;
        }
        if separator(ch) {
            if seen_non_separator {
                end = Some(index);
                break;
            }
        } else {
            seen_non_separator = true;
        }
    }
    match end {
        None => {
            if root {
                std::path::MAIN_SEPARATOR.to_string()
            } else {
                ".".into()
            }
        }
        Some(1) if root && !cfg!(windows) => "//".into(),
        Some(index) => input[..index].into(),
    }
}

fn extension(input: &str) -> &str {
    let base = basename(input);
    if base == "." || base == ".." {
        return "";
    }
    match base.rfind('.') {
        Some(index) if index > 0 => &base[index..],
        _ => "",
    }
}

fn string_arg<'a>(args: &'a [Value], index: usize, name: &str) -> Result<&'a str> {
    let text = args
        .get(index)
        .and_then(Value::as_str)
        .with_context(|| format!("TypeError: {name} expects string arguments"))?;
    ensure!(
        text.len() <= INPUT_LIMIT,
        "RangeError: {name} input exceeds {} KiB",
        INPUT_LIMIT / 1024
    );
    Ok(text)
}

pub(super) fn call(name: &str, args: Vec<Value>) -> Result<Value> {
    if name == "TextEncoder.encode" {
        let text = args.first().and_then(Value::as_str).unwrap_or("");
        ensure!(
            text.len() <= TEXT_LIMIT,
            "RangeError: TextEncoder.encode input exceeds {} MiB",
            TEXT_LIMIT / (1024 * 1024)
        );
        return Ok(Value::Array(
            text.as_bytes().iter().map(|&b| json!(b)).collect(),
        ));
    }
    let out = match name {
        "path.join" => {
            let mut joined = String::new();
            for i in 0..args.len() {
                let seg = string_arg(&args, i, name)?;
                if seg.is_empty() {
                    continue;
                }
                if !joined.is_empty() && !joined.chars().last().is_some_and(separator) {
                    joined.push(std::path::MAIN_SEPARATOR);
                }
                joined.push_str(seg);
            }
            if joined.is_empty() {
                ".".to_owned()
            } else {
                normalize(&joined, true)
            }
        }
        "path.resolve" => {
            let mut resolved = String::new();
            for i in 0..args.len() {
                let seg = string_arg(&args, i, name)?;
                if Path::new(seg).is_absolute() {
                    resolved = seg.to_owned();
                } else if !seg.is_empty() {
                    if !resolved.is_empty() && !resolved.chars().last().is_some_and(separator) {
                        resolved.push(std::path::MAIN_SEPARATOR);
                    }
                    resolved.push_str(seg);
                }
            }
            ensure!(
                Path::new(&resolved).is_absolute(),
                "path.resolve requires an absolute path argument"
            );
            normalize(&resolved, false)
        }
        "path.relative" => {
            let from = string_arg(&args, 0, name)?;
            let to = string_arg(&args, 1, name)?;
            ensure!(
                Path::new(from).is_absolute() && Path::new(to).is_absolute(),
                "path.relative requires absolute paths"
            );
            let from_norm = normalize(from, false);
            let to_norm = normalize(to, false);
            let from_parts: Vec<_> = Path::new(&from_norm).components().collect();
            let to_parts: Vec<_> = Path::new(&to_norm).components().collect();
            let common = from_parts
                .iter()
                .zip(to_parts.iter())
                .take_while(|(a, b)| a == b)
                .count();
            let mut rel = PathBuf::new();
            for _ in common..from_parts.len() {
                rel.push("..");
            }
            for part in &to_parts[common..] {
                rel.push(part.as_os_str());
            }
            rel.to_string_lossy().into_owned()
        }
        "path.normalize" => normalize(string_arg(&args, 0, name)?, true),
        "path.dirname" => dirname(string_arg(&args, 0, name)?),
        "path.basename" => {
            let input = string_arg(&args, 0, name)?;
            let base = basename(input);
            if args.len() > 1 {
                let suffix = string_arg(&args, 1, name)?;
                base.strip_suffix(suffix).unwrap_or(base).to_owned()
            } else {
                base.to_owned()
            }
        }
        "path.extname" => extension(string_arg(&args, 0, name)?).to_owned(),
        "path.isAbsolute" => {
            let input = string_arg(&args, 0, name)?;
            return Ok(Value::Bool(Path::new(input).is_absolute()));
        }
        _ => bail!("TypeError: {}", super::unsupported_builtin(name)),
    };
    ensure!(
        out.len() <= OUTPUT_LIMIT,
        "RangeError: {name} output exceeds {} KiB",
        OUTPUT_LIMIT / 1024
    );
    Ok(Value::String(out))
}
