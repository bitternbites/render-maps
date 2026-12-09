//! Maps decoded MVT features into styled zones, waterways, roads, and labels.
//!
//! Assigns raw OpenMapTiles layers to semantic buckets (`NaturalZoneKind`,
//! `WaterwayKind`, `RoadKind`, transit, water areas, labels, and landmarks),
//! selects preferred Traditional Chinese names, and computes deterministic
//! ranking keys for downstream geometry merging and label placement.

use std::collections::BTreeMap;

use geo::InteriorPoint;
use geo_types::{Coord as GeoCoord, LineString, Polygon};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay::{Overlay, ShapeType};
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::i_float::int::point::IntPoint;

use crate::map::mvt::{DecodedFeature, IntGeom, IntPolygon, IntRing};
use crate::map::projection::{TileGridSpan, Viewport};
use crate::style::{CANVAS_PX, NORM_EXTENT};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NaturalZoneKind {
    Forest = 0,
    Grassland = 1,
    Park = 2,
    Wetland = 3,
    Reserve = 4,
    Beach = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WaterwayKind {
    Stream = 0,
    Canal = 1,
    River = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RoadKind {
    Secondary = 0,
    Primary = 1,
    Trunk = 2,
    Motorway = 3,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineStitchKey {
    pub layer: String,
    pub class: String,
    pub subclass: String,
    pub brunnel: String,
}

#[derive(Debug, Clone)]
pub struct TilePolygon {
    pub rel_tx: i32,
    pub rel_ty: i32,
    pub exterior: Vec<(i32, i32)>,
    pub interiors: Vec<Vec<(i32, i32)>>,
}

#[derive(Debug, Clone)]
pub struct TileLine {
    pub rel_tx: i32,
    pub rel_ty: i32,
    pub key: LineStitchKey,
    pub points: Vec<(i32, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LandmarkIcon {
    Park,
    Museum,
    Shopping,
    Peak,
    Harbor,
    Place,
}

#[derive(Debug, Clone)]
pub struct LabelCandidate {
    pub name: String,
    pub norm_key: String,
    pub x: f64,
    pub y: f64,
    pub priority: u8,
    pub upstream_rank: u32,
    pub dist_to_center_px: f64,
    pub icon: LandmarkIcon,
}

#[derive(Debug, Clone, Default)]
pub struct ClassifiedFeatures {
    pub natural_zones: BTreeMap<NaturalZoneKind, Vec<TilePolygon>>,
    pub water_areas: Vec<TilePolygon>,
    pub waterways: BTreeMap<WaterwayKind, Vec<TileLine>>,
    pub roads: BTreeMap<RoadKind, Vec<TileLine>>,
    pub transit: Vec<TileLine>,
    pub labels: Vec<LabelCandidate>,
    pub landmarks: Vec<LabelCandidate>,
    pub raw_feature_count: usize,
}

/// Extract preferred Traditional Chinese / fallback name from feature properties.
pub fn extract_preferred_name(props: &BTreeMap<String, String>) -> Option<String> {
    for key in ["name:zh-Hant", "name:zh", "name:zh-Hans", "name"] {
        if let Some(val) = props.get(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Normalize label text for deterministic deduplication:
/// trim, collapse consecutive whitespace to a single ASCII space, and lowercase ASCII.
pub fn normalize_name_key(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_ws = false;
    for ch in name.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch.to_ascii_lowercase());
            prev_ws = false;
        }
    }
    out
}

fn parse_rank(props: &BTreeMap<String, String>) -> u32 {
    props
        .get("rank")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(u32::MAX)
}

fn prop_str<'a>(props: &'a BTreeMap<String, String>, key: &str) -> &'a str {
    props.get(key).map(|s| s.as_str()).unwrap_or("")
}

fn is_intermittent(props: &BTreeMap<String, String>) -> bool {
    matches!(prop_str(props, "intermittent"), "1" | "true")
}

fn is_tunnel(props: &BTreeMap<String, String>) -> bool {
    prop_str(props, "brunnel") == "tunnel"
}

fn dist_to_center(x: f64, y: f64) -> f64 {
    let cx = (CANVAS_PX as f64) / 2.0;
    let cy = (CANVAS_PX as f64) / 2.0;
    (x - cx).hypot(y - cy)
}

fn in_viewport_box(x: f64, y: f64, margin: f64) -> bool {
    let max = (CANVAS_PX as f64) - margin;
    x >= margin && x <= max && y >= margin && y <= max
}

/// Compute an interior anchor point for a polygon cleanly clipped to the viewport `[0, 1200]`
/// via `i_overlay` (avoiding degenerate clamped edges that can break `geo::InteriorPoint`).
fn polygon_viewport_anchor(
    vp: &Viewport,
    grid: &TileGridSpan,
    ext: &[(i32, i32)],
    ints: &[Vec<(i32, i32)>],
) -> Option<(f64, f64)> {
    const SCALE: f64 = 10.0;
    let to_int_ring = |ring: &[(i32, i32)]| -> Vec<IntPoint> {
        let mut pts: Vec<IntPoint> = ring
            .iter()
            .map(|&(gx, gy)| {
                let (x, y) = vp.grid_int_to_viewport_px(grid, gx as f64, gy as f64);
                IntPoint::new((x * SCALE).round() as i32, (y * SCALE).round() as i32)
            })
            .collect();
        if pts.len() >= 2 && pts.first() == pts.last() {
            pts.pop();
        }
        pts
    };

    let ext_int = to_int_ring(ext);
    if ext_int.len() < 3 {
        return None;
    }

    let mut ov = Overlay::new(ext_int.len() + 8);
    ov.add_path_iter(ext_int.into_iter(), ShapeType::Subject);
    for ring in ints {
        let r = to_int_ring(ring);
        if r.len() >= 3 {
            ov.add_path_iter(r.into_iter(), ShapeType::Subject);
        }
    }
    let hi = (CANVAS_PX as i32) * (SCALE as i32);
    let clip = [
        IntPoint::new(0, 0),
        IntPoint::new(hi, 0),
        IntPoint::new(hi, hi),
        IntPoint::new(0, hi),
    ];
    ov.add_path_iter(clip.into_iter(), ShapeType::Clip);
    let shapes = ov
        .into_graph(FillRule::EvenOdd)
        .extract_shapes(OverlayRule::Intersect);

    // Pick the largest clipped shape inside the viewport.
    type RingsF64 = Vec<Vec<(f64, f64)>>;
    let mut best_shape: Option<(f64, RingsF64)> = None;
    for shape in shapes {
        if shape.is_empty() || shape[0].len() < 3 {
            continue;
        }
        let rings_f: Vec<Vec<(f64, f64)>> = shape
            .into_iter()
            .filter_map(|c| {
                let pts: Vec<(f64, f64)> = c
                    .into_iter()
                    .map(|p| ((p.x as f64) / SCALE, (p.y as f64) / SCALE))
                    .collect();
                (pts.len() >= 3).then_some(pts)
            })
            .collect();
        if rings_f.is_empty() {
            continue;
        }
        let area = {
            let r = &rings_f[0];
            let mut s = 0.0;
            for i in 0..r.len() {
                let (x1, y1) = r[i];
                let (x2, y2) = r[(i + 1) % r.len()];
                s += x1 * y2 - x2 * y1;
            }
            0.5 * s.abs()
        };
        if area < 16.0 {
            continue;
        }
        if best_shape.as_ref().map_or(true, |b| area > b.0) {
            best_shape = Some((area, rings_f));
        }
    }

    let (_, rings_f) = best_shape?;
    let to_ls = |ring: &[(f64, f64)]| -> LineString<f64> {
        let mut cs: Vec<GeoCoord<f64>> = ring.iter().map(|&(x, y)| GeoCoord { x, y }).collect();
        if let Some(&first) = cs.first() {
            cs.push(first);
        }
        LineString::new(cs)
    };
    let poly = Polygon::new(
        to_ls(&rings_f[0]),
        rings_f[1..].iter().map(|r| to_ls(r)).collect(),
    );
    let pt = poly.interior_point()?;
    let (ax, ay) = (pt.x(), pt.y());
    if in_viewport_box(ax, ay, 8.0) {
        Some((ax, ay))
    } else {
        None
    }
}

/// Choose the point along a polyline (inside `[48, 1152]`) closest to viewport center.
fn line_viewport_anchor(
    vp: &Viewport,
    grid: &TileGridSpan,
    lines: &[Vec<(i32, i32)>],
) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64, f64)> = None;
    for line in lines {
        for &(gx, gy) in line {
            let (x, y) = vp.grid_int_to_viewport_px(grid, gx as f64, gy as f64);
            if !in_viewport_box(x, y, 48.0) {
                continue;
            }
            let d = dist_to_center(x, y);
            if best.map_or(true, |b| d < b.2) {
                best = Some((x, y, d));
            }
        }
    }
    best.map(|(x, y, _)| (x, y))
}

const MAJOR_RIVER_MIN_VIEWPORT_LEN_PX: f64 = 700.0;
const PRIMARY_MARKER_CLEARANCE_PX: f64 = 70.0;

fn polyline_viewport_length(vp: &Viewport, grid: &TileGridSpan, lines: &[IntRing]) -> f64 {
    let mut total = 0.0;
    for line in lines {
        for w in line.windows(2) {
            let a = vp.grid_int_to_viewport_px(grid, w[0].0 as f64, w[0].1 as f64);
            let b = vp.grid_int_to_viewport_px(grid, w[1].0 as f64, w[1].1 as f64);
            if (0.0..=CANVAS_PX as f64).contains(&a.0)
                && (0.0..=CANVAS_PX as f64).contains(&a.1)
                && (0.0..=CANVAS_PX as f64).contains(&b.0)
                && (0.0..=CANVAS_PX as f64).contains(&b.1)
            {
                total += (a.0 - b.0).hypot(a.1 - b.1);
            }
        }
    }
    total
}

fn insert_dedup_candidate(map: &mut BTreeMap<String, LabelCandidate>, candidate: LabelCandidate) {
    match map.get(&candidate.norm_key) {
        Some(existing) => {
            // Prefer candidates outside the primary marker exclusion radius so a duplicate
            // point anchor isn't shadowed by a polygon anchor colliding with the center pin.
            let cand_clear = candidate.dist_to_center_px >= PRIMARY_MARKER_CLEARANCE_PX;
            let exist_clear = existing.dist_to_center_px >= PRIMARY_MARKER_CLEARANCE_PX;
            let better = (cand_clear && !exist_clear)
                || (cand_clear == exist_clear
                    && (candidate.dist_to_center_px < existing.dist_to_center_px
                        || ((candidate.dist_to_center_px - existing.dist_to_center_px).abs()
                            < 1e-6
                            && (candidate.priority, candidate.upstream_rank)
                                < (existing.priority, existing.upstream_rank))));
            if better {
                map.insert(candidate.norm_key.clone(), candidate);
            }
        }
        None => {
            map.insert(candidate.norm_key.clone(), candidate);
        }
    }
}

fn sort_labels(map: BTreeMap<String, LabelCandidate>) -> Vec<LabelCandidate> {
    let mut list: Vec<LabelCandidate> = map.into_values().collect();
    list.sort_by(|a, b| {
        (a.priority, a.upstream_rank)
            .cmp(&(b.priority, b.upstream_rank))
            .then_with(|| a.dist_to_center_px.total_cmp(&b.dist_to_center_px))
            .then_with(|| a.name.cmp(&b.name))
    });
    list
}

/// Sort landmarks by `(class_priority, dist_to_center_px, upstream_rank, name)`.
/// Distance takes precedence over per-tile `upstream_rank` within the same tier so nearby
/// major landmarks (e.g. a mall or museum in a dense urban tile) are not displaced by
/// distant features in sparse tiles.
fn sort_landmarks(map: BTreeMap<String, LabelCandidate>) -> Vec<LabelCandidate> {
    let mut list: Vec<LabelCandidate> = map.into_values().collect();
    list.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.dist_to_center_px.total_cmp(&b.dist_to_center_px))
            .then_with(|| a.upstream_rank.cmp(&b.upstream_rank))
            .then_with(|| a.name.cmp(&b.name))
    });
    list
}

