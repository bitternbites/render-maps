//! Cross-tile merging, viewport clipping, and drift-bounded curve smoothing.
//!
//! Converts classified integer-grid tile features into viewport-space
//! [`SmoothPath`] and [`SmoothPolygon`] primitives ready for SVG emission:
//!
//! - Polygons are clipped to tile bounds, unioned across seams via
//!   [`union_tile_polygons`], and clipped to the viewport with a bleed margin.
//! - Roads and waterways are stitched across tile seams via
//!   [`stitch_tile_lines`] and smoothed with drift-bounded Catmull-Rom cubics.
//! - Transit lines collapse parallel dual tracks into straight RDP centerlines.
//!
//! Smoothing deviation is tracked in [`DriftMetrics`].

mod polygon;
mod smooth;
mod stitch;
mod transit;

use std::collections::BTreeMap;

use crate::map::classify::{ClassifiedFeatures, NaturalZoneKind, RoadKind, TileLine, WaterwayKind};
use crate::map::projection::{TileGridSpan, Viewport};
use crate::style::{
    CANVAS_PX, CLIP_MARGIN_PX, MIN_NATURAL_AREA_PX2, MIN_WATER_AREA_PX2, RDP_HARD_EPS_PX,
    RDP_NATURAL_EPS_PX,
};

pub use polygon::union_tile_polygons;
pub use stitch::stitch_tile_lines;
pub use transit::transit_path_midpoint;

use polygon::process_polygon_group;
use smooth::smooth_open_polyline;
use stitch::clip_polyline_to_box;
use transit::process_transit_lines;

const CLIP_MIN: f64 = -CLIP_MARGIN_PX;
const CLIP_MAX: f64 = (CANVAS_PX as f64) + CLIP_MARGIN_PX;
const CLIP_SCALE: f64 = 100.0;
const STITCH_DIST_PX: f64 = 1.5;
const STITCH_COS_LIMIT: f64 = std::f64::consts::FRAC_1_SQRT_2; // cos(45 deg)

#[derive(Debug, Clone, PartialEq)]
pub enum PathSegment {
    LineTo(f64, f64),
    CubicTo {
        c1: (f64, f64),
        c2: (f64, f64),
        end: (f64, f64),
    },
}

#[derive(Debug, Clone)]
pub struct SmoothPath {
    pub start: (f64, f64),
    pub segments: Vec<PathSegment>,
    pub closed: bool,
}

/// A compound polygon shape: `[0]` is exterior ring, `[1..]` are interior hole rings.
#[derive(Debug, Clone)]
pub struct SmoothPolygon {
    pub rings: Vec<SmoothPath>,
}

/// A deduplicated transit centerline paired with its resolved muted stroke color.
#[derive(Debug, Clone)]
pub struct TransitPath {
    pub path: SmoothPath,
    pub color: String,
}

