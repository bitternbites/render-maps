//! Integer-grid tile clipping, cross-tile polygon union, and viewport clipping.
//!
//! Clips each tile polygon to its exact `[0, NORM_EXTENT]` tile box using
//! `i_overlay`, unions adjacent tiles in the shared relative integer grid while
//! preserving interior holes, projects to viewport pixels, and filters out
//! sliver polygons below the minimum area threshold.

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay::{Overlay, ShapeType};
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::i_float::int::point::IntPoint;

use crate::map::classify::TilePolygon;
use crate::map::projection::{TileGridSpan, Viewport};
use crate::style::NORM_EXTENT;

use super::smooth::smooth_closed_ring;
use super::{SmoothPolygon, CLIP_MAX, CLIP_MIN, CLIP_SCALE};

// ============================================================================
// Polygon integer-grid clipping, cross-tile union & viewport clipping
// ============================================================================

fn ring_to_int_path(pts: &[(i32, i32)]) -> Vec<IntPoint> {
    let mut out: Vec<IntPoint> = pts.iter().map(|&(x, y)| IntPoint::new(x, y)).collect();
    if out.len() >= 2 && out.first() == out.last() {
        out.pop();
    }
    out
}

fn tile_box_path(rel_tx: i32, rel_ty: i32) -> Vec<IntPoint> {
    let x0 = rel_tx * NORM_EXTENT;
    let y0 = rel_ty * NORM_EXTENT;
    let x1 = x0 + NORM_EXTENT;
    let y1 = y0 + NORM_EXTENT;
    vec![
        IntPoint::new(x0, y0),
        IntPoint::new(x1, y0),
        IntPoint::new(x1, y1),
        IntPoint::new(x0, y1),
    ]
}

fn viewport_clip_box_scaled() -> Vec<IntPoint> {
    let lo = (CLIP_MIN * CLIP_SCALE).round() as i32;
    let hi = (CLIP_MAX * CLIP_SCALE).round() as i32;
    vec![
        IntPoint::new(lo, lo),
        IntPoint::new(hi, lo),
        IntPoint::new(hi, hi),
        IntPoint::new(lo, hi),
    ]
}

/// Clip each tile polygon to its exact integer tile box `[0, 4096]` and union all
/// polygons across tiles in the relative integer grid, preserving interior holes.
pub fn union_tile_polygons(polys: &[TilePolygon]) -> Vec<Vec<Vec<IntPoint>>> {
    if polys.is_empty() {
        return Vec::new();
    }

    let mut union_overlay = Overlay::new(polys.len().saturating_mul(16).max(64));
    let mut added_any = false;

    for poly in polys {
        let ext = ring_to_int_path(&poly.exterior);
        if ext.len() < 3 {
            continue;
        }
        let mut subject = Vec::with_capacity(1 + poly.interiors.len());
        subject.push(ext);
        for hole in &poly.interiors {
            let h = ring_to_int_path(hole);
            if h.len() >= 3 {
                subject.push(h);
            }
        }
        let clip = tile_box_path(poly.rel_tx, poly.rel_ty);
        let mut clip_ov = Overlay::new(subject.iter().map(|r| r.len()).sum::<usize>() + 4);
        for ring in &subject {
            clip_ov.add_path_iter(ring.iter().copied(), ShapeType::Subject);
        }
        clip_ov.add_path_iter(clip.iter().copied(), ShapeType::Clip);
        let clipped_shapes = clip_ov
            .into_graph(FillRule::EvenOdd)
            .extract_shapes(OverlayRule::Intersect);

        for shape in clipped_shapes {
            for contour in shape {
                if contour.len() >= 3 {
                    union_overlay.add_path_iter(contour.iter().copied(), ShapeType::Subject);
                    added_any = true;
                }
            }
        }
    }

    if !added_any {
        return Vec::new();
    }

    union_overlay
        .into_graph(FillRule::NonZero)
        .extract_shapes(OverlayRule::Union)
}