fn push_polygons(dest: &mut Vec<TilePolygon>, rel_tx: i32, rel_ty: i32, polys: &[IntPolygon]) {
    for (ext, ints) in polys {
        dest.push(TilePolygon {
            rel_tx,
            rel_ty,
            exterior: ext.clone(),
            interiors: ints.clone(),
        });
    }
}

fn push_lines(
    dest: &mut Vec<TileLine>,
    rel_tx: i32,
    rel_ty: i32,
    key: LineStitchKey,
    lines: &[IntRing],
) {
    for pts in lines {
        dest.push(TileLine {
            rel_tx,
            rel_ty,
            key: key.clone(),
            points: pts.clone(),
        });
    }
}

fn is_minor_utility_water_name(name: &str) -> bool {
    const NOISE: &[&str] = &[
        "沉澱池",
        "沉砂池",
        "濾前處理",
        "清水池",
        "滯洪池",
        "回收池",
        "快濾池",
        "濃縮池",
        "迴船池",
        "[池塘]",
    ];
    NOISE.iter().any(|pat| name.contains(pat))
}

fn insert_point_candidate(
    map: &mut BTreeMap<String, LabelCandidate>,
    feat: &DecodedFeature,
    vp: &Viewport,
    grid: &TileGridSpan,
    margin: f64,
    priority: u8,
    icon: LandmarkIcon,
) {
    let IntGeom::Point(gx, gy) = &feat.geom else {
        return;
    };
    let Some(name) = extract_preferred_name(&feat.props) else {
        return;
    };
    let (x, y) = vp.grid_int_to_viewport_px(grid, *gx as f64, *gy as f64);
    if !in_viewport_box(x, y, margin) {
        return;
    }
    let norm_key = normalize_name_key(&name);
    insert_dedup_candidate(
        map,
        LabelCandidate {
            name,
            norm_key,
            x,
            y,
            priority,
            upstream_rank: parse_rank(&feat.props),
            dist_to_center_px: dist_to_center(x, y),
            icon,
        },
    );
}

