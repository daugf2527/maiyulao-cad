//! Single-source-of-truth leaf entity geometry extraction layer (`entity_geom`).
//!
//! Pure, domain-agnostic projections for all 6 canonical entity families:
//! conics (`CIRCLE`/`ARC`/`ELLIPSE`), planar solid fills & masks (`SOLID`/`WIPEOUT`/`3DFACE`),
//! linear/polyline geometry (`LINE`/`LWPOLYLINE`/`POLYLINE2D`/`POLYLINE3D`/`LEADER`),
//! structured `HATCH` boundary/pattern metadata, `MULTILEADER` roots/landings/arrowheads,
//! and `DIMENSION` definition points, `DimStyle`/`DSTYLE` scale factors, and `*D` graphics.

pub mod conic;
pub mod dimension;
pub mod hatch;
pub mod leader;
pub mod polyline;
pub mod solid_mask;
