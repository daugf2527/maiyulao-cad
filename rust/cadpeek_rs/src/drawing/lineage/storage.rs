//! One named XRECORD, independent of entity XDATA, reactors and ownership.
//! Historical handles are data, never live object references (330/1005).
use super::{bad, CadDocument, CadError, Journal};
use acadrust::objects::{ObjectType, XRecord};

const KEY: &str = "MAIYULAO_LINEAGE_V1";
// Group 1 text, restricted to ASCII so both DWG and DXF use exact chunks.
const TEXT_LIMIT: usize = 255;

pub(super) fn record(doc: &CadDocument) -> Result<Option<&XRecord>, CadError> {
    named_record(doc, KEY)
}

pub(super) fn named_record<'a>(
    doc: &'a CadDocument,
    key: &str,
) -> Result<Option<&'a XRecord>, CadError> {
    let Some(root) = doc.named_objects_dictionary() else {
        return Ok(None);
    };
    let mut found = root
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(key));
    let Some((_, handle)) = found.next() else {
        return Ok(None);
    };
    let Some(ObjectType::XRecord(rec)) = doc.objects.get(&handle) else {
        return Err(bad("reserved dictionary key is not an XRECORD"));
    };
    if found.next().is_some()
        || root.iter().filter(|(_, h)| *h == handle).count() != 1
        || rec.handle != handle
        || rec.owner != root.handle
        || !rec.entries_complete
        || !rec.object_references.is_empty()
        || rec.xdictionary_handle.is_some()
    {
        return Err(bad("ambiguous or incomplete XRECORD"));
    }
    Ok(Some(rec))
}

pub(super) fn read(doc: &CadDocument) -> Result<Option<Journal>, CadError> {
    read_named(doc, KEY)
}

pub(super) fn read_named<T: serde::de::DeserializeOwned>(
    doc: &CadDocument,
    key: &str,
) -> Result<Option<T>, CadError> {
    let Some(rec) = named_record(doc, key)? else {
        return Ok(None);
    };
    let Some((checksum, chunks)) = rec.entries.split_first() else {
        return Err(bad("empty record"));
    };
    let mut text = String::new();
    for entry in chunks {
        let part = entry
            .value
            .as_string()
            .filter(|s| entry.code == 1 && !s.is_empty() && s.len() <= TEXT_LIMIT && s.is_ascii())
            .ok_or_else(|| bad("invalid text chunk"))?;
        if text.len().saturating_add(part.len()) > super::super::MAX_SPEC_JSON_BYTES as usize {
            return Err(CadError::resource_limit(
                "entity lineage exceeds drawing JSON limit",
            ));
        }
        text.push_str(part);
    }
    // Detect accidental corruption of otherwise valid event and root numbers.
    if checksum.code != 1 || checksum.value.as_string() != Some(&digest(text.as_bytes())) {
        return Err(bad("record checksum mismatch"));
    }
    let journal = serde_json::from_str(&text).map_err(|e| bad(&e.to_string()))?;
    Ok(Some(journal))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:032x}", xxhash_rust::xxh3::xxh3_128(bytes))
}

pub(super) fn write(doc: &mut CadDocument, journal: &Journal) -> Result<(), CadError> {
    write_named(doc, KEY, journal)
}

pub(super) fn write_named(
    doc: &mut CadDocument,
    key: &str,
    data: &impl serde::Serialize,
) -> Result<(), CadError> {
    let bytes = serde_json::to_vec(data).map_err(|e| bad(&e.to_string()))?;
    if bytes.len() > super::super::MAX_SPEC_JSON_BYTES as usize {
        return Err(CadError::resource_limit(
            "entity lineage exceeds drawing JSON limit",
        ));
    }
    let existing = named_record(doc, key)?.map(|r| r.handle);
    let owner = doc.ensure_named_objects_dictionary();
    let handle = existing.unwrap_or_else(|| doc.allocate_handle());
    if existing.is_none() {
        if doc.objects.contains_key(&handle) {
            return Err(bad("XRECORD handle collision"));
        }
        let mut record = XRecord::named(key);
        record.owner = owner;
        record.handle = handle;
        doc.objects.insert(handle, ObjectType::XRecord(record));
        doc.named_objects_dictionary_mut()
            .ok_or_else(|| bad("missing root"))?
            .add_entry(key, handle);
    }
    let Some(ObjectType::XRecord(rec)) = doc.objects.get_mut(&handle) else {
        return Err(bad("missing XRECORD"));
    };
    rec.raw_data.clear();
    rec.raw_dwg_data = None;
    rec.raw_dwg_version = None;
    rec.raw_dwg_handle_bits = 0;
    rec.entries.clear();
    rec.add_string(1, digest(&bytes));
    for chunk in bytes.chunks(TEXT_LIMIT) {
        rec.add_string(
            1,
            std::str::from_utf8(chunk).map_err(|_| bad("invalid text"))?,
        );
    }
    Ok(())
}