fn classify_natural_zone(layer: &str, class: &str, subclass: &str) -> Option<NaturalZoneKind> {
    match layer {
        "landcover" => match class {
            "wood" => Some(NaturalZoneKind::Forest),
            "grass" => match subclass {
                "park" | "garden" | "recreation_ground" | "village_green" => {
                    Some(NaturalZoneKind::Park)
                }
                "" | "grass" | "grassland" | "meadow" | "heath" | "scrub" | "shrubbery" => {
                    Some(NaturalZoneKind::Grassland)
                }
                _ => None,
            },
            "wetland" => Some(NaturalZoneKind::Wetland),
            "sand" => Some(NaturalZoneKind::Beach),
            _ => None,
        },
        "landuse" => match class {
            "park" | "cemetery" | "garden" | "recreation_ground" | "village_green" => {
                Some(NaturalZoneKind::Park)
            }
            "grass" => Some(NaturalZoneKind::Grassland),
            _ => None,
        },
        _ => None,
    }
}

fn classify_park(
    feat: &DecodedFeature,
    vp: &Viewport,
    grid: &TileGridSpan,
    out: &mut ClassifiedFeatures,
    landmark_dedup: &mut BTreeMap<String, LabelCandidate>,
) {
    match &feat.geom {
        IntGeom::Polygons(polys) => {
            push_polygons(
                out.natural_zones
                    .entry(NaturalZoneKind::Reserve)
                    .or_default(),
                feat.rel_tx,
                feat.rel_ty,
                polys,
            );
            if let Some(name) = extract_preferred_name(&feat.props) {
                let norm_key = normalize_name_key(&name);
                let rank = parse_rank(&feat.props);
                for (ext, ints) in polys {
                    if let Some((x, y)) = polygon_viewport_anchor(vp, grid, ext, ints) {
                        insert_dedup_candidate(
                            landmark_dedup,
                            LabelCandidate {
                                name: name.clone(),
                                norm_key: norm_key.clone(),
                                x,
                                y,
                                // Polygon-synthesized anchors sit below explicit Point labels
                                // so regional reserves do not displace local reserves inside the viewport.
                                priority: 3,
                                upstream_rank: rank,
                                dist_to_center_px: dist_to_center(x, y),
                                icon: LandmarkIcon::Park,
                            },
                        );
                    }
                }
            }
        }
        IntGeom::Point(_, _) => {
            insert_point_candidate(landmark_dedup, feat, vp, grid, 8.0, 1, LandmarkIcon::Park);
        }
        _ => {}
    }
}

