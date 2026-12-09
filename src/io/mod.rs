//! Input parsing, local cache storage, and upstream tile and font fetching.
//!
//! - [`input`] parses Google Maps `?q=loc:<lat>,<lon>` URLs and output stems.
//! - [`cache`] defines the XDG cache directory layout and atomic file staging.
//! - [`fetch`] downloads MVT tiles, OSM raster tiles, and the pinned CJK font
//!   with concurrency limits, retries, and SHA-256 verification.

pub mod cache;
pub mod fetch;
pub mod input;
