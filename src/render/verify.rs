//! OSM raster tile stitching, bilinear cropping, and 50/50 overlay blending.
//!
//! [`decode_png_to_rgb`] normalizes palette, grayscale, and RGBA PNGs onto the
//! opaque land background. [`build_osm_basemap_rgb`] stitches 256x256 OSM
//! tiles and applies subpixel bilinear cropping to align with the 1200x1200
//! vector viewport before [`blend_overlay_50_50`] composites the two images.

use std::collections::BTreeMap;
use std::io::Cursor;

use crate::error::RenderError;
use crate::map::projection::{TileCoord, TileGridSpan};
use crate::style::{CANVAS_PX, LAND_RGB};

/// Decode any valid PNG (palette/indexed, grayscale, RGB, or RGBA) into 24-bit RGB `(width, height, rgb)`.
pub fn decode_png_to_rgb(bytes: &[u8], target: &str) -> Result<(u32, u32, Vec<u8>), RenderError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| RenderError::SvgRasterize {
        target: target.to_string(),
        message: format!("failed to decode PNG header: {e}"),
    })?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| RenderError::SvgRasterize {
            target: target.to_string(),
            message: format!("failed to decode PNG frame: {e}"),
        })?;
    let data = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;

    let rgb = match info.color_type {
        png::ColorType::Rgb => data.to_vec(),
        png::ColorType::Rgba => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for px in data.chunks_exact(4) {
                let a = px[3] as u16;
                let inv = 255 - a;
                out.push(((px[0] as u16 * a + LAND_RGB[0] as u16 * inv + 127) / 255) as u8);
                out.push(((px[1] as u16 * a + LAND_RGB[1] as u16 * inv + 127) / 255) as u8);
                out.push(((px[2] as u16 * a + LAND_RGB[2] as u16 * inv + 127) / 255) as u8);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for &g in data {
                out.push(g);
                out.push(g);
                out.push(g);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w * h * 3) as usize);
            for px in data.chunks_exact(2) {
                let g = px[0] as u16;
                let a = px[1] as u16;
                let inv = 255 - a;
                out.push(((g * a + LAND_RGB[0] as u16 * inv + 127) / 255) as u8);
                out.push(((g * a + LAND_RGB[1] as u16 * inv + 127) / 255) as u8);
                out.push(((g * a + LAND_RGB[2] as u16 * inv + 127) / 255) as u8);
            }
            out
        }
        other => {
            return Err(RenderError::SvgRasterize {
                target: target.to_string(),
                message: format!("unsupported PNG color type: {other:?}"),
            });
        }
    };

    Ok((w, h, rgb))
}

/// Stitch cached 256x256 OSM PNG tiles and perform exact subpixel bilinear crop to `1200x1200` RGB.
pub fn build_osm_basemap_rgb(
    tiles: &BTreeMap<TileCoord, Vec<u8>>,
    grid: &TileGridSpan,
    dx: f64,
    dy: f64,
) -> Result<Vec<u8>, RenderError> {
    let stitch_w = (grid.cols * 256) as usize;
    let stitch_h = (grid.rows * 256) as usize;
    let mut stitched = vec![0u8; stitch_w * stitch_h * 3];
    for px in stitched.chunks_exact_mut(3) {
        px[0] = 170;
        px[1] = 211;
        px[2] = 223;
    }

    for &(rel_tx, rel_ty, coord) in &grid.tiles {
        let target = format!("osm:{}/{}/{}", coord.z, coord.x, coord.y);
        let raw = tiles.get(&coord).ok_or_else(|| RenderError::CacheIo {
            target: target.clone(),
            message: "missing OSM raster tile in tile map".to_string(),
        })?;
        let (tw, th, tile_rgb) = decode_png_to_rgb(raw, &target)?;
        if tw != 256 || th != 256 {
            return Err(RenderError::SvgRasterize {
                target,
                message: format!("expected 256x256 OSM tile, got {tw}x{th}"),
            });
        }
        let dst_x0 = (rel_tx as usize) * 256;
        let dst_y0 = (rel_ty as usize) * 256;
        for row in 0..256usize {
            let src_start = row * 256 * 3;
            let dst_start = ((dst_y0 + row) * stitch_w + dst_x0) * 3;
            stitched[dst_start..dst_start + 256 * 3]
                .copy_from_slice(&tile_rgb[src_start..src_start + 256 * 3]);
        }
    }

    let out_w = CANVAS_PX as usize;
    let out_h = CANVAS_PX as usize;
    let mut out = vec![0u8; out_w * out_h * 3];
    let max_x = (stitch_w - 1) as isize;
    let max_y = (stitch_h - 1) as isize;

    for y in 0..out_h {
        let sy = (y as f64) + dy;
        let y0 = (sy.floor() as isize).clamp(0, max_y) as usize;
        let y1 = ((y0 as isize) + 1).clamp(0, max_y) as usize;
        let fy = (sy - y0 as f64).clamp(0.0, 1.0);
        let fy0 = 1.0 - fy;

        for x in 0..out_w {
            let sx = (x as f64) + dx;
            let x0 = (sx.floor() as isize).clamp(0, max_x) as usize;
            let x1 = ((x0 as isize) + 1).clamp(0, max_x) as usize;
            let fx = (sx - x0 as f64).clamp(0.0, 1.0);
            let fx0 = 1.0 - fx;

            let i00 = (y0 * stitch_w + x0) * 3;
            let i10 = (y0 * stitch_w + x1) * 3;
            let i01 = (y1 * stitch_w + x0) * 3;
            let i11 = (y1 * stitch_w + x1) * 3;
            let dst = (y * out_w + x) * 3;

            let w00 = fx0 * fy0;
            let w10 = fx * fy0;
            let w01 = fx0 * fy;
            let w11 = fx * fy;

            for c in 0..3 {
                let v = stitched[i00 + c] as f64 * w00
                    + stitched[i10 + c] as f64 * w10
                    + stitched[i01 + c] as f64 * w01
                    + stitched[i11 + c] as f64 * w11;
                out[dst + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    Ok(out)
}

/// Pure synchronous 50/50 channel blend of two `1200x1200` 24-bit RGB images.
pub fn blend_overlay_50_50(rendered_rgb: &[u8], osm_rgb: &[u8]) -> Result<Vec<u8>, RenderError> {
    let expected = (CANVAS_PX as usize) * (CANVAS_PX as usize) * 3;
    if rendered_rgb.len() != expected || osm_rgb.len() != expected {
        return Err(RenderError::SvgRasterize {
            target: "<overlay>".to_string(),
            message: format!(
                "expected RGB buffers of length {expected}, got {} and {}",
                rendered_rgb.len(),
                osm_rgb.len()
            ),
        });
    }
    let mut out = Vec::with_capacity(expected);
    for (&a, &b) in rendered_rgb.iter().zip(osm_rgb.iter()) {
        out.push(((a as u16 + b as u16 + 1) / 2) as u8);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_50_50_rounds_up_consistently() {
        let len = (CANVAS_PX * CANVAS_PX * 3) as usize;
        let a = vec![100u8; len];
        let b = vec![101u8; len];
        let blended = blend_overlay_50_50(&a, &b).unwrap();
        assert_eq!(blended[0], 101);
        assert_eq!(blended.len(), len);
    }
}
