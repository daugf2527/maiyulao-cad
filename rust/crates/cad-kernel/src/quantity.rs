//! Quantity rules for canonical DXF names, independent of visibility and plotting.
//! A painted fragment can retain the type of the CAD object that produced it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Linear,
    Projected,
    MeshExtent,
    DisplayExtent,
    Region,
    Multiline,
    Hatch,
    Excluded,
    OtherGeometry,
}

pub fn classify(kind: &str) -> Class {
    use Class::*;
    match kind {
        "DIMENSION" | "LEADER" | "MLEADER" | "MULTILEADER" | "ACAD_TABLE" | "SOLID" | "3DFACE"
        | "WIPEOUT" | "RAY" | "XLINE" | "TEXT" | "MTEXT" | "ATTRIB" | "ATTDEF" | "POINT"
        | "STITCHED_TOKEN" => Excluded,
        "HATCH" => Hatch,
        "REGION" => Region,
        "3DSOLID" | "BODY" | "SURFACE" => Projected,
        // Scene IR exposes only bounds or an anchor for these types.
        // A printed mesh grid or image frame is not a native measured edge.
        "MESH" | "POLYFACE" | "POLYGONMESH" => MeshExtent,
        "SHAPE" | "TOLERANCE" | "IMAGE" | "UNDERLAY" | "OLE2FRAME" => DisplayExtent,
        "MLINE" => Multiline,
        "LINE" | "ARC" | "CIRCLE" | "ELLIPSE" | "SPLINE" | "LWPOLYLINE" | "POLYLINE" => Linear,
        _ => OtherGeometry,
    }
}

impl Class {
    /// A hatch contributes its filled area, never the length of its pattern.
    pub fn excludes_strokes(self) -> bool {
        matches!(self, Self::Excluded | Self::Hatch)
    }

    pub fn painted(self) -> Self {
        match self {
            Self::MeshExtent | Self::DisplayExtent => Self::Excluded,
            other => other,
        }
    }

    /// A source can restrict area eligibility but cannot supply absent geometry.
    pub fn area_candidate(self, source: Option<Self>) -> bool {
        match self {
            Self::Linear | Self::Region => {
                matches!(source, None | Some(Self::Linear | Self::Region))
            }
            Self::Hatch => matches!(source, None | Some(Self::Hatch)),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn painted_strokes_cannot_turn_annotation_or_fill_into_contours() {
        let line = classify("LINE");
        for kind in [
            "DIMENSION",
            "LEADER",
            "MLEADER",
            "MULTILEADER",
            "ACAD_TABLE",
            "RAY",
            "XLINE",
            "TEXT",
            "MTEXT",
            "ATTRIB",
            "ATTDEF",
            "POINT",
            "SOLID",
            "3DFACE",
            "WIPEOUT",
            "HATCH",
        ] {
            let source = classify(kind);
            assert!(source.excludes_strokes(), "{kind}");
            assert!(!line.area_candidate(Some(source)), "{kind}");
        }
        for kind in [
            "MESH",
            "POLYFACE",
            "POLYGONMESH",
            "SHAPE",
            "TOLERANCE",
            "IMAGE",
            "UNDERLAY",
            "OLE2FRAME",
        ] {
            assert!(classify(kind).painted().excludes_strokes(), "{kind}");
        }
        assert_eq!(classify("3DSOLID").painted(), Class::Projected);
        assert!(line.area_candidate(None));
        assert!(line.area_candidate(Some(classify("REGION"))));
        assert!(!line.area_candidate(Some(classify("MLINE"))));
        assert!(!classify("CONTEXT").excludes_strokes());
        let hatch = classify("HATCH");
        assert!(hatch.area_candidate(None));
        assert!(hatch.area_candidate(Some(hatch)));
        assert!(!hatch.area_candidate(Some(classify("DIMENSION"))));
    }
}
