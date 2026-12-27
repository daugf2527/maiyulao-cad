//! Provenance of a painted primitive, scoped to its exporting document.
//! Never encode an external identity as a local CAD handle (group 1005).
use acadrust::{
    entities::EntityCommon,
    tables::AppId,
    xdata::{ExtendedDataRecord, XDataValue},
    CadDocument,
};

pub const APP: &str = "MAIYULAO_ORIGIN_V1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, serde::Serialize)]
pub struct PaintOrigin {
    pub kind: &'static str,
    #[serde(serialize_with = "serialize_instance")]
    pub instance: u128,
    pub part: u32,
}

impl<'de> serde::Deserialize<'de> for PaintOrigin {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Fields {
            kind: String,
            instance: String,
            part: u32,
        }
        let fields = Fields::deserialize(d)?;
        Self::parse(
            fields.kind.as_bytes(),
            fields.instance.as_bytes(),
            format!("{:08x}", fields.part).as_bytes(),
        )
        .ok_or_else(|| serde::de::Error::custom("invalid PDF paint origin"))
    }
}

fn serialize_instance<S: serde::Serializer>(value: &u128, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(&format_args!("{value:032x}"))
}

// Closed vocabulary for V1. Never intern untrusted names or infer a type
// from a substring. Quantity policy lives separately in quantity::classify.
const KINDS: &[&str] = &[
    "LINE",
    "LWPOLYLINE",
    "POLYLINE",
    "ARC",
    "CIRCLE",
    "ELLIPSE",
    "SPLINE",
    "DIMENSION",
    "HATCH",
    "MTEXT",
    "TEXT",
    "INSERT",
    "ATTRIB",
    "ATTDEF",
    "MULTILEADER",
    "LEADER",
    "ACAD_TABLE",
    "POINT",
    "XLINE",
    "RAY",
    "SOLID",
    "3DFACE",
    "3DSOLID",
    "ACAD_PROXY_ENTITY",
    "BODY",
    "DRAWINGVIEW",
    "HELIX",
    "IMAGE",
    "MESH",
    "MLINE",
    "OLE2FRAME",
    "POLYFACE",
    "POLYGONMESH",
    "REGION",
    "SECTIONLINE",
    "SHAPE",
    "SURFACE",
    "TOLERANCE",
    "UNDERLAY",
    "VERTEX",
    "VIEWPORT",
    "WIPEOUT",
    "OTHER",
    "UNKNOWN",
];

impl PaintOrigin {
    pub fn parse(kind: &[u8], instance: &[u8], part: &[u8]) -> Option<Self> {
        if instance.len() != 32
            || part.len() != 8
            || !instance.iter().chain(part).all(u8::is_ascii_hexdigit)
        {
            return None;
        }
        let kind = KINDS.iter().copied().find(|name| name.as_bytes() == kind)?;
        let instance = u128::from_str_radix(std::str::from_utf8(instance).ok()?, 16).ok()?;
        let part = u32::from_str_radix(std::str::from_utf8(part).ok()?, 16).ok()?;
        (instance != 0).then_some(Self {
            kind,
            instance,
            part,
        })
    }
}

pub fn register(doc: &mut CadDocument) -> acadrust::Result<()> {
    if !doc.app_ids.contains(APP) {
        let mut app = AppId::new(APP);
        app.handle = doc.allocate_handle();
        doc.app_ids.add(app)?;
    }
    Ok(())
}

/// Called on newly materialized entities, before their first write.
pub fn attach(common: &mut EntityCommon, origin: PaintOrigin) {
    let mut record = ExtendedDataRecord::new(APP);
    record.add_value(XDataValue::String(origin.kind.to_owned()));
    record.add_value(XDataValue::String(format!("{:032x}", origin.instance)));
    record.add_value(XDataValue::String(format!("{:08x}", origin.part)));
    common.extended_data.upsert_record(record);
}

pub fn saved(common: &EntityCommon) -> Option<PaintOrigin> {
    use XDataValue::String as S;
    let record = common.extended_data.get_record(APP)?;
    let [S(kind), S(instance), S(part)] = record.values.as_slice() else {
        return None;
    };
    PaintOrigin::parse(kind.as_bytes(), instance.as_bytes(), part.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_roundtrips_and_rejects_ambiguous_fields() {
        let mut common = EntityCommon::new();
        assert_eq!(saved(&common), None);
        for &kind in KINDS {
            let origin = PaintOrigin {
                kind,
                instance: u128::MAX,
                part: u32::MAX,
            };
            attach(&mut common, origin);
            assert_eq!(saved(&common), Some(origin));
        }
        let id = b"00000000000000000000000000000001";
        assert!(PaintOrigin::parse(b"LINE", id, b"00000000").is_some());
        assert!(PaintOrigin::parse(b"NOT_LINE", id, b"00000000").is_none());
        assert!(PaintOrigin::parse(b"LINE", &[b'0'; 32], b"00000000").is_none());
        assert!(PaintOrigin::parse(b"LINE", id, b"+0000000").is_none());
        assert!(PaintOrigin::parse(b"LINE", &id[1..], b"00000000").is_none());
    }
}