fn classify_transportation(
    feat: &DecodedFeature,
    class: &str,
    subclass: &str,
    brunnel: &str,
    out: &mut ClassifiedFeatures,
) {
    let IntGeom::Lines(lines) = &feat.geom else {
        return;
    };
    let has_service = !prop_str(&feat.props, "service").is_empty();
    let is_ramp = matches!(prop_str(&feat.props, "ramp"), "1" | "true");

    // Transit: MRT / LRT (includes elevated bridges and underground tunnels, excludes rail yards/sidings)
    let is_transit = !has_service
        && matches!(class, "transit" | "rail")
        && matches!(subclass, "subway" | "light_rail");

    if is_transit {
        push_lines(
            &mut out.transit,
            feat.rel_tx,
            feat.rel_ty,
            LineStitchKey {
                layer: feat.layer.clone(),
                class: class.to_string(),
                subclass: subclass.to_string(),
                // Ignore tunnel/bridge splits so continuous MRT tracks stitch cleanly.
                brunnel: String::new(),
            },
            lines,
        );
    } else if !has_service && !is_ramp && !is_tunnel(&feat.props) {
        let road_kind = match class {
            "secondary" => Some(RoadKind::Secondary),
            "primary" => Some(RoadKind::Primary),
            "trunk" => Some(RoadKind::Trunk),
            "motorway" => Some(RoadKind::Motorway),
            _ => None,
        };
        if let Some(rk) = road_kind {
            push_lines(
                out.roads.entry(rk).or_default(),
                feat.rel_tx,
                feat.rel_ty,
                LineStitchKey {
                    layer: feat.layer.clone(),
                    class: class.to_string(),
                    subclass: subclass.to_string(),
                    brunnel: brunnel.to_string(),
                },
                lines,
            );
        }
    }
}

