//! SVG emission, isolated PNG rasterization, and OSM verification overlays.
//!
//! - [`rasterize`] renders SVG documents to 24-bit RGB and encodes 435-DPI
//!   PNGs using only the locked font bytes.
//! - [`verify`] stitches cached OSM raster tiles, crops to the exact viewport
//!   with bilinear interpolation, and blends 50/50 verification overlays.
//!
//! Internal submodule `svg_emit` serializes processed geometry and layout into
//! the 1200x1200 vector SVG.

pub mod rasterize;
pub(crate) mod svg_emit;
pub mod verify;
