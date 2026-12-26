//! Keep provenance inside marked content, independent of OCG display names.
use cad_kernel::origin::PaintOrigin;
use hayro_interpret::hayro_syntax::object::{Dict, Name};
use lopdf::{
    content::{Content, Operation},
    dictionary, Object,
};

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

use crate::CadError;
use hayro_interpret::hayro_syntax::{
    object::{Array, MaybeRef, Object as PdfObject},
    page::Page,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use xxhash_rust::xxh3::Xxh3;

const PLACEMENTS: &[u8] = b"MaiyulaoPlacementsV1";
pub(crate) type Placements = HashMap<u128, Arc<[u128]>>;

// A change detector, not a signature. Include the exact decoded page stream
// and the ordered, length-delimited rows. Never store a copy of the drawing.
fn page_hash(bytes: &[u8]) -> Xxh3 {
    let mut hash = Xxh3::new();
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
    hash
}

fn hash_row(hash: &mut Xxh3, leaf: u128, path: &[u128]) {
    hash.update(&leaf.to_le_bytes());
    hash.update(&(path.len() as u64).to_le_bytes());
    for id in path {
        hash.update(&id.to_le_bytes());
    }
}

pub(crate) fn write_placements(
    page: &mut lopdf::Dictionary,
    bytes: &[u8],
    paths: &Placements,
    instances: impl Iterator<Item = u128>,
) {
    let name = |id: u128| Object::Name(format!("{id:032x}").into_bytes());
    let mut seen = HashSet::new();
    let mut hash = page_hash(bytes);
    let mut rows = Vec::new();
    for leaf in instances {
        let Some(path) = paths.get(&leaf) else {
            continue;
        };
        if seen.insert(leaf) {
            hash_row(&mut hash, leaf, path);
            rows.push(Object::Array(
                std::iter::once(leaf)
                    .chain(path.iter().copied())
                    .map(name)
                    .collect(),
            ));
        }
    }
    if !rows.is_empty() {
        page.set(
            PLACEMENTS,
            dictionary! {"Content" => name(hash.digest128()), "Paths" => rows},
        );
    }
}

fn invalid() -> CadError {
    CadError::invalid_args("Invalid PDF placement hierarchy")
}

fn read_id(n: Name<'_>) -> Result<u128, CadError> {
    let bytes = n.as_ref();
    if bytes.len() != 32 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid());
    }
    u128::from_str_radix(n.as_str(), 16).map_err(|_| invalid())
}

pub(crate) fn read_placements(
    page: &Page<'_>,
    budget: usize,
) -> Result<HashMap<u128, Vec<u128>>, CadError> {
    let mut paths = HashMap::new();
    if !page.raw().contains_key(PLACEMENTS) {
        return Ok(paths);
    }
    let table = page.raw().get::<Dict<'_>>(PLACEMENTS).ok_or_else(invalid)?;
    let rows = table.get::<Array<'_>>(b"Paths").ok_or_else(invalid)?;
    let check = read_id(table.get::<Name<'_>>(b"Content").ok_or_else(invalid)?)?;
    let mut hash = page_hash(page.page_stream().ok_or_else(invalid)?);
    let mut parents = HashMap::new();
    for item in rows.raw_iter() {
        let MaybeRef::NotRef(PdfObject::Array(row)) = item else {
            return Err(invalid());
        };
        if paths.len() >= budget {
            return Err(invalid());
        }
        let mut ids = row.raw_iter().map(|item| match item {
            MaybeRef::NotRef(PdfObject::Name(n)) => read_id(n),
            _ => Err(invalid()),
        });
        let leaf = ids.next().ok_or_else(invalid)??;
        let mut path = Vec::new();
        let mut parent = 0;
        for id in ids {
            let id = id?;
            if id == 0
                || path.len() >= crate::MAX_BLOCK_DEPTH
                || parents.insert(id, parent).is_some_and(|old| old != parent)
                || parents.len() > budget
            {
                return Err(invalid());
            }
            path.push(id);
            parent = id;
        }
        if leaf == 0 || path.is_empty() {
            return Err(invalid());
        }
        hash_row(&mut hash, leaf, &path);
        if paths.insert(leaf, path).is_some() {
            return Err(invalid());
        }
    }
    if paths.is_empty() || hash.digest128() != check {
        return Err(CadError::invalid_args(
            "PDF placement table does not match page content",
        ));
    }
    Ok(paths)
}
