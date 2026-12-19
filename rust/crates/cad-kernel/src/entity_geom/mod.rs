//! Single-source-of-truth leaf entity geometry extraction layer (`entity_geom`).
//!
//! Pure, domain-agnostic projections for conics (`CIRCLE`/`ARC`/`ELLIPSE`), planar solid
//! fills & masks (`SOLID`/`WIPEOUT`/`3DFACE`), linear/polyline geometry
//! (`LINE`/`LWPOLYLINE`/`POLYLINE2D`/`POLYLINE3D`/`LEADER`), and structured `HATCH`
//! boundary/pattern metadata.

pub mod conic;
pub mod hatch;
pub mod polyline;
pub mod solid_mask;
