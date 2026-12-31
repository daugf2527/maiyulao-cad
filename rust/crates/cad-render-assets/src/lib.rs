//! `cad-render-assets` (Layer 1): Pure-Rust CAD rendering asset decoders.
//!
//! - [`ctb`]: AutoCAD `.ctb` / `.stb` plot style table adapter with 16 MiB zlib-bomb pre-guard.
//! - [`lazy_font`]: Zero-copy, on-demand OpenType/TrueType/TTC font loader & analytical rasterizer
//!   sharing backing bytes with `krilla` PDF export.

pub mod ctb;
pub mod lazy_font;
