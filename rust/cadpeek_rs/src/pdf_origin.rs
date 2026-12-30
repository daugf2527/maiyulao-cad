//! Keep provenance inside marked content, independent of OCG display names.
use crate::{pdf_guard::MAX_PDF_CONTENT_STREAM_BYTES, CadError};
use cad_kernel::origin::PaintOrigin;
use hayro_interpret::hayro_syntax::{
    object::{Dict, Name, Stream},
    page::Page,
};
use lopdf::{
    content::{Content, Operation},
    dictionary, Object,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use xxhash_rust::xxh3::Xxh3;

const TAG: &[u8] = b"MaiyulaoOriginV1";

pub(crate) fn encode(origin: PaintOrigin) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let properties = dictionary! {
        "K" => Object::Name(origin.kind.as_bytes().to_vec()),
        "I" => Object::Name(format!("{:032x}", origin.instance).into_bytes()),
        "P" => Object::Name(format!("{:08x}", origin.part).into_bytes()),
    };
    Ok(Content {
        operations: [Operation::new(
            "BDC",
            vec![Object::Name(TAG.to_vec()), Object::Dictionary(properties)],
        )],
    }
    .encode()?)
}

pub(crate) fn decode(
    tag: &[u8],
    properties: Option<&Dict<'_>>,
) -> Result<Option<PaintOrigin>, &'static str> {
    if tag != TAG {
        return Ok(None);
    }
    let dict = properties
        .filter(|d| d.len() == 3)
        .ok_or("Invalid PDF origin properties")?;
    let kind = dict
        .get::<Name<'_>>(b"K")
        .ok_or("Missing PDF origin kind")?;
    let id = dict
        .get::<Name<'_>>(b"I")
        .ok_or("Missing PDF origin instance")?;
    let part = dict
        .get::<Name<'_>>(b"P")
        .ok_or("Missing PDF origin part")?;
    PaintOrigin::parse(kind.as_ref(), id.as_ref(), part.as_ref())
        .map(Some)
        .ok_or("Invalid PDF origin fields")
}

const PLACEMENTS: &[u8] = b"MaiyulaoPlacementsV1";
pub(crate) type Placements = HashMap<u128, Arc<[u128]>>;

// Change detector only. Cover both the page drawing commands and the ordered,
// decoded table. A PDF reader can recompress either stream without breaking it.
pub(crate) fn checksum(page: &[u8], rows: &[u8]) -> String {
    let mut hash = Xxh3::new();
    hash.update(&(page.len() as u64).to_le_bytes());
    hash.update(page);
    hash.update(rows);
    format!("{:032x}", hash.digest128())
}

pub(crate) fn write_placements(
    pdf: &mut lopdf::Document,
    page: lopdf::ObjectId,
    bytes: &[u8],
    paths: &Placements,
    instances: impl Iterator<Item = u128>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for leaf in instances {
        let Some(path) = paths.get(&leaf) else {
            continue;
        };
        if seen.insert(leaf) {
            serde_json::to_writer(&mut rows, &(leaf, path.as_ref()))?;
            rows.push(b'\n');
            if rows.len() > MAX_PDF_CONTENT_STREAM_BYTES {
                return Err("PDF placement table exceeds page stream budget".into());
            }
        }
    }
    if !rows.is_empty() {
        let dict = dictionary! {"Content" => Object::Name(checksum(bytes, &rows).into_bytes())};
        let mut table = lopdf::Stream::new(dict, rows);
        table.compress()?;
        let id = pdf.add_object(table);
        pdf.get_dictionary_mut(page)?.set(PLACEMENTS, id);
    }
    Ok(())
}

fn invalid() -> CadError {
    CadError::invalid_args("Invalid PDF placement hierarchy")
}

