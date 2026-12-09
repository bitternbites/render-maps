//! Mapbox Vector Tile decoding into a normalized relative integer tile grid.
//!
//! Transparently gunzips compressed tiles, filters to `TARGET_LAYERS`, scales
//! each tile's local extent to `NORM_EXTENT` (4096), and offsets coordinates
//! by `(rel_tx, rel_ty)` so adjacent tiles share an exact integer grid. Point
//! features outside `[0, extent)` are dropped to avoid tile-buffer duplicates.

use std::collections::BTreeMap;
use std::io::Read;

use flate2::read::GzDecoder;
use geo_types::Geometry;
use mvt_reader::feature::Value;
use mvt_reader::Reader;

use crate::error::RenderError;
use crate::map::projection::{TileCoord, TileGridSpan};
use crate::style::NORM_EXTENT;

pub const TARGET_LAYERS: &[&str] = &[
    "water",
    "waterway",
    "landcover",
    "landuse",
    "park",
    "transportation",
    "water_name",
    "place",
    "poi",
    "mountain_peak",
];

pub type IntRing = Vec<(i32, i32)>;
pub type IntPolygon = (IntRing, Vec<IntRing>);

#[derive(Debug, Clone, PartialEq)]
pub enum IntGeom {
    /// Point in normalized relative integer tile grid `(gx, gy)`.
    Point(i32, i32),
    /// Multi-polyline, each line is a sequence of `(gx, gy)` points.
    Lines(Vec<IntRing>),
    /// Multi-polygon: each polygon is `(exterior, interiors)` in normalized relative integer tile grid.
    Polygons(Vec<IntPolygon>),
}

#[derive(Debug, Clone)]
pub struct DecodedFeature {
    pub rel_tx: i32,
    pub rel_ty: i32,
    pub layer: String,
    pub props: BTreeMap<String, String>,
    pub geom: IntGeom,
}

fn maybe_gunzip(raw: &[u8], target: &str) -> Result<Vec<u8>, RenderError> {
    if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let mut decoder = GzDecoder::new(raw);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| RenderError::MvtDecode {
                target: target.to_string(),
                message: format!("failed to gunzip MVT tile: {e}"),
            })?;
        Ok(out)
    } else {
        Ok(raw.to_vec())
    }
}

fn value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Float(f) => f.to_string(),
        Value::Double(d) => d.to_string(),
        Value::Int(i) => i.to_string(),
        Value::UInt(u) => u.to_string(),
        Value::SInt(s) => s.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
    }
}

#[inline]
fn scale_coord(val: f32, extent: u32, rel_tile: i32) -> i32 {
    let scaled = ((val as f64) * (NORM_EXTENT as f64) / (extent as f64)).round() as i32;
    rel_tile * NORM_EXTENT + scaled
}

