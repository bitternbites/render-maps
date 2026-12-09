//! Polyline tile-boundary clipping and cross-tile endpoint stitching.
//!
//! Clips tile polylines with Liang-Barsky against each tile's exact boundary,
//! projects to viewport pixels, and merges degree-2 matching endpoints across
//! tile seams when distance and tangent angle are within tolerance.

use std::collections::BTreeMap;

use crate::map::classify::{LineStitchKey, TileLine};
use crate::map::projection::{TileGridSpan, Viewport};
use crate::style::NORM_EXTENT;

use super::{STITCH_COS_LIMIT, STITCH_DIST_PX};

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

pub(super) fn clip_polyline_to_box(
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

pub(super) fn unit_vec(a: (f64, f64), b: (f64, f64)) -> Option<(f64, f64)> {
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
