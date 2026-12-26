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