fn shoelace_area(pts: &[(f64, f64)]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..pts.len() {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % pts.len()];
        sum += x1 * y2 - x2 * y1;
    }
    0.5 * sum.abs()
}

fn bbox_intersects_clip(pts: &[(f64, f64)]) -> bool {
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &(x, y) in pts {
        if x < min_x {
            min_x = x;
        }
        if x > max_x {
            max_x = x;
        }
        if y < min_y {
            min_y = y;
        }
        if y > max_y {
            max_y = y;
        }
    }
    max_x >= CLIP_MIN && min_x <= CLIP_MAX && max_y >= CLIP_MIN && min_y <= CLIP_MAX
}

fn clip_f64_shape_to_viewport(rings: &[Vec<(f64, f64)>]) -> Vec<Vec<Vec<(f64, f64)>>> {
    if rings.is_empty() {
        return Vec::new();
    }
    let total_pts: usize = rings.iter().map(|r| r.len()).sum();
    let mut ov = Overlay::new(total_pts + 4);
    for ring in rings {
        let ip: Vec<IntPoint> = ring
            .iter()
            .map(|&(x, y)| {
                IntPoint::new(
                    (x * CLIP_SCALE).round() as i32,
                    (y * CLIP_SCALE).round() as i32,
                )
            })
            .collect();
        if ip.len() >= 3 {
            ov.add_path_iter(ip.iter().copied(), ShapeType::Subject);
        }
    }
    ov.add_path_iter(viewport_clip_box_scaled().into_iter(), ShapeType::Clip);
    let shapes = ov
        .into_graph(FillRule::EvenOdd)
        .extract_shapes(OverlayRule::Intersect);

    shapes
        .into_iter()
        .map(|shape| {
            shape
                .into_iter()
                .map(|contour| {
                    contour
                        .into_iter()
                        .map(|p| {
                            (
                                ((p.x as f64) / CLIP_SCALE).clamp(CLIP_MIN, CLIP_MAX),
                                ((p.y as f64) / CLIP_SCALE).clamp(CLIP_MIN, CLIP_MAX),
                            )
                        })
                        .collect()
                })
                .collect()
        })
        .collect()
}

pub(super) fn process_polygon_group(
    polys: &[TilePolygon],
    vp: &Viewport,
    grid: &TileGridSpan,
    min_area_px2: f64,
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
    fallback_count: &mut usize,
) -> Vec<SmoothPolygon> {
    let unioned = union_tile_polygons(polys);
    let mut out = Vec::new();

    for shape in unioned {
        let projected: Vec<Vec<(f64, f64)>> = shape
            .into_iter()
            .filter_map(|contour| {
                let pts: Vec<(f64, f64)> = contour
                    .into_iter()
                    .map(|p| vp.grid_int_to_viewport_px(grid, p.x as f64, p.y as f64))
                    .collect();
                (pts.len() >= 3).then_some(pts)
            })
            .collect();
        if projected.is_empty() {
            continue;
        }
        if !bbox_intersects_clip(&projected[0]) {
            continue;
        }
        let area = shoelace_area(&projected[0]);
        if area < min_area_px2 {
            continue;
        }

        let clipped_shapes = clip_f64_shape_to_viewport(&projected);
        for cshape in clipped_shapes {
            if cshape.is_empty() || shoelace_area(&cshape[0]) < min_area_px2 * 0.25 {
                continue;
            }
            let mut smooth_rings = Vec::with_capacity(cshape.len());
            for (idx, ring) in cshape.into_iter().enumerate() {
                if ring.len() < 3 {
                    continue;
                }
                if idx > 0 && shoelace_area(&ring) < 12.0 {
                    continue;
                }
                if let Some(sp) = smooth_closed_ring(&ring, rdp_eps, drift_samples, fallback_count)
                {
                    smooth_rings.push(sp);
                }
            }
            if !smooth_rings.is_empty() {
                out.push(SmoothPolygon {
                    rings: smooth_rings,
                });
            }
        }
    }
    out
}
