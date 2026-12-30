//! Use the journal's checksummed ASCII chunks for Unicode input evidence.
use super::{bad, storage, CadDocument, CadError, Record, KEY};
use crate::drawing::MAX_SPEC_JSON_BYTES;
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{bufread::ZlibDecoder, write::ZlibEncoder, Compression};
use std::io::{Read, Write};

fn limit() -> CadError {
    CadError::resource_limit("area evidence exceeds drawing JSON limit")
}

pub(super) fn write(doc: &mut CadDocument, data: &Record) -> Result<(), CadError> {
    let json = serde_json::to_vec(data).map_err(|e| bad(&e.to_string()))?;
    if json.len() as u64 > MAX_SPEC_JSON_BYTES {
        return Err(limit());
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&json).map_err(|e| bad(&e.to_string()))?;
    let compressed = encoder.finish().map_err(|e| bad(&e.to_string()))?;
    storage::write_named(doc, KEY, &STANDARD.encode(compressed))
}

pub(super) fn read(doc: &CadDocument) -> Result<Record, CadError> {
    let encoded: String = storage::read_named(doc, KEY)?
        .ok_or_else(|| CadError::invalid_args("no embedded net area evidence"))?;
    let bytes = STANDARD.decode(encoded).map_err(|e| bad(&e.to_string()))?;
    let mut decoder = ZlibDecoder::new(bytes.as_slice());
    let mut json = Vec::new();
    decoder
        .by_ref()
        .take(MAX_SPEC_JSON_BYTES + 1)
        .read_to_end(&mut json)
        .map_err(|e| bad(&e.to_string()))?;
    if json.len() as u64 > MAX_SPEC_JSON_BYTES {
        return Err(limit());
    }
    if decoder.total_in() != bytes.len() as u64 {
        return Err(bad("trailing compressed area data"));
    }
    serde_json::from_slice(&json).map_err(|e| bad(&e.to_string()))
}
