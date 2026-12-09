//! RDP simplification and centripetal Catmull-Rom smoothing with drift bounds.
//!
//! Simplifies polylines and closed rings with Ramer-Douglas-Peucker, then fits
//! centripetal Catmull-Rom (`alpha = 0.5`) cubic Beziers. Each segment is
//! checked against `MAX_SMOOTH_DRIFT_PX` by stepping down tension (`0.5`,
//! `0.25`, `0.125`) and falling back to straight `LineTo` segments if needed.

use geo::Simplify;
use geo_types::{Coord as GeoCoord, LineString};

use crate::style::MAX_SMOOTH_DRIFT_PX;

use super::{PathSegment, SmoothPath, CLIP_MAX, CLIP_MIN};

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

pub(super) fn smooth_open_polyline(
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

pub(super) fn smooth_closed_ring(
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

pub(super) fn rdp_straight_polyline(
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