#[derive(Debug, Clone, Default)]
pub struct DriftMetrics {
    pub max_px: f64,
    pub p95_px: f64,
    pub max_meters: f64,
    pub sample_count: usize,
    pub fallback_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ProcessedGeometry {
    pub natural_zones: BTreeMap<NaturalZoneKind, Vec<SmoothPolygon>>,
    pub water_areas: Vec<SmoothPolygon>,
    pub waterways: BTreeMap<WaterwayKind, Vec<SmoothPath>>,
    pub roads: BTreeMap<RoadKind, Vec<SmoothPath>>,
    pub transit: Vec<TransitPath>,
    pub drift: DriftMetrics,
}

fn process_line_group(
    lines: &[TileLine],
    vp: &Viewport,
    grid: &TileGridSpan,
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
    fallback_count: &mut usize,
) -> Vec<SmoothPath> {
    let stitched = stitch_tile_lines(lines, vp, grid);
    let mut out = Vec::new();
    for line in stitched {
        for piece in clip_polyline_to_box(&line, CLIP_MIN, CLIP_MIN, CLIP_MAX, CLIP_MAX) {
            if let Some(sp) = smooth_open_polyline(&piece, rdp_eps, drift_samples, fallback_count) {
                out.push(sp);
            }
        }
    }
    out
}

/// Process all classified features into viewport-clipped, cross-tile merged/stitched,
/// drift-bounded smooth SVG geometries with full drift diagnostics.
pub fn build_geometry(
    classified: &ClassifiedFeatures,
    vp: &Viewport,
    grid: &TileGridSpan,
) -> ProcessedGeometry {
    let mut out = ProcessedGeometry::default();
    let mut drift_samples = Vec::new();
    let mut fallback_count = 0usize;

    for (&kind, polys) in &classified.natural_zones {
        let processed = process_polygon_group(
            polys,
            vp,
            grid,
            MIN_NATURAL_AREA_PX2,
            RDP_NATURAL_EPS_PX,
            &mut drift_samples,
            &mut fallback_count,
        );
        if !processed.is_empty() {
            out.natural_zones.insert(kind, processed);
        }
    }

    out.water_areas = process_polygon_group(
        &classified.water_areas,
        vp,
        grid,
        MIN_WATER_AREA_PX2,
        RDP_HARD_EPS_PX,
        &mut drift_samples,
        &mut fallback_count,
    );

    for (&kind, lines) in &classified.waterways {
        let processed = process_line_group(
            lines,
            vp,
            grid,
            RDP_HARD_EPS_PX,
            &mut drift_samples,
            &mut fallback_count,
        );
        if !processed.is_empty() {
            out.waterways.insert(kind, processed);
        }
    }

    for (&kind, lines) in &classified.roads {
        let processed = process_line_group(
            lines,
            vp,
            grid,
            RDP_HARD_EPS_PX,
            &mut drift_samples,
            &mut fallback_count,
        );
        if !processed.is_empty() {
            out.roads.insert(kind, processed);
        }
    }

    out.transit = process_transit_lines(
        &classified.transit,
        vp,
        grid,
        RDP_HARD_EPS_PX,
        &mut drift_samples,
    );

    drift_samples.sort_by(|a, b| a.total_cmp(b));
    let max_px = drift_samples.last().copied().unwrap_or(0.0);
    let p95_px = if drift_samples.is_empty() {
        0.0
    } else {
        drift_samples[((drift_samples.len() - 1) * 95) / 100]
    };
    let meters_per_px =
        156543.03392 * vp.center.lat.to_radians().cos() / ((1u64 << vp.zoom) as f64);
    out.drift = DriftMetrics {
        max_px,
        p95_px,
        max_meters: max_px * meters_per_px,
        sample_count: drift_samples.len(),
        fallback_count,
    };

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::input::Coord;
    use crate::map::classify::{LineStitchKey, TilePolygon};
    use crate::style::MAX_SMOOTH_DRIFT_PX;

    #[test]
    fn polygon_union_preserves_interior_island_hole() {
        // Two adjacent tiles forming a river with a sandbar hole inside tile 0.
        let tile0 = TilePolygon {
            rel_tx: 0,
            rel_ty: 0,
            exterior: vec![(0, 500), (4096, 500), (4096, 3500), (0, 3500), (0, 500)],
            interiors: vec![vec![
                (1000, 1500),
                (1000, 2500),
                (2000, 2500),
                (2000, 1500),
                (1000, 1500),
            ]],
        };
        let tile1 = TilePolygon {
            rel_tx: 1,
            rel_ty: 0,
            exterior: vec![
                (4096, 500),
                (8192, 500),
                (8192, 3500),
                (4096, 3500),
                (4096, 500),
            ],
            interiors: vec![],
        };

        let unioned = union_tile_polygons(&[tile0, tile1]);
        assert_eq!(
            unioned.len(),
            1,
            "two touching tiles should merge into 1 shape"
        );
        assert_eq!(
            unioned[0].len(),
            2,
            "merged shape must retain 1 exterior + 1 interior hole"
        );
    }

    #[test]
    fn degree2_stitching_merges_continuous_line_and_skips_t_junction() {
        let vp = Viewport::new(
            Coord {
                lat: 25.0,
                lon: 121.5,
            },
            15,
        );
        let grid = vp.mvt_grid(128.0);
        let key = LineStitchKey {
            layer: "transportation".into(),
            class: "primary".into(),
            subclass: String::new(),
            brunnel: String::new(),
        };

        // Clean degree-2 crossing at x = 4096, y = 2000
        let clean_a = TileLine {
            rel_tx: 0,
            rel_ty: 0,
            key: key.clone(),
            points: vec![(1000, 2000), (4096, 2000)],
        };
        let clean_b = TileLine {
            rel_tx: 1,
            rel_ty: 0,
            key: key.clone(),
            points: vec![(4096, 2000), (7000, 2000)],
        };
        let merged = stitch_tile_lines(&[clean_a, clean_b], &vp, &grid);
        assert_eq!(
            merged.len(),
            1,
            "degree-2 boundary crossing must stitch into 1 line"
        );

        // T-junction at x = 4096, y = 2000 (degree 3) must NOT stitch
        let t_a = TileLine {
            rel_tx: 0,
            rel_ty: 0,
            key: key.clone(),
            points: vec![(1000, 2000), (4096, 2000)],
        };
        let t_b = TileLine {
            rel_tx: 1,
            rel_ty: 0,
            key: key.clone(),
            points: vec![(4096, 2000), (7000, 2000)],
        };
        let t_c = TileLine {
            rel_tx: 1,
            rel_ty: 0,
            key,
            points: vec![(4096, 2000), (4096, 3500)],
        };
        let t_res = stitch_tile_lines(&[t_a, t_b, t_c], &vp, &grid);
        assert_eq!(
            t_res.len(),
            3,
            "T-junction (degree 3) must remain unstitched"
        );
    }

    #[test]
    fn bounded_smoothing_never_exceeds_drift_limit() {
        // Sharp hairpin polyline that would overshoot with unbounded Catmull-Rom
        let raw = vec![
            (100.0, 100.0),
            (300.0, 100.0),
            (302.0, 102.0),
            (300.0, 104.0),
            (100.0, 104.0),
        ];
        let mut samples = Vec::new();
        let mut fallbacks = 0;
        let sp = smooth_open_polyline(&raw, 1.0, &mut samples, &mut fallbacks).unwrap();
        assert!(!sp.segments.is_empty());
        for &d in &samples {
            assert!(
                d <= MAX_SMOOTH_DRIFT_PX,
                "drift {d} exceeded MAX_SMOOTH_DRIFT_PX ({MAX_SMOOTH_DRIFT_PX})"
            );
        }
    }

    #[test]
    fn viewport_clip_bounds_all_emitted_coords() {
        let line = vec![(-500.0, 600.0), (600.0, 600.0), (2000.0, 600.0)];
        let pieces = clip_polyline_to_box(&line, CLIP_MIN, CLIP_MIN, CLIP_MAX, CLIP_MAX);
        assert_eq!(pieces.len(), 1);
        for &(x, y) in &pieces[0] {
            assert!((CLIP_MIN..=CLIP_MAX).contains(&x), "x={x} out of clip box");
            assert!((CLIP_MIN..=CLIP_MAX).contains(&y), "y={y} out of clip box");
        }
    }
}
