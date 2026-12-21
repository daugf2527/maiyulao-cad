//! Single-source-of-truth leaf entity geometry extraction layer (`entity_geom`).
//!
//! Eliminates parallel `match EntityType::*` decoding across `geometry_core`,
//! `dimensions_scale`, `scene_ir`, `rich_ir`, and `domains/*` so bounding boxes,
//! cursor anchors, query structures, and render primitives are mathematically conserved.

pub mod conic;
pub mod dimension;
pub mod hatch;
pub mod leader;
pub mod polyline;
pub mod solid_mask;
