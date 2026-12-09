//! Web Mercator coordinate projection and tile grid span calculations.
//!
//! [`Viewport`] centers a 1200x1200 px canvas on a target coordinate at zoom
//! `14..=16` and computes deterministic row-major [`TileGridSpan`] grids for
//! both OpenFreeMap MVT tiles (capped at zoom 14) and OSM raster tiles.

use std::f64::consts::PI;

use crate::io::input::Coord;
use crate::style::{CANVAS_PX, MAX_MVT_ZOOM, NORM_EXTENT, TILE_SIZE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone)]
pub struct TileGridSpan {
    pub z: u8,
    pub tx_min_unwrapped: i64,
    pub ty_min: u32,
    pub cols: u32,
    pub rows: u32,
    /// `(rel_tx, rel_ty, wrapped_tile_coord)` in deterministic row-major order.
    pub tiles: Vec<(i32, i32, TileCoord)>,
}

#[derive(Debug, Clone, Copy)]
pub struct Viewport {
    pub center: Coord,
    pub zoom: u8,
    pub width: u32,
    pub height: u32,
    pub origin_world_x: f64,
    pub origin_world_y: f64,
}

pub fn latlon_to_world_px(lat: f64, lon: f64, zoom: u8) -> (f64, f64) {
    let n = TILE_SIZE * (1u64 << zoom) as f64;
    let wx = (lon + 180.0) / 360.0 * n;
    let lat_rad = lat.to_radians();
    let wy = (1.0 - lat_rad.tan().asinh() / PI) / 2.0 * n;
    (wx, wy)
}

pub fn world_px_to_latlon(wx: f64, wy: f64, zoom: u8) -> Coord {
    let n = TILE_SIZE * (1u64 << zoom) as f64;
    let lon = wx / n * 360.0 - 180.0;
    let lat_rad = (PI * (1.0 - 2.0 * wy / n)).sinh().atan();
    Coord {
        lat: lat_rad.to_degrees(),
        lon,
    }
}

impl Viewport {
    pub fn new(center: Coord, zoom: u8) -> Self {
        let (cx, cy) = latlon_to_world_px(center.lat, center.lon, zoom);
        let width = CANVAS_PX;
        let height = CANVAS_PX;
        Self {
            center,
            zoom,
            width,
            height,
            origin_world_x: cx - (width as f64) / 2.0,
            origin_world_y: cy - (height as f64) / 2.0,
        }
    }

    pub fn latlon_to_viewport_px(&self, lat: f64, lon: f64) -> (f64, f64) {
        let (wx, wy) = latlon_to_world_px(lat, lon, self.zoom);
        (wx - self.origin_world_x, wy - self.origin_world_y)
    }

    /// Compute the MVT tile grid (`z_mvt = min(zoom, 14)`) covering viewport + `margin_px`.
    pub fn mvt_grid(&self, margin_px: f64) -> TileGridSpan {
        let z_mvt = self.zoom.min(MAX_MVT_ZOOM);
        let scale = (1u64 << (self.zoom - z_mvt)) as f64;
        let left = (self.origin_world_x - margin_px) / scale;
        let right = (self.origin_world_x + self.width as f64 + margin_px) / scale;
        let top = (self.origin_world_y - margin_px) / scale;
        let bottom = (self.origin_world_y + self.height as f64 + margin_px) / scale;
        Self::build_grid(z_mvt, left, top, right, bottom)
    }

    /// Compute the OSM raster tile grid (`z_osm = zoom`) covering `[origin ..= origin + 1200]`
    /// to support `+1 px` bilinear interpolation at the right/bottom boundary.
    pub fn osm_grid(&self) -> (TileGridSpan, f64, f64) {
        let left = self.origin_world_x;
        let top = self.origin_world_y;
        let right = self.origin_world_x + self.width as f64;
        let bottom = self.origin_world_y + self.height as f64;
        let grid = Self::build_grid(self.zoom, left, top, right, bottom);
        let dx = self.origin_world_x - (grid.tx_min_unwrapped as f64) * TILE_SIZE;
        let dy = self.origin_world_y - (grid.ty_min as f64) * TILE_SIZE;
        (grid, dx, dy)
    }

