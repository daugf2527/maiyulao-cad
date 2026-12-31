//! File streaming, size accounting, extension filtering, and UUID generation
//! (`web/server/documents/files.ts`).

use crate::backend::WebError;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;

pub fn drawing_extension(name: &str) -> Option<&'static str> {
    let ext = Path::new(name).extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("dwg") {
        Some(".dwg")
    } else if ext.eq_ignore_ascii_case("dxf") {
        Some(".dxf")
    } else {
        None
    }
}

pub fn check_file_name(name: &str) -> Result<&'static str, WebError> {
    drawing_extension(name).ok_or_else(|| {
        WebError::unprocessable("UNSUPPORTED_FILE", "Please choose a .dwg or .dxf file.")
    })
}

pub fn list_samples_in(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if drawing_extension(&name).is_some() {
            out.push(name);
        }
    }
    out.sort();
    out
}

pub fn size_of_path(target: &Path) -> Result<u64, WebError> {
    let meta = fs::metadata(target)
        .map_err(|err| WebError::internal(format!("Failed measuring file size: {err}")))?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut sum = 0u64;
    let entries = fs::read_dir(target)
        .map_err(|err| WebError::internal(format!("Failed listing directory size: {err}")))?;
    for entry in entries {
        let entry = entry
            .map_err(|err| WebError::internal(format!("Failed reading directory entry: {err}")))?;
        sum = sum.saturating_add(size_of_path(&entry.path())?);
    }
    Ok(sum)
}

pub fn remove_path_any(target: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(target),
        Ok(_) => fs::remove_file(target),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub fn stream_to_file<R: Read>(target: &Path, max_bytes: u64, reader: R) -> Result<(), WebError> {
    let file = File::create(target)
        .map_err(|err| WebError::internal(format!("Failed creating upload file: {err}")))?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut limited = reader.take(max_bytes.saturating_add(1));
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = limited
            .read(&mut buf)
            .map_err(|err| WebError::bad_request("BAD_REQUEST", format!("Failed reading upload body: {err}")))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(file_too_big_error());
        }
        writer
            .write_all(&buf[..n])
            .map_err(|err| WebError::internal(format!("Failed writing upload file: {err}")))?;
    }
    writer
        .flush()
        .map_err(|err| WebError::internal(format!("Failed flushing upload file: {err}")))?;
    Ok(())
}

pub fn file_too_big_error() -> WebError {
    WebError::unprocessable("FILE_TOO_BIG", "This file is larger than 300 MB.")
}

pub fn generate_uuid_v4() -> Result<String, WebError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| WebError::internal(format!("Failed generating UUID: {err}")))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (idx, b) in bytes.iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 0x0f)] as char);
    }
    Ok(out)
}