fn convert_geom(geom: &Geometry<f32>, extent: u32, rel_tx: i32, rel_ty: i32) -> Option<IntGeom> {
    let ext_f = extent as f32;
    match geom {
        Geometry::Point(p) => {
            // Filter point features strictly to tile interior `[0, extent)` to eliminate buffer duplicates.
            if p.x() < 0.0 || p.x() >= ext_f || p.y() < 0.0 || p.y() >= ext_f {
                return None;
            }
            Some(IntGeom::Point(
                scale_coord(p.x(), extent, rel_tx),
                scale_coord(p.y(), extent, rel_ty),
            ))
        }
        Geometry::MultiPoint(mp) => {
            for p in &mp.0 {
                if p.x() >= 0.0 && p.x() < ext_f && p.y() >= 0.0 && p.y() < ext_f {
                    return Some(IntGeom::Point(
                        scale_coord(p.x(), extent, rel_tx),
                        scale_coord(p.y(), extent, rel_ty),
                    ));
                }
            }
            None
        }
        Geometry::LineString(ls) => {
            let pts: Vec<(i32, i32)> =
                ls.0.iter()
                    .map(|c| {
                        (
                            scale_coord(c.x, extent, rel_tx),
                            scale_coord(c.y, extent, rel_ty),
                        )
                    })
                    .collect();
            if pts.len() >= 2 {
                Some(IntGeom::Lines(vec![pts]))
            } else {
                None
            }
        }
        Geometry::MultiLineString(mls) => {
            let lines: Vec<Vec<(i32, i32)>> = mls
                .0
                .iter()
                .filter_map(|ls| {
                    let pts: Vec<(i32, i32)> =
                        ls.0.iter()
                            .map(|c| {
                                (
                                    scale_coord(c.x, extent, rel_tx),
                                    scale_coord(c.y, extent, rel_ty),
                                )
                            })
                            .collect();
                    (pts.len() >= 2).then_some(pts)
                })
                .collect();
            if lines.is_empty() {
                None
            } else {
                Some(IntGeom::Lines(lines))
            }
        }
        Geometry::Polygon(poly) => {
            let ext: Vec<(i32, i32)> = poly
                .exterior()
                .0
                .iter()
                .map(|c| {
                    (
                        scale_coord(c.x, extent, rel_tx),
                        scale_coord(c.y, extent, rel_ty),
                    )
                })
                .collect();
            if ext.len() < 4 {
                return None;
            }
            let ints: Vec<Vec<(i32, i32)>> = poly
                .interiors()
                .iter()
                .filter_map(|ring| {
                    let pts: Vec<(i32, i32)> = ring
                        .0
                        .iter()
                        .map(|c| {
                            (
                                scale_coord(c.x, extent, rel_tx),
                                scale_coord(c.y, extent, rel_ty),
                            )
                        })
                        .collect();
                    (pts.len() >= 4).then_some(pts)
                })
                .collect();
            Some(IntGeom::Polygons(vec![(ext, ints)]))
        }
        Geometry::MultiPolygon(mpoly) => {
            let polys: Vec<_> = mpoly
                .0
                .iter()
                .filter_map(|poly| {
                    let ext: Vec<(i32, i32)> = poly
                        .exterior()
                        .0
                        .iter()
                        .map(|c| {
                            (
                                scale_coord(c.x, extent, rel_tx),
                                scale_coord(c.y, extent, rel_ty),
                            )
                        })
                        .collect();
                    if ext.len() < 4 {
                        return None;
                    }
                    let ints: Vec<Vec<(i32, i32)>> = poly
                        .interiors()
                        .iter()
                        .filter_map(|ring| {
                            let pts: Vec<(i32, i32)> = ring
                                .0
                                .iter()
                                .map(|c| {
                                    (
                                        scale_coord(c.x, extent, rel_tx),
                                        scale_coord(c.y, extent, rel_ty),
                                    )
                                })
                                .collect();
                            (pts.len() >= 4).then_some(pts)
                        })
                        .collect();
                    Some((ext, ints))
                })
                .collect();
            if polys.is_empty() {
                None
            } else {
                Some(IntGeom::Polygons(polys))
            }
        }
        _ => None,
    }
}

/// Decode all tiles in `grid` in deterministic row-major order, filtering non-target layers in a single pass.
pub fn decode_mvt_grid(
    grid: &TileGridSpan,
    raw_tiles: &BTreeMap<TileCoord, Vec<u8>>,
) -> Result<Vec<DecodedFeature>, RenderError> {
    let mut out = Vec::new();
    for &(rel_tx, rel_ty, tile) in &grid.tiles {
        let Some(raw) = raw_tiles.get(&tile) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let target = format!("{}/{}/{}", tile.z, tile.x, tile.y);
        let bytes = maybe_gunzip(raw, &target)?;
        let reader = Reader::new(bytes).map_err(|e| RenderError::MvtDecode {
            target: target.clone(),
            message: format!("MVT protobuf parse failed: {e}"),
        })?;

        let meta = reader
            .get_layer_metadata()
            .map_err(|e| RenderError::MvtDecode {
                target: target.clone(),
                message: format!("failed to read layer metadata: {e}"),
            })?;

        for layer_meta in meta {
            if !TARGET_LAYERS.contains(&layer_meta.name.as_str()) {
                continue;
            }
            let extent = layer_meta.extent.max(1);
            let features = reader.get_features(layer_meta.layer_index).map_err(|e| {
                RenderError::MvtDecode {
                    target: format!("{target}:{}", layer_meta.name),
                    message: format!("failed to decode layer features: {e}"),
                }
            })?;

            for feat in features {
                let Some(geom) = convert_geom(&feat.geometry, extent, rel_tx, rel_ty) else {
                    continue;
                };
                let mut props = BTreeMap::new();
                if let Some(map) = feat.properties {
                    for (k, v) in map {
                        let s = value_to_string(&v);
                        if !s.is_empty() {
                            props.insert(k, s);
                        }
                    }
                }
                out.push(DecodedFeature {
                    rel_tx,
                    rel_ty,
                    layer: layer_meta.name.clone(),
                    props,
                    geom,
                });
            }
        }
    }
    Ok(out)
}