fn classify_water_name(
    feat: &DecodedFeature,
    class: &str,
    vp: &Viewport,
    grid: &TileGridSpan,
    label_dedup: &mut BTreeMap<String, LabelCandidate>,
) {
    let rank = parse_rank(&feat.props);
    let prio = match class {
        "ocean" | "sea" | "bay" => Some(1),
        "river" => Some(2),
        // Only label prominent ranked lakes/reservoirs; skip unranked local ponds.
        "lake" if rank <= 2 => Some(3),
        _ => None,
    };
    let Some(priority) = prio else { return };
    let Some(name) = extract_preferred_name(&feat.props) else {
        return;
    };
    if is_minor_utility_water_name(&name) {
        return;
    }
    let anchor = match &feat.geom {
        IntGeom::Point(gx, gy) => {
            let (x, y) = vp.grid_int_to_viewport_px(grid, *gx as f64, *gy as f64);
            in_viewport_box(x, y, 24.0).then_some((x, y))
        }
        IntGeom::Lines(lines) => line_viewport_anchor(vp, grid, lines),
        _ => None,
    };
    if let Some((x, y)) = anchor {
        let norm_key = normalize_name_key(&name);
        insert_dedup_candidate(
            label_dedup,
            LabelCandidate {
                name,
                norm_key,
                x,
                y,
                priority,
                upstream_rank: rank,
                dist_to_center_px: dist_to_center(x, y),
                icon: LandmarkIcon::Place,
            },
        );
    }
}

fn classify_poi(
    feat: &DecodedFeature,
    class: &str,
    subclass: &str,
    vp: &Viewport,
    grid: &TileGridSpan,
    landmark_dedup: &mut BTreeMap<String, LabelCandidate>,
) {
    let rank = parse_rank(&feat.props);
    let prio_and_icon = match (class, subclass) {
        ("nature_reserve", _) => Some((1, LandmarkIcon::Park)),
        // Major cultural, ecological, and civic destinations
        ("museum", _) if rank <= 20 => Some((2, LandmarkIcon::Museum)),
        ("zoo", _) => Some((2, LandmarkIcon::Park)),
        ("park", "park") if rank <= 6 => Some((2, LandmarkIcon::Park)),
        // Notable coastal/scenic landmarks & historic sites
        ("beach", _) => Some((3, LandmarkIcon::Park)),
        ("harbor", _) if rank <= 5 => Some((3, LandmarkIcon::Harbor)),
        ("monument", _) | ("castle", _) if rank <= 10 => Some((3, LandmarkIcon::Museum)),
        ("attraction", "attraction") if rank <= 10 => Some((3, LandmarkIcon::Place)),
        // Commercial centers, secondary attractions & museums
        ("shop", "mall") if rank <= 28 => Some((4, LandmarkIcon::Shopping)),
        ("museum", _) => Some((4, LandmarkIcon::Museum)),
        ("attraction", _) | ("viewpoint", _) => Some((4, LandmarkIcon::Place)),
        ("grocery", "department_store") => Some((4, LandmarkIcon::Shopping)),
        ("park", "park") => Some((5, LandmarkIcon::Park)),
        ("stadium", _) => Some((5, LandmarkIcon::Place)),
        _ => None,
    };
    if let Some((priority, icon)) = prio_and_icon {
        insert_point_candidate(landmark_dedup, feat, vp, grid, 24.0, priority, icon);
    }
}

