//! File-backed compiler calls use the same region projection as the CLI.
use super::parse_bbox_opt;
use crate::command_dispatch::{resolve_bbox_or_norm_coords, resolve_measure_norm_layout};
use crate::CadError;
use serde_json::{Map, Value};

/// Retain normalized coordinates until the actual layout is known. In particular,
/// the members of an all-layout query need not share a coordinate system.
pub(super) struct Region<'a> {
    path: &'a str,
    auto_rotate: bool,
    bbox: Option<[f64; 4]>,
    norm: Option<[f64; 4]>,
}

impl<'a> Region<'a> {
    pub(super) fn parse(
        path: &'a str,
        opts: Option<&Map<String, Value>>,
        auto_rotate: bool,
    ) -> Result<Self, CadError> {
        let get = |key: &str| opts.and_then(|o| o.get(key));
        let bbox = parse_bbox_opt(get("bbox")).map_err(CadError::from)?;
        let norm = parse_bbox_opt(get("norm")).map_err(|_| {
            CadError::invalid_args("norm requires four finite numbers in an array or comma-separated string")
        })?;
        Ok(Self { path, auto_rotate, bbox, norm })
    }

    pub(super) fn specified(&self) -> bool {
        self.bbox.is_some() || self.norm.is_some()
    }

    pub(super) fn bounds(&self, layout: &str) -> Result<Option<[f64; 4]>, CadError> {
        resolve_bbox_or_norm_coords(
            self.path,
            layout,
            self.auto_rotate,
            self.bbox.map(Into::into),
            self.norm.map(Into::into),
            true,
        )
        .map(|bounds| bounds.map(Into::into))
    }

    /// Measure and audit can select Model even when a query selects a paper layout.
    pub(super) fn measurement(&self, layout: &str) -> Result<Option<[f64; 4]>, CadError> {
        // An explicit world bbox takes precedence, as it does on the CLI.
        if self.bbox.is_some() || self.norm.is_none() {
            return Ok(self.bbox);
        }
        if layout.eq_ignore_ascii_case("all") {
            return Err(CadError::invalid_args(
                "audit with norm requires a single layout in a script",
            ));
        }
        let (active, _) = resolve_measure_norm_layout(self.path, layout)?;
        self.bounds(&active)
    }
}
