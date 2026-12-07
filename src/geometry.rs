use std::collections::BTreeMap;

use geo::Simplify;
use geo_types::{Coord as GeoCoord, LineString};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay::Overlay;
use i_overlay::core::overlay::ShapeType;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::i_float::int::point::IntPoint;

use crate::classify::{
    ClassifiedFeatures, LineStitchKey, NaturalZoneKind, RoadKind, TileLine, TilePolygon,
    WaterwayKind,
};
use crate::projection::{TileGridSpan, Viewport};
use crate::style::{
    CANVAS_PX, CLIP_MARGIN_PX, MAX_SMOOTH_DRIFT_PX, MIN_NATURAL_AREA_PX2, MIN_WATER_AREA_PX2,
    NORM_EXTENT, RDP_HARD_EPS_PX, RDP_NATURAL_EPS_PX,
};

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
    pub transit: Vec<SmoothPath>,
    pub drift: DriftMetrics,
}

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

fn process_polygon_group(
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

// ============================================================================
// Polyline tile-boundary clipping, degree-2 cross-tile stitching & viewport clip
// ============================================================================

/// Clip a single segment `(p0, p1)` against axis-aligned box `[min_x, max_x] x [min_y, max_y]`.
fn liang_barsky_segment(
    p0: (f64, f64),
    p1: (f64, f64),
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> Option<((f64, f64), (f64, f64))> {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;

    let checks = [
        (-dx, p0.0 - min_x),
        (dx, max_x - p0.0),
        (-dy, p0.1 - min_y),
        (dy, max_y - p0.1),
    ];

    for (p, q) in checks {
        if p.abs() < 1e-12 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }

    let a = (
        (p0.0 + t0 * dx).clamp(min_x, max_x),
        (p0.1 + t0 * dy).clamp(min_y, max_y),
    );
    let b = (
        (p0.0 + t1 * dx).clamp(min_x, max_x),
        (p0.1 + t1 * dy).clamp(min_y, max_y),
    );
    Some((a, b))
}

fn clip_polyline_to_box(
    pts: &[(f64, f64)],
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
) -> Vec<Vec<(f64, f64)>> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut result: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();

    for win in pts.windows(2) {
        if let Some((a, b)) = liang_barsky_segment(win[0], win[1], min_x, min_y, max_x, max_y) {
            if (a.0 - b.0).hypot(a.1 - b.1) < 1e-6 {
                continue;
            }
            if let Some(&last) = current.last() {
                if (last.0 - a.0).hypot(last.1 - a.1) > 1e-4 {
                    if current.len() >= 2 {
                        result.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                    current.push(a);
                }
            } else {
                current.push(a);
            }
            current.push(b);
        } else if current.len() >= 2 {
            result.push(std::mem::take(&mut current));
        } else {
            current.clear();
        }
    }
    if current.len() >= 2 {
        result.push(current);
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileBoundary {
    Vertical(i32),   // grid x == k * NORM_EXTENT
    Horizontal(i32), // grid y == k * NORM_EXTENT
}

fn endpoint_boundary(pt_grid: (f64, f64), rel_tx: i32, rel_ty: i32) -> Option<TileBoundary> {
    let x0 = (rel_tx * NORM_EXTENT) as f64;
    let x1 = ((rel_tx + 1) * NORM_EXTENT) as f64;
    let y0 = (rel_ty * NORM_EXTENT) as f64;
    let y1 = ((rel_ty + 1) * NORM_EXTENT) as f64;
    const TOL: f64 = 1.5;
    if (pt_grid.0 - x0).abs() <= TOL {
        Some(TileBoundary::Vertical(rel_tx))
    } else if (pt_grid.0 - x1).abs() <= TOL {
        Some(TileBoundary::Vertical(rel_tx + 1))
    } else if (pt_grid.1 - y0).abs() <= TOL {
        Some(TileBoundary::Horizontal(rel_ty))
    } else if (pt_grid.1 - y1).abs() <= TOL {
        Some(TileBoundary::Horizontal(rel_ty + 1))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct ClippedSegment {
    key: LineStitchKey,
    pts_px: Vec<(f64, f64)>,
    start_tile: (i32, i32),
    end_tile: (i32, i32),
    start_boundary: Option<TileBoundary>,
    end_boundary: Option<TileBoundary>,
}

fn unit_vec(a: (f64, f64), b: (f64, f64)) -> Option<(f64, f64)> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = dx.hypot(dy);
    if len < 1e-6 {
        None
    } else {
        Some((dx / len, dy / len))
    }
}

/// Clip tile lines to exact tile interiors and stitch shared-boundary degree-2 endpoints
/// matching `(layer, class, subclass, brunnel)`, distance <= 1.5 px, and tangent angle <= 45 deg.
pub fn stitch_tile_lines(
    lines: &[TileLine],
    vp: &Viewport,
    grid: &TileGridSpan,
) -> Vec<Vec<(f64, f64)>> {
    let mut segs: Vec<ClippedSegment> = Vec::new();

    for tl in lines {
        let min_x = (tl.rel_tx * NORM_EXTENT) as f64;
        let min_y = (tl.rel_ty * NORM_EXTENT) as f64;
        let max_x = ((tl.rel_tx + 1) * NORM_EXTENT) as f64;
        let max_y = ((tl.rel_ty + 1) * NORM_EXTENT) as f64;
        let grid_pts: Vec<(f64, f64)> = tl
            .points
            .iter()
            .map(|&(gx, gy)| (gx as f64, gy as f64))
            .collect();

        for piece in clip_polyline_to_box(&grid_pts, min_x, min_y, max_x, max_y) {
            if piece.len() < 2 {
                continue;
            }
            let sb = endpoint_boundary(*piece.first().unwrap(), tl.rel_tx, tl.rel_ty);
            let eb = endpoint_boundary(*piece.last().unwrap(), tl.rel_tx, tl.rel_ty);
            let pts_px: Vec<(f64, f64)> = piece
                .into_iter()
                .map(|(gx, gy)| vp.grid_int_to_viewport_px(grid, gx, gy))
                .collect();
            segs.push(ClippedSegment {
                key: tl.key.clone(),
                pts_px,
                start_tile: (tl.rel_tx, tl.rel_ty),
                end_tile: (tl.rel_tx, tl.rel_ty),
                start_boundary: sb,
                end_boundary: eb,
            });
        }
    }

    if segs.len() <= 1 {
        return segs.into_iter().map(|s| s.pts_px).collect();
    }

    // Build spatial hash grid (cell = 2.0 px) over ALL endpoints in this layer to determine
    // exact topological degree (excluding T/X junctions where degree > 2).
    let mut all_endpoints: Vec<(usize, bool, (f64, f64))> = Vec::with_capacity(segs.len() * 2);
    let mut cell_map: BTreeMap<(i32, i32), Vec<usize>> = BTreeMap::new();
    for (i, s) in segs.iter().enumerate() {
        for (is_end, pt) in [
            (false, *s.pts_px.first().unwrap()),
            (true, *s.pts_px.last().unwrap()),
        ] {
            let idx = all_endpoints.len();
            all_endpoints.push((i, is_end, pt));
            let cx = (pt.0 / 2.0).floor() as i32;
            let cy = (pt.1 / 2.0).floor() as i32;
            cell_map.entry((cx, cy)).or_default().push(idx);
        }
    }

    let endpoint_degree = |pt: (f64, f64)| -> usize {
        let cx = (pt.0 / 2.0).floor() as i32;
        let cy = (pt.1 / 2.0).floor() as i32;
        let mut count = 0usize;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = cell_map.get(&(cx + dx, cy + dy)) {
                    for &ep_idx in bucket {
                        let other = all_endpoints[ep_idx].2;
                        if (pt.0 - other.0).hypot(pt.1 - other.1) <= STITCH_DIST_PX {
                            count += 1;
                        }
                    }
                }
            }
        }
        count
    };

    // Precompute which original endpoints have layer degree == 2.
    let mut start_deg2: Vec<bool> = Vec::with_capacity(segs.len());
    let mut end_deg2: Vec<bool> = Vec::with_capacity(segs.len());
    for s in &segs {
        start_deg2.push(endpoint_degree(*s.pts_px.first().unwrap()) == 2);
        end_deg2.push(endpoint_degree(*s.pts_px.last().unwrap()) == 2);
    }

    // Track active chains (alive[i] == true).
    let mut alive = vec![true; segs.len()];

    loop {
        let mut merged_any = false;
        // Group candidate boundary endpoints by StitchKey for fast deterministic matching.
        let mut by_key: BTreeMap<LineStitchKey, Vec<usize>> = BTreeMap::new();
        for (i, s) in segs.iter().enumerate() {
            if alive[i]
                && ((s.start_boundary.is_some() && start_deg2[i])
                    || (s.end_boundary.is_some() && end_deg2[i]))
            {
                by_key.entry(s.key.clone()).or_default().push(i);
            }
        }

        for indices in by_key.values() {
            for &i in indices {
                if !alive[i] {
                    continue;
                }
                // Try matching either end of chain `i` against another alive chain `j > i`.
                let mut best_match: Option<(usize, bool, bool, f64)> = None; // (j, i_end, j_end, dist)
                for &j in indices {
                    if j <= i || !alive[j] {
                        continue;
                    }
                    for i_is_end in [false, true] {
                        let i_deg2 = if i_is_end { end_deg2[i] } else { start_deg2[i] };
                        let i_b = if i_is_end {
                            segs[i].end_boundary
                        } else {
                            segs[i].start_boundary
                        };
                        let Some(ib) = i_b else { continue };
                        if !i_deg2 {
                            continue;
                        }
                        let i_tile = if i_is_end {
                            segs[i].end_tile
                        } else {
                            segs[i].start_tile
                        };
                        let i_pt = if i_is_end {
                            *segs[i].pts_px.last().unwrap()
                        } else {
                            *segs[i].pts_px.first().unwrap()
                        };
                        // Incoming direction INTO the boundary point on chain i
                        let i_in_dir = if i_is_end {
                            let n = segs[i].pts_px.len();
                            unit_vec(segs[i].pts_px[n - 2], segs[i].pts_px[n - 1])
                        } else {
                            unit_vec(segs[i].pts_px[1], segs[i].pts_px[0])
                        };

                        for j_is_end in [false, true] {
                            let j_deg2 = if j_is_end { end_deg2[j] } else { start_deg2[j] };
                            let j_b = if j_is_end {
                                segs[j].end_boundary
                            } else {
                                segs[j].start_boundary
                            };
                            let Some(jb) = j_b else { continue };
                            if !j_deg2 || ib != jb {
                                continue;
                            }
                            let j_tile = if j_is_end {
                                segs[j].end_tile
                            } else {
                                segs[j].start_tile
                            };
                            // Must be across adjacent tiles (different tile coords)
                            if i_tile == j_tile {
                                continue;
                            }
                            let j_pt = if j_is_end {
                                *segs[j].pts_px.last().unwrap()
                            } else {
                                *segs[j].pts_px.first().unwrap()
                            };
                            let dist = (i_pt.0 - j_pt.0).hypot(i_pt.1 - j_pt.1);
                            if dist > STITCH_DIST_PX {
                                continue;
                            }
                            // Outgoing direction OUT OF the boundary point on chain j
                            let j_out_dir = if j_is_end {
                                let n = segs[j].pts_px.len();
                                unit_vec(segs[j].pts_px[n - 1], segs[j].pts_px[n - 2])
                            } else {
                                unit_vec(segs[j].pts_px[0], segs[j].pts_px[1])
                            };
                            if let (Some(d1), Some(d2)) = (i_in_dir, j_out_dir) {
                                let cos_ang = d1.0 * d2.0 + d1.1 * d2.1;
                                if cos_ang < STITCH_COS_LIMIT {
                                    continue;
                                }
                            }
                            if best_match.map_or(true, |bm| dist < bm.3) {
                                best_match = Some((j, i_is_end, j_is_end, dist));
                            }
                        }
                    }
                }

                if let Some((j, i_is_end, j_is_end, _)) = best_match {
                    let mut seg_i = segs[i].clone();
                    let mut seg_j = segs[j].clone();
                    let mut i_sd2 = start_deg2[i];
                    let mut i_ed2 = end_deg2[i];
                    let mut j_sd2 = start_deg2[j];
                    let mut j_ed2 = end_deg2[j];

                    // Orient seg_i so join happens at seg_i.end
                    if !i_is_end {
                        seg_i.pts_px.reverse();
                        std::mem::swap(&mut seg_i.start_tile, &mut seg_i.end_tile);
                        std::mem::swap(&mut seg_i.start_boundary, &mut seg_i.end_boundary);
                        std::mem::swap(&mut i_sd2, &mut i_ed2);
                    }
                    // Orient seg_j so join happens at seg_j.start
                    if j_is_end {
                        seg_j.pts_px.reverse();
                        std::mem::swap(&mut seg_j.start_tile, &mut seg_j.end_tile);
                        std::mem::swap(&mut seg_j.start_boundary, &mut seg_j.end_boundary);
                        std::mem::swap(&mut j_sd2, &mut j_ed2);
                    }

                    // Average the boundary seam point and append remaining vertices of seg_j
                    let p_a = *seg_i.pts_px.last().unwrap();
                    let p_b = *seg_j.pts_px.first().unwrap();
                    let mid = ((p_a.0 + p_b.0) * 0.5, (p_a.1 + p_b.1) * 0.5);
                    *seg_i.pts_px.last_mut().unwrap() = mid;
                    seg_i.pts_px.extend_from_slice(&seg_j.pts_px[1..]);
                    seg_i.end_tile = seg_j.end_tile;
                    seg_i.end_boundary = seg_j.end_boundary;

                    segs[i] = seg_i;
                    start_deg2[i] = i_sd2;
                    end_deg2[i] = j_ed2;
                    alive[j] = false;
                    merged_any = true;
                }
            }
        }
        if !merged_any {
            break;
        }
    }

    segs.into_iter()
        .enumerate()
        .filter_map(|(i, s)| alive[i].then_some(s.pts_px))
        .collect()
}

// ============================================================================
// RDP + Centripetal Catmull-Rom (alpha=0.5) + Raw-Vertex Drift Bounds
// ============================================================================

fn point_to_segment_dist(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-12 {
        return (p.0 - a.0).hypot(p.1 - a.1);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    let proj = (a.0 + t * dx, a.1 + t * dy);
    (p.0 - proj.0).hypot(p.1 - proj.1)
}

fn point_to_polyline_dist(p: (f64, f64), poly: &[(f64, f64)]) -> f64 {
    if poly.is_empty() {
        return 0.0;
    }
    if poly.len() == 1 {
        return (p.0 - poly[0].0).hypot(p.1 - poly[0].1);
    }
    let mut best = f64::INFINITY;
    for w in poly.windows(2) {
        let d = point_to_segment_dist(p, w[0], w[1]);
        if d < best {
            best = d;
        }
    }
    best
}

fn eval_cubic(
    p0: (f64, f64),
    c1: (f64, f64),
    c2: (f64, f64),
    p3: (f64, f64),
    t: f64,
) -> (f64, f64) {
    let mt = 1.0 - t;
    let mt2 = mt * mt;
    let t2 = t * t;
    let b0 = mt2 * mt;
    let b1 = 3.0 * mt2 * t;
    let b2 = 3.0 * mt * t2;
    let b3 = t2 * t;
    (
        b0 * p0.0 + b1 * c1.0 + b2 * c2.0 + b3 * p3.0,
        b0 * p0.1 + b1 * c1.1 + b2 * c2.1 + b3 * p3.1,
    )
}

/// Compute centripetal Catmull-Rom (`alpha = 0.5`) cubic Bezier control points
/// scaled by tension `tau` (`0.5` = standard centripetal CR, `0.25` = half, `0.125` = quarter).
fn centripetal_cr_controls(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    tau: f64,
) -> Option<((f64, f64), (f64, f64))> {
    let d0 = (p1.0 - p0.0).hypot(p1.1 - p0.1);
    let d1 = (p2.0 - p1.0).hypot(p2.1 - p1.1);
    let d2 = (p3.0 - p2.0).hypot(p3.1 - p2.1);
    if d1 < 1e-4 {
        return None;
    }
    let dt0 = d0.max(1e-4).sqrt();
    let dt1 = d1.sqrt();
    let dt2 = d2.max(1e-4).sqrt();

    let scale = 2.0 * tau;
    let m1x =
        scale * ((p1.0 - p0.0) / dt0 - (p2.0 - p0.0) / (dt0 + dt1) + (p2.0 - p1.0) / dt1) * dt1;
    let m1y =
        scale * ((p1.1 - p0.1) / dt0 - (p2.1 - p0.1) / (dt0 + dt1) + (p2.1 - p1.1) / dt1) * dt1;

    let m2x =
        scale * ((p2.0 - p1.0) / dt1 - (p3.0 - p1.0) / (dt1 + dt2) + (p3.0 - p2.0) / dt2) * dt1;
    let m2y =
        scale * ((p2.1 - p1.1) / dt1 - (p3.1 - p1.1) / (dt1 + dt2) + (p3.1 - p2.1) / dt2) * dt1;

    let c1 = (
        (p1.0 + m1x / 3.0).clamp(CLIP_MIN, CLIP_MAX),
        (p1.1 + m1y / 3.0).clamp(CLIP_MIN, CLIP_MAX),
    );
    let c2 = (
        (p2.0 - m2x / 3.0).clamp(CLIP_MIN, CLIP_MAX),
        (p2.1 - m2y / 3.0).clamp(CLIP_MIN, CLIP_MAX),
    );
    Some((c1, c2))
}

fn measure_cubic_drift(
    p1: (f64, f64),
    c1: (f64, f64),
    c2: (f64, f64),
    p2: (f64, f64),
    raw_slice: &[(f64, f64)],
) -> f64 {
    let mut max_d = 0.0_f64;
    for t in [0.25, 0.5, 0.75] {
        let pt = eval_cubic(p1, c1, c2, p2, t);
        let d = point_to_polyline_dist(pt, raw_slice);
        if d > max_d {
            max_d = d;
        }
    }
    max_d
}

fn measure_line_drift(p1: (f64, f64), p2: (f64, f64), raw_slice: &[(f64, f64)]) -> f64 {
    let mut max_d = 0.0_f64;
    for t in [0.25, 0.5, 0.75] {
        let pt = (p1.0 + t * (p2.0 - p1.0), p1.1 + t * (p2.1 - p1.1));
        let d = point_to_polyline_dist(pt, raw_slice);
        if d > max_d {
            max_d = d;
        }
    }
    max_d
}

fn fit_bounded_segment(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    raw_slice: &[(f64, f64)],
    drift_samples: &mut Vec<f64>,
    fallback_count: &mut usize,
) -> PathSegment {
    for tau in [0.5, 0.25, 0.125] {
        if let Some((c1, c2)) = centripetal_cr_controls(p0, p1, p2, p3, tau) {
            let drift = measure_cubic_drift(p1, c1, c2, p2, raw_slice);
            if drift <= MAX_SMOOTH_DRIFT_PX {
                drift_samples.push(drift);
                return PathSegment::CubicTo { c1, c2, end: p2 };
            }
        }
    }
    *fallback_count += 1;
    let straight_drift = measure_line_drift(p1, p2, raw_slice);
    drift_samples.push(straight_drift);
    PathSegment::LineTo(p2.0, p2.1)
}

fn rdp_with_indices(raw: &[(f64, f64)], eps: f64) -> Vec<usize> {
    if raw.len() <= 2 {
        return (0..raw.len()).collect();
    }
    let ls = LineString::new(
        raw.iter()
            .map(|&(x, y)| GeoCoord { x, y })
            .collect::<Vec<_>>(),
    );
    let simp = ls.simplify(&eps);
    let mut indices = Vec::with_capacity(simp.0.len());
    let mut cursor = 0usize;
    for c in &simp.0 {
        while cursor < raw.len() {
            if (raw[cursor].0 - c.x).abs() < 1e-9 && (raw[cursor].1 - c.y).abs() < 1e-9 {
                indices.push(cursor);
                cursor += 1;
                break;
            }
            cursor += 1;
        }
    }
    if indices.first().copied() != Some(0) {
        indices.insert(0, 0);
    }
    if indices.last().copied() != Some(raw.len() - 1) {
        indices.push(raw.len() - 1);
    }
    indices.dedup();
    indices
}

fn smooth_open_polyline(
    raw: &[(f64, f64)],
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
    fallback_count: &mut usize,
) -> Option<SmoothPath> {
    if raw.len() < 2 {
        return None;
    }
    let idx = rdp_with_indices(raw, rdp_eps);
    let simp: Vec<(f64, f64)> = idx.iter().map(|&i| raw[i]).collect();
    if simp.len() < 2 {
        return None;
    }
    if simp.len() == 2 {
        let d = measure_line_drift(simp[0], simp[1], raw);
        drift_samples.push(d);
        return Some(SmoothPath {
            start: simp[0],
            segments: vec![PathSegment::LineTo(simp[1].0, simp[1].1)],
            closed: false,
        });
    }

    let n = simp.len();
    let mut segments = Vec::with_capacity(n - 1);
    for k in 0..(n - 1) {
        let p1 = simp[k];
        let p2 = simp[k + 1];
        let p0 = if k == 0 {
            (2.0 * p1.0 - p2.0, 2.0 * p1.1 - p2.1)
        } else {
            simp[k - 1]
        };
        let p3 = if k + 2 == n {
            (2.0 * p2.0 - p1.0, 2.0 * p2.1 - p1.1)
        } else {
            simp[k + 2]
        };
        let raw_slice = &raw[idx[k]..=idx[k + 1]];
        segments.push(fit_bounded_segment(
            p0,
            p1,
            p2,
            p3,
            raw_slice,
            drift_samples,
            fallback_count,
        ));
    }

    Some(SmoothPath {
        start: simp[0],
        segments,
        closed: false,
    })
}

fn is_on_clip_edge(a: (f64, f64), b: (f64, f64)) -> bool {
    const EPS: f64 = 1e-2;
    ((a.0 - CLIP_MIN).abs() <= EPS && (b.0 - CLIP_MIN).abs() <= EPS)
        || ((a.0 - CLIP_MAX).abs() <= EPS && (b.0 - CLIP_MAX).abs() <= EPS)
        || ((a.1 - CLIP_MIN).abs() <= EPS && (b.1 - CLIP_MIN).abs() <= EPS)
        || ((a.1 - CLIP_MAX).abs() <= EPS && (b.1 - CLIP_MAX).abs() <= EPS)
}

fn segments_properly_intersect(
    a1: (f64, f64),
    a2: (f64, f64),
    b1: (f64, f64),
    b2: (f64, f64),
) -> bool {
    let cross = |o: (f64, f64), u: (f64, f64), v: (f64, f64)| -> f64 {
        (u.0 - o.0) * (v.1 - o.1) - (u.1 - o.1) * (v.0 - o.0)
    };
    let d1 = cross(a1, a2, b1);
    let d2 = cross(a1, a2, b2);
    let d3 = cross(b1, b2, a1);
    let d4 = cross(b1, b2, a2);
    const EPS: f64 = 1e-6;
    ((d1 > EPS && d2 < -EPS) || (d1 < -EPS && d2 > EPS))
        && ((d3 > EPS && d4 < -EPS) || (d3 < -EPS && d4 > EPS))
}

fn ring_has_self_intersection(path: &SmoothPath) -> bool {
    let mut pts = Vec::with_capacity(path.segments.len() * 4);
    let mut cur = path.start;
    pts.push(cur);
    for seg in &path.segments {
        match *seg {
            PathSegment::LineTo(x, y) => {
                cur = (x, y);
                pts.push(cur);
            }
            PathSegment::CubicTo { c1, c2, end } => {
                for t in [0.25, 0.5, 0.75, 1.0] {
                    pts.push(eval_cubic(cur, c1, c2, end, t));
                }
                cur = end;
            }
        }
    }
    if pts.len() >= 2
        && (pts.first().unwrap().0 - pts.last().unwrap().0)
            .hypot(pts.first().unwrap().1 - pts.last().unwrap().1)
            < 1e-4
    {
        pts.pop();
    }
    let m = pts.len();
    if m < 4 {
        return false;
    }
    for i in 0..m {
        let a1 = pts[i];
        let a2 = pts[(i + 1) % m];
        for j in (i + 2)..m {
            if i == 0 && j == m - 1 {
                continue;
            }
            let b1 = pts[j];
            let b2 = pts[(j + 1) % m];
            if segments_properly_intersect(a1, a2, b1, b2) {
                return true;
            }
        }
    }
    false
}

fn smooth_closed_ring(
    raw: &[(f64, f64)],
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
    fallback_count: &mut usize,
) -> Option<SmoothPath> {
    if raw.len() < 3 {
        return None;
    }
    // Close the ring temporarily for RDP simplification, keeping exact corner indices.
    let mut closed_raw = Vec::with_capacity(raw.len() + 1);
    closed_raw.extend_from_slice(raw);
    closed_raw.push(raw[0]);

    let mut idx = rdp_with_indices(&closed_raw, rdp_eps);
    // Ensure clip-boundary transition vertices are never dropped so clip edges stay crisp.
    for i in 0..raw.len() {
        let prev = raw[(i + raw.len() - 1) % raw.len()];
        let curr = raw[i];
        let next = raw[(i + 1) % raw.len()];
        if is_on_clip_edge(prev, curr) != is_on_clip_edge(curr, next) {
            idx.push(i);
        }
    }
    idx.sort_unstable();
    idx.dedup();
    // Remove trailing closing index (== raw.len()) from vertex list; keep it for raw slicing.
    if idx.last().copied() == Some(raw.len()) {
        idx.pop();
    }
    if idx.len() < 3 {
        return None;
    }

    let simp: Vec<(f64, f64)> = idx.iter().map(|&i| raw[i]).collect();
    let n = simp.len();
    let mut segments = Vec::with_capacity(n);

    for k in 0..n {
        let p0 = simp[(k + n - 1) % n];
        let p1 = simp[k];
        let p2 = simp[(k + 1) % n];
        let p3 = simp[(k + 2) % n];

        let i_start = idx[k];
        let i_end = if k + 1 < n { idx[k + 1] } else { raw.len() };
        let raw_slice = &closed_raw[i_start..=i_end];

        if is_on_clip_edge(p1, p2) {
            segments.push(PathSegment::LineTo(p2.0, p2.1));
            drift_samples.push(0.0);
        } else {
            segments.push(fit_bounded_segment(
                p0,
                p1,
                p2,
                p3,
                raw_slice,
                drift_samples,
                fallback_count,
            ));
        }
    }

    let candidate = SmoothPath {
        start: simp[0],
        segments,
        closed: true,
    };

    if ring_has_self_intersection(&candidate) {
        *fallback_count += 1;
        let straight_segs = (0..n)
            .map(|k| {
                let p2 = simp[(k + 1) % n];
                PathSegment::LineTo(p2.0, p2.1)
            })
            .collect();
        return Some(SmoothPath {
            start: simp[0],
            segments: straight_segs,
            closed: true,
        });
    }

    Some(candidate)
}

fn project_point_to_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> ((f64, f64), f64) {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-12 {
        return (a, (p.0 - a.0).hypot(p.1 - a.1));
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0);
    let proj = (a.0 + t * dx, a.1 + t * dy);
    (proj, (p.0 - proj.0).hypot(p.1 - proj.1))
}

fn subdivide_polyline(pts: &[(f64, f64)], max_step: f64) -> Vec<(f64, f64)> {
    if pts.len() < 2 {
        return pts.to_vec();
    }
    let mut out = Vec::with_capacity(pts.len() * 2);
    out.push(pts[0]);
    for w in pts.windows(2) {
        let len = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
        let steps = (len / max_step).ceil().max(1.0) as usize;
        for s in 1..=steps {
            let t = (s as f64) / (steps as f64);
            out.push((
                w[0].0 + t * (w[1].0 - w[0].0),
                w[0].1 + t * (w[1].1 - w[0].1),
            ));
        }
    }
    out
}

fn polyline_len(pts: &[(f64, f64)]) -> f64 {
    pts.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

fn rdp_straight_polyline(
    raw: &[(f64, f64)],
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
) -> Option<SmoothPath> {
    if raw.len() < 2 {
        return None;
    }
    let idx = rdp_with_indices(raw, rdp_eps);
    if idx.len() < 2 {
        return None;
    }
    let mut segments = Vec::with_capacity(idx.len() - 1);
    for k in 0..(idx.len() - 1) {
        let p1 = raw[idx[k]];
        let p2 = raw[idx[k + 1]];
        let raw_slice = &raw[idx[k]..=idx[k + 1]];
        drift_samples.push(measure_line_drift(p1, p2, raw_slice));
        segments.push(PathSegment::LineTo(p2.0, p2.1));
    }
    Some(SmoothPath {
        start: raw[idx[0]],
        segments,
        closed: false,
    })
}

/// Process transit lines by collapsing parallel dual-track OSM rail pairs into a single
/// uniform centerline and emitting crisp straight RDP line segments (`LineTo`).
fn process_transit_lines(
    lines: &[TileLine],
    vp: &Viewport,
    grid: &TileGridSpan,
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
) -> Vec<SmoothPath> {
    const PARALLEL_DEDUP_PX: f64 = 14.0;
    const PARALLEL_COS_MIN: f64 = 0.85; // ~31.8 degrees
    const BRANCH_SNAP_PX: f64 = 18.0;
    const MIN_TRANSIT_PIECE_PX: f64 = 8.0;

    let stitched = stitch_tile_lines(lines, vp, grid);
    let mut clipped: Vec<Vec<(f64, f64)>> = Vec::new();
    for line in stitched {
        for piece in clip_polyline_to_box(&line, CLIP_MIN, CLIP_MIN, CLIP_MAX, CLIP_MAX) {
            if polyline_len(&piece) >= 2.0 {
                clipped.push(piece);
            }
        }
    }

    // Also join internal OSM way splits (e.g. bridge <-> tunnel transitions inside a tile)
    // where two transit segments meet within 2.5 px and have compatible tangent direction.
    loop {
        let mut merged = false;
        'outer: for i in 0..clipped.len() {
            for j in (i + 1)..clipped.len() {
                let a = &clipped[i];
                let b = &clipped[j];
                let a_start = a[0];
                let a_end = *a.last().unwrap();
                let b_start = b[0];
                let b_end = *b.last().unwrap();
                let a_in_end = unit_vec(a[a.len() - 2], a_end);
                let a_in_start = unit_vec(a[1], a_start);
                let b_out_start = unit_vec(b_start, b[1]);
                let b_out_end = unit_vec(b_end, b[b.len() - 2]);

                let try_join = [
                    (true, false, a_end, b_start, a_in_end, b_out_start),
                    (true, true, a_end, b_end, a_in_end, b_out_end),
                    (false, false, a_start, b_start, a_in_start, b_out_start),
                    (false, true, a_start, b_end, a_in_start, b_out_end),
                ];
                for (a_at_end, b_at_end, pa, pb, da, db) in try_join {
                    if (pa.0 - pb.0).hypot(pa.1 - pb.1) <= 2.5 {
                        if let (Some(u), Some(v)) = (da, db) {
                            if u.0 * v.0 + u.1 * v.1 >= STITCH_COS_LIMIT {
                                let mut seg_a = clipped[i].clone();
                                let mut seg_b = clipped.remove(j);
                                if !a_at_end {
                                    seg_a.reverse();
                                }
                                if b_at_end {
                                    seg_b.reverse();
                                }
                                let mid = (
                                    (seg_a.last().unwrap().0 + seg_b[0].0) * 0.5,
                                    (seg_a.last().unwrap().1 + seg_b[0].1) * 0.5,
                                );
                                *seg_a.last_mut().unwrap() = mid;
                                seg_a.extend_from_slice(&seg_b[1..]);
                                clipped[i] = seg_a;
                                merged = true;
                                break 'outer;
                            }
                        }
                    }
                }
            }
        }
        if !merged {
            break;
        }
    }

    // Sort longest continuous tracks first so primary tracks form the reference centerline.
    clipped.sort_by(|a, b| {
        polyline_len(b)
            .total_cmp(&polyline_len(a))
            .then_with(|| a[0].0.total_cmp(&b[0].0))
            .then_with(|| a[0].1.total_cmp(&b[0].1))
    });

    type DirectedEdge = ((f64, f64), (f64, f64), (f64, f64));
    let mut accepted_edges: Vec<DirectedEdge> = Vec::new();
    let mut out = Vec::new();

    for piece in clipped {
        let dense = subdivide_polyline(&piece, 12.0);
        if dense.len() < 2 {
            continue;
        }
        let n_edges = dense.len() - 1;
        let mut kept = vec![true; n_edges];

        for (ei, w) in dense.windows(2).enumerate() {
            let Some(dir) = unit_vec(w[0], w[1]) else {
                kept[ei] = false;
                continue;
            };
            let mid = ((w[0].0 + w[1].0) * 0.5, (w[0].1 + w[1].1) * 0.5);
            for &(a, b, adir) in &accepted_edges {
                let (_, d) = project_point_to_segment(mid, a, b);
                if d <= PARALLEL_DEDUP_PX
                    && (dir.0 * adir.0 + dir.1 * adir.1).abs() >= PARALLEL_COS_MIN
                {
                    kept[ei] = false;
                    break;
                }
            }
        }

        // Extract maximal contiguous kept runs and snap branch joins cleanly to accepted tracks.
        let mut i = 0;
        while i < n_edges {
            if !kept[i] {
                i += 1;
                continue;
            }
            let start_e = i;
            while i < n_edges && kept[i] {
                i += 1;
            }
            let end_e = i; // exclusive

            let mut run: Vec<(f64, f64)> = dense[start_e..=end_e].to_vec();

            // Snap start onto nearest accepted track if preceded by a shadowed parallel segment.
            if start_e > 0 {
                let p = run[0];
                let mut best: Option<((f64, f64), f64)> = None;
                for &(a, b, _) in &accepted_edges {
                    let (proj, d) = project_point_to_segment(p, a, b);
                    if d <= BRANCH_SNAP_PX && best.map_or(true, |cur| d < cur.1) {
                        best = Some((proj, d));
                    }
                }
                if let Some((proj, d)) = best {
                    if d > 0.5 {
                        run.insert(0, proj);
                    }
                }
            }
            // Snap end onto nearest accepted track if followed by a shadowed parallel segment.
            if end_e < n_edges {
                let p = *run.last().unwrap();
                let mut best: Option<((f64, f64), f64)> = None;
                for &(a, b, _) in &accepted_edges {
                    let (proj, d) = project_point_to_segment(p, a, b);
                    if d <= BRANCH_SNAP_PX && best.map_or(true, |cur| d < cur.1) {
                        best = Some((proj, d));
                    }
                }
                if let Some((proj, d)) = best {
                    if d > 0.5 {
                        run.push(proj);
                    }
                }
            }

            if polyline_len(&run) < MIN_TRANSIT_PIECE_PX {
                continue;
            }
            for w in run.windows(2) {
                if let Some(d) = unit_vec(w[0], w[1]) {
                    accepted_edges.push((w[0], w[1], d));
                }
            }
            if let Some(sp) = rdp_straight_polyline(&run, rdp_eps, drift_samples) {
                out.push(sp);
            }
        }
    }

    out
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
    use crate::input::Coord;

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