/// Classify decoded MVT features into fixed muted-color map layers, deduplicating and sorting
/// labels and landmarks deterministically.
pub fn classify_features(
    features: &[DecodedFeature],
    vp: &Viewport,
    grid: &TileGridSpan,
) -> ClassifiedFeatures {
    let mut out = ClassifiedFeatures {
        raw_feature_count: features.len(),
        ..Default::default()
    };
    let mut label_dedup: BTreeMap<String, LabelCandidate> = BTreeMap::new();
    let mut river_candidates: BTreeMap<String, LabelCandidate> = BTreeMap::new();
    let mut river_lines_by_name: BTreeMap<String, Vec<TileLine>> = BTreeMap::new();
    let mut river_lengths: BTreeMap<String, f64> = BTreeMap::new();
    let mut landmark_dedup: BTreeMap<String, LabelCandidate> = BTreeMap::new();

    for feat in features {
        let layer = feat.layer.as_str();
        let class = prop_str(&feat.props, "class");
        let subclass = prop_str(&feat.props, "subclass");
        let brunnel = prop_str(&feat.props, "brunnel");

        match layer {
            "landcover" | "landuse" => {
                if let (IntGeom::Polygons(polys), Some(kind)) =
                    (&feat.geom, classify_natural_zone(layer, class, subclass))
                {
                    push_polygons(
                        out.natural_zones.entry(kind).or_default(),
                        feat.rel_tx,
                        feat.rel_ty,
                        polys,
                    );
                }
            }
            "park" => classify_park(feat, vp, grid, &mut out, &mut landmark_dedup),
            "water" => {
                if !is_intermittent(&feat.props)
                    && !is_tunnel(&feat.props)
                    && class != "swimming_pool"
                {
                    if let IntGeom::Polygons(polys) = &feat.geom {
                        push_polygons(&mut out.water_areas, feat.rel_tx, feat.rel_ty, polys);
                    }
                }
            }
            "waterway" => {
                if !is_intermittent(&feat.props) && !is_tunnel(&feat.props) && class == "river" {
                    if let IntGeom::Lines(lines) = &feat.geom {
                        let seg_len = polyline_viewport_length(vp, grid, lines);
                        let name_opt = extract_preferred_name(&feat.props);
                        let key_name = name_opt
                            .as_deref()
                            .map(normalize_name_key)
                            .unwrap_or_else(|| "__unnamed__".to_string());
                        *river_lengths.entry(key_name.clone()).or_default() += seg_len;
                        push_lines(
                            river_lines_by_name.entry(key_name.clone()).or_default(),
                            feat.rel_tx,
                            feat.rel_ty,
                            LineStitchKey {
                                layer: layer.to_string(),
                                class: class.to_string(),
                                subclass: subclass.to_string(),
                                brunnel: brunnel.to_string(),
                            },
                            lines,
                        );
                        if let Some(name) = name_opt {
                            if let Some((x, y)) = line_viewport_anchor(vp, grid, lines) {
                                insert_dedup_candidate(
                                    &mut river_candidates,
                                    LabelCandidate {
                                        name,
                                        norm_key: key_name,
                                        x,
                                        y,
                                        priority: 2,
                                        upstream_rank: parse_rank(&feat.props),
                                        dist_to_center_px: dist_to_center(x, y),
                                        icon: LandmarkIcon::Place,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            "transportation" => classify_transportation(feat, class, subclass, brunnel, &mut out),
            "water_name" => classify_water_name(feat, class, vp, grid, &mut label_dedup),
            "place" if matches!(class, "island" | "archipelago" | "sea" | "ocean" | "bay") => {
                insert_point_candidate(
                    &mut label_dedup,
                    feat,
                    vp,
                    grid,
                    24.0,
                    2,
                    LandmarkIcon::Place,
                );
            }
            "mountain_peak" if class == "peak" => {
                insert_point_candidate(
                    &mut landmark_dedup,
                    feat,
                    vp,
                    grid,
                    24.0,
                    3,
                    LandmarkIcon::Peak,
                );
            }
            "poi" => classify_poi(feat, class, subclass, vp, grid, &mut landmark_dedup),
            _ => {}
        }
    }

    // Keep only major trunk rivers (>= 700 px viewport length) in both `#waterways` and `#labels`.
    for (norm_key, tile_lines) in river_lines_by_name {
        let len = river_lengths.get(&norm_key).copied().unwrap_or(0.0);
        if len >= MAJOR_RIVER_MIN_VIEWPORT_LEN_PX {
            out.waterways
                .entry(WaterwayKind::River)
                .or_default()
                .extend(tile_lines);
        }
    }
    for (norm_key, cand) in river_candidates {
        let len = river_lengths.get(&norm_key).copied().unwrap_or(0.0);
        if len >= MAJOR_RIVER_MIN_VIEWPORT_LEN_PX {
            insert_dedup_candidate(&mut label_dedup, cand);
        }
    }

    let _ = NORM_EXTENT;

    out.labels = sort_labels(label_dedup);
    out.landmarks = sort_landmarks(landmark_dedup);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::input::Coord;
    use crate::map::projection::TileCoord;

    #[test]
    fn normalizes_and_selects_traditional_chinese_first() {
        let mut props = BTreeMap::new();
        props.insert("name".into(), "Tamsui River".into());
        props.insert("name:zh-Hans".into(), "淡水河简".into());
        props.insert("name:zh".into(), "淡水河zh".into());
        props.insert("name:zh-Hant".into(), "  淡水河  ".into());
        assert_eq!(extract_preferred_name(&props).as_deref(), Some("淡水河"));

        assert_eq!(normalize_name_key("  Taipei   Park\tA "), "taipei park a");
    }

    #[test]
    fn dedups_closest_to_center_and_sorts_deterministically() {
        let vp = Viewport::new(
            Coord {
                lat: 25.0,
                lon: 121.5,
            },
            15,
        );
        let grid = vp.mvt_grid(128.0);
        // Find integer grid coordinates near center (600, 600)
        let center_tile = grid.tiles[grid.tiles.len() / 2];
        let (rx, ry) = (center_tile.0, center_tile.1);
        let make_poi =
            |name: &str, class: &str, subclass: &str, rank: &str, dx: i32| DecodedFeature {
                rel_tx: rx,
                rel_ty: ry,
                layer: "poi".into(),
                props: BTreeMap::from([
                    ("name:zh-Hant".into(), name.into()),
                    ("class".into(), class.into()),
                    ("subclass".into(), subclass.into()),
                    ("rank".into(), rank.into()),
                ]),
                geom: IntGeom::Point(rx * NORM_EXTENT + 2048 + dx, ry * NORM_EXTENT + 2048),
            };

        let feats = vec![
            make_poi("甲公園", "park", "park", "10", 500),
            make_poi("甲公園", "park", "park", "10", 0), // duplicate closer to center
            make_poi("自然保留區A", "nature_reserve", "", "50", 100),
            make_poi("商場B", "shop", "mall", "25", 0),
        ];
        let res = classify_features(&feats, &vp, &grid);
        assert_eq!(res.landmarks.len(), 3);
        // nature_reserve (prio 1) beats mall/museum (prio 2) beats neighborhood park (prio 5)
        assert_eq!(res.landmarks[0].name, "自然保留區A");
        assert_eq!(res.landmarks[1].name, "商場B");
        assert_eq!(res.landmarks[2].name, "甲公園");
        let _ = TileCoord { z: 14, x: 0, y: 0 };
    }
}
