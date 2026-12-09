//! Map projection, MVT decoding, feature classification, geometry, and layout.
//!
//! - [`projection`] converts between WGS84 coordinates, Web Mercator world
//!   pixels, viewport pixels, and tile grids.
//! - [`geometry`] merges polygons across tile seams, stitches polylines,
//!   clips to the viewport, and smooths curves with bounded drift.
//! - [`layout`] places labels and landmark badges without overlaps.
//!
//! Internal submodules (`mvt` and `classify`) handle vector tile decoding and
//! semantic styling buckets.

pub(crate) mod classify;
pub mod geometry;
pub mod layout;
pub(crate) mod mvt;
pub mod projection;