// Restrict our private stream to the two encodings emitted by lopdf and cap
// inflated data before parsing. Never use the unbounded stream decoder here.
fn read_rows(table: &Stream<'_>) -> Result<Vec<u8>, CadError> {
    let dict = table.dict();
    let raw = table.raw_data();
    if raw.len() > MAX_PDF_CONTENT_STREAM_BYTES {
        return Err(invalid());
    }
    if !dict.contains_key(b"Filter") {
        return Ok(raw.into_owned());
    }
    if dict.contains_key(b"DecodeParms")
        || !dict
            .get::<Name<'_>>(b"Filter")
            .is_some_and(|n| n.as_ref() == b"FlateDecode")
    {
        return Err(invalid());
    }
    lopdf::Stream::new(dictionary! {"Filter" => "FlateDecode"}, raw.into_owned())
        .decompressed_content_with_limit(MAX_PDF_CONTENT_STREAM_BYTES)
        .map_err(|_| invalid())
}

pub(crate) const NET_AREAS: &[u8] = b"MaiyulaoNetAreasV1";

pub(crate) fn read_area_data(page: &Page<'_>) -> Result<Option<Vec<u8>>, CadError> {
    if !page.raw().contains_key(NET_AREAS) {
        return Ok(None);
    }
    let stale = || CadError::stale_source("PDF page and net area evidence disagree");
    // Our exporter writes default PDF points. A changed UserUnit can cancel
    // out against /VP calibration while still changing the physical sheet.
    if page.raw().contains_key(b"UserUnit") && page.raw().get::<f64>(b"UserUnit") != Some(1.) {
        return Err(stale());
    }
    let table = page.raw().get::<Stream<'_>>(NET_AREAS).ok_or_else(stale)?;
    let rows = read_rows(&table).map_err(|_| stale())?;
    let check = table.dict().get::<Name<'_>>(b"Content").ok_or_else(stale)?;
    if check.as_str() != checksum(page.page_stream().ok_or_else(stale)?, &rows) {
        return Err(stale());
    }
    Ok(Some(rows))
}

pub(crate) fn read_placements(
    page: &Page<'_>,
    budget: usize,
) -> Result<HashMap<u128, Vec<u128>>, CadError> {
    let mut paths = HashMap::new();
    if !page.raw().contains_key(PLACEMENTS) {
        return Ok(paths);
    }
    let table = page
        .raw()
        .get::<Stream<'_>>(PLACEMENTS)
        .ok_or_else(invalid)?;
    let rows = read_rows(&table)?;
    let check = table
        .dict()
        .get::<Name<'_>>(b"Content")
        .ok_or_else(invalid)?;
    if check.as_str() != checksum(page.page_stream().ok_or_else(invalid)?, &rows) {
        return Err(CadError::invalid_args(
            "PDF placement table does not match page content",
        ));
    }
    // A compact JSON record is [leaf,[outer,...,inner]]. Bound each allocation
    // by the maximum decimal width of the IDs and the kernel expansion depth.
    const MAX_ROW: usize = (u128::MAX.ilog10() as usize + 2) * (crate::MAX_BLOCK_DEPTH + 1) + 4;
    let mut parents = HashMap::new();
    for row in std::str::from_utf8(&rows).map_err(|_| invalid())?.lines() {
        if paths.len() >= budget || row.len() > MAX_ROW {
            return Err(invalid());
        }
        let (leaf, path): (u128, Vec<u128>) = serde_json::from_str(row).map_err(|_| invalid())?;
        if leaf == 0 || path.is_empty() || path.len() > crate::MAX_BLOCK_DEPTH {
            return Err(invalid());
        }
        let mut parent = 0;
        for &id in &path {
            if id == 0
                || parents.insert(id, parent).is_some_and(|old| old != parent)
                || parents.len() > budget
            {
                return Err(invalid());
            }
            parent = id;
        }
        if paths.insert(leaf, path).is_some() {
            return Err(invalid());
        }
    }
    if paths.is_empty() {
        return Err(invalid());
    }
    Ok(paths)
}