    fn build_grid(z: u8, left: f64, top: f64, right: f64, bottom: f64) -> TileGridSpan {
        let n_tiles = 1i64 << z;
        let tx_min = (left / TILE_SIZE).floor() as i64;
        let tx_max = (right / TILE_SIZE).floor() as i64;
        let ty_min = ((top / TILE_SIZE).floor() as i64).clamp(0, n_tiles - 1) as u32;
        let ty_max = ((bottom / TILE_SIZE).floor() as i64).clamp(0, n_tiles - 1) as u32;

        let cols = (tx_max - tx_min + 1).max(1) as u32;
        let rows = (ty_max - ty_min + 1).max(1);
        let mut tiles = Vec::with_capacity((cols * rows) as usize);

        for ty in ty_min..=ty_max {
            for tx in tx_min..=tx_max {
                let wrapped_x = tx.rem_euclid(n_tiles) as u32;
                let rel_tx = (tx - tx_min) as i32;
                let rel_ty = (ty - ty_min) as i32;
                tiles.push((
                    rel_tx,
                    rel_ty,
                    TileCoord {
                        z,
                        x: wrapped_x,
                        y: ty,
                    },
                ));
            }
        }

        TileGridSpan {
            z,
            tx_min_unwrapped: tx_min,
            ty_min,
            cols,
            rows,
            tiles,
        }
    }

    /// Map a normalized integer coordinate `(gx, gy)` relative to `grid` (`NORM_EXTENT = 4096` per tile)
    /// into viewport pixel coordinates `(x, y)`.
    pub fn grid_int_to_viewport_px(&self, grid: &TileGridSpan, gx: f64, gy: f64) -> (f64, f64) {
        let scale = (1u64 << (self.zoom - grid.z)) as f64;
        let px_per_unit = (TILE_SIZE * scale) / (NORM_EXTENT as f64);
        let world_x = (grid.tx_min_unwrapped as f64) * TILE_SIZE * scale + gx * px_per_unit;
        let world_y = (grid.ty_min as f64) * TILE_SIZE * scale + gy * px_per_unit;
        (world_x - self.origin_world_x, world_y - self.origin_world_y)
    }

    /// Meters per viewport pixel at the viewport's center latitude.
    pub fn meters_per_px(&self) -> f64 {
        156_543.033_92 * self.center.lat.to_radians().cos() / ((1u64 << self.zoom) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bali_metadata_origin_matches_spec() {
        let vp = Viewport::new(
            Coord {
                lat: 25.1676167,
                lon: 121.4200611,
            },
            15,
        );
        assert!((vp.origin_world_x - 7022996.5).abs() < 0.05);
        assert!((vp.origin_world_y - 3587433.1).abs() < 0.05);
        let (mx, my) = vp.latlon_to_viewport_px(25.1676167, 121.4200611);
        assert!((mx - 600.0).abs() < 1e-6);
        assert!((my - 600.0).abs() < 1e-6);
    }

    #[test]
    fn mvt_grid_handles_antimeridian_and_bounds() {
        let vp = Viewport::new(
            Coord {
                lat: 0.0,
                lon: 179.99,
            },
            15,
        );
        let grid = vp.mvt_grid(128.0);
        assert_eq!(grid.z, 14);
        assert!(grid.tiles.iter().any(|(_, _, t)| t.x == 0));
        assert!(grid.tiles.iter().any(|(_, _, t)| t.x == (1 << 14) - 1));
    }

    #[test]
    fn osm_grid_covers_plus_one_bilinear_edge() {
        let vp = Viewport::new(
            Coord {
                lat: 25.1676167,
                lon: 121.4200611,
            },
            15,
        );
        let (grid, dx, dy) = vp.osm_grid();
        assert!((0.0..256.0).contains(&dx));
        assert!((0.0..256.0).contains(&dy));
        // Bilinear sampling accesses floor(dx + 1199) + 1 <= cols * 256 - 1
        assert!((dx + 1200.0).floor() < (grid.cols * 256) as f64);
        assert!((dy + 1200.0).floor() < (grid.rows * 256) as f64);
    }
}
