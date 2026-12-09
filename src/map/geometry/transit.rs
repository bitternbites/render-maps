//! Transit line deduplication and straight RDP centerline extraction.
//!
//! Joins internal bridge/tunnel way splits, collapses parallel dual-track rail
//! pairs into a single centerline, snaps short branch endpoints onto accepted
//! tracks, and emits crisp straight RDP `LineTo` segments.

use crate::map::classify::TileLine;
use crate::map::projection::{TileGridSpan, Viewport};
use crate::style::TRANSIT;

use super::smooth::rdp_straight_polyline;
use super::stitch::{clip_polyline_to_box, stitch_tile_lines, unit_vec};
use super::{PathSegment, SmoothPath, TransitPath, CLIP_MAX, CLIP_MIN, STITCH_COS_LIMIT};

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

type DirectedEdge = ((f64, f64), (f64, f64), (f64, f64));

fn snap_to_accepted(
    p: (f64, f64),
    accepted_edges: &[DirectedEdge],
    max_dist: f64,
) -> Option<(f64, f64)> {
    let mut best: Option<((f64, f64), f64)> = None;
    for &(a, b, _) in accepted_edges {
        let (proj, d) = project_point_to_segment(p, a, b);
        if d <= max_dist && best.map_or(true, |cur| d < cur.1) {
            best = Some((proj, d));
        }
    }
    best.and_then(|(proj, d)| (d > 0.5).then_some(proj))
}

/// Process transit lines by collapsing parallel dual-track OSM rail pairs into a single
/// uniform centerline and emitting crisp straight RDP line segments (`LineTo`).
pub(super) fn process_transit_lines(
    lines: &[TileLine],
    vp: &Viewport,
    grid: &TileGridSpan,
    rdp_eps: f64,
    drift_samples: &mut Vec<f64>,
) -> Vec<TransitPath> {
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

            // Snap start/end onto nearest accepted track when adjacent to a shadowed parallel segment.
            if start_e > 0 {
                if let Some(proj) = snap_to_accepted(run[0], &accepted_edges, BRANCH_SNAP_PX) {
                    run.insert(0, proj);
                }
            }
            if end_e < n_edges {
                if let Some(proj) =
                    snap_to_accepted(*run.last().unwrap(), &accepted_edges, BRANCH_SNAP_PX)
                {
                    run.push(proj);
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
                out.push(TransitPath {
                    path: sp,
                    color: TRANSIT.to_string(),
                });
            }
        }
    }

    out
}

/// Return the approximate arc-length midpoint and unit tangent `(dx, dy)` of a transit
/// `SmoothPath` in viewport pixels.
pub fn transit_path_midpoint(path: &SmoothPath) -> ((f64, f64), (f64, f64)) {
    let mut pts = vec![path.start];
    for seg in &path.segments {
        match *seg {
            PathSegment::LineTo(x, y) => pts.push((x, y)),
            PathSegment::CubicTo { end, .. } => pts.push(end),
        }
    }
    let total = polyline_len(&pts);
    if total < 1e-6 || pts.len() < 2 {
        return (path.start, (1.0, 0.0));
    }
    let half = total * 0.5;
    let mut acc = 0.0;
    for w in pts.windows(2) {
        let dx = w[1].0 - w[0].0;
        let dy = w[1].1 - w[0].1;
        let seg_len = dx.hypot(dy);
        if acc + seg_len >= half && seg_len > 1e-6 {
            let t = (half - acc) / seg_len;
            return (
                (w[0].0 + t * dx, w[0].1 + t * dy),
                (dx / seg_len, dy / seg_len),
            );
        }
        acc += seg_len;
    }
    (*pts.last().unwrap(), (1.0, 0.0))
}
