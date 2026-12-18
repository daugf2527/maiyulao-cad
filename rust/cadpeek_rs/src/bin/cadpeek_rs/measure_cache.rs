//! Opt-in, private, bounded CLI cache. Store the original JSON bytes so a
//! hit never round-trips floating point values or changes field ordering.
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAX_BYTES: usize = 4 << 20;

pub(super) struct Entry {
    path: PathBuf,
    key: [u8; 32],
    drawing: PathBuf,
    snapshot: String,
}

fn base_dir() -> Option<OsString> {
    let base = std::env::var_os("CADPEEK_MEASURE_CACHE_DIR").filter(|s| !s.is_empty())?;
    if std::env::var_os("CADPEEK_XREF_CACHE").is_some_and(|s| s == "0") {
        return None;
    }
    Some(base)
}

/// Whether the cache is configured; callers then load the scene that supplies the snapshot.
pub(super) fn enabled() -> bool {
    base_dir().is_some()
}

impl Entry {
    /// `snapshot` is the `doc_id` this request recorded for `path`.
    pub(super) fn new(
        path: &str,
        args: &[String],
        pack: &impl Serialize,
        source: Option<&Path>,
        snapshot: &str,
    ) -> Option<Self> {
        let base = base_dir()?;
        let drawing = PathBuf::from(path);
        let policy = _rust_core::fidelity_ext::current_xref_sandbox_policy(&drawing);
        let mut settings: Vec<_> = std::env::vars_os()
            .filter(|(k, _)| {
                let k = k.to_string_lossy();
                (k.starts_with("CADPEEK_")
                    || k.starts_with("MAIYULAO_")
                    || k == "RAYON_NUM_THREADS")
                    && k != "CADPEEK_TRACE_JSONL"
            })
            .collect();
        settings.sort();
        let input = serde_json::to_vec(&(
            "measure-v2",
            _rust_core::BUILD_SRC_HASH,
            _rust_core::BUILD_ID,
            std::env::consts::ARCH,
            cfg!(debug_assertions),
            std::env::current_dir().ok()?,
            drawing.canonicalize().ok()?,
            snapshot,
            &args[1..],
            pack,
            source,
            format!("{policy:?}"),
            settings,
        ))
        .ok()?;
        let key: [u8; 32] = Sha256::digest(input).into();
        // A collision only replaces a slot. The complete key participates in verification.
        // Slot files are checked against the complete key, so entries stored under an older
        // key label simply miss and get overwritten; the directory name does not change.
        let dir = PathBuf::from(base).join("measure-v1");
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).ok()?;
        let metadata = dir.symlink_metadata().ok()?;
        if !metadata.is_dir() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return None;
            }
        }
        let path = dir.join(format!("{:02x}.cache", key[0] % 32));
        Some(Self {
            path,
            key,
            drawing,
            snapshot: snapshot.to_owned(),
        })
    }

    fn checksum(&self, bytes: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(self.key)
            .chain_update(bytes)
            .finalize()
            .into()
    }

    pub(super) fn read(&self) -> Option<Vec<u8>> {
        if !self.path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let mut file = std::fs::File::open(&self.path).ok()?;
        let mut digest = [0; 32];
        file.read_exact(&mut digest).ok()?;
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_BYTES || self.checksum(&bytes) != digest {
            return None;
        }
        _rust_core::cad_trace!("measure.disk", "hit" => true);
        Some(bytes)
    }

    fn store(&self, bytes: &[u8]) -> Option<()> {
        if bytes.len() > MAX_BYTES {
            return None;
        }
        if _rust_core::request_doc_id(&self.drawing.to_string_lossy()).as_deref() != Some(self.snapshot.as_str()) {
            return None;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(self.path.parent()?).ok()?;
        tmp.write_all(&self.checksum(bytes)).ok()?;
        tmp.write_all(bytes).ok()?;
        tmp.persist(&self.path).ok()?;
        _rust_core::cad_trace!("measure.disk", "hit" => false);
        Some(())
    }
}

pub(super) fn output(
    cache: Option<Entry>,
    summary: &Value,
    value: &impl Serialize,
) -> Result<(), String> {
    if let Some(entry) = cache.filter(|_| {
        summary["degraded"] == false
            && summary["loops_incomplete"] == false
            && summary["total_net_area"].is_number()
    }) {
        let mut bytes = Vec::new();
        if serde_json::to_writer_pretty(Limited(&mut bytes), value).is_ok()
            && bytes.len() < MAX_BYTES
        {
            bytes.push(b'\n');
            entry.store(&bytes);
            return std::io::stdout()
                .lock()
                .write_all(&bytes)
                .map_err(|e| e.to_string());
        }
    }
    super::print_json_pretty(value)
}

struct Limited<'a>(&'a mut Vec<u8>);

impl Write for Limited<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > MAX_BYTES - self.0.len() {
            return Err(std::io::Error::other("cache entry too large"));
        }
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
