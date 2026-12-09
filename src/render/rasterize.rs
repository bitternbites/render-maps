//! Isolated SVG rasterization and PNG encoding with physical DPI metadata.
//!
//! [`rasterize_svg_to_rgb`] enforces a 10 MB payload cap, disables system font
//! fallback so only the provided font bytes are used, and blocks all external
//! or data-URI image references. [`encode_png_with_phys`] writes a 24-bit RGB
//! PNG with a `pHYs` chunk matching the 70 mm print size (435 DPI).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg::{self, fontdb, Options, Tree};

use crate::error::RenderError;
use crate::style::{CANVAS_PX, FONT_FAMILY, LAND_RGB, MAX_SVG_BYTES};

/// Read an SVG file after verifying it does not exceed `MAX_SVG_BYTES` (10 MB).
pub fn read_svg_bounded(path: &Path) -> Result<String, RenderError> {
    let target = path.display().to_string();
    let meta = fs::metadata(path).map_err(|e| RenderError::CacheIo {
        target: target.clone(),
        message: format!("failed to stat SVG file: {e}"),
    })?;
    if meta.len() > MAX_SVG_BYTES {
        return Err(RenderError::SvgRasterize {
            target,
            message: format!(
                "SVG file size {} bytes exceeds maximum allowed {} bytes",
                meta.len(),
                MAX_SVG_BYTES
            ),
        });
    }
    fs::read_to_string(path).map_err(|e| RenderError::CacheIo {
        target,
        message: format!("failed to read SVG file: {e}"),
    })
}

/// Rasterize an SVG document to a 24-bit RGB buffer (`1200 * 1200 * 3`) using ONLY `font_bytes`.
/// Disables system font fallback and blocks all external/data image href resolution.
pub fn rasterize_svg_to_rgb(svg_str: &str, font_bytes: &[u8]) -> Result<Vec<u8>, RenderError> {
    if svg_str.len() as u64 > MAX_SVG_BYTES {
        return Err(RenderError::SvgRasterize {
            target: "<svg>".to_string(),
            message: format!(
                "SVG payload size {} bytes exceeds maximum allowed {} bytes",
                svg_str.len(),
                MAX_SVG_BYTES
            ),
        });
    }

    let mut db = fontdb::Database::new();
    db.load_font_data(font_bytes.to_vec());
    if db.is_empty() {
        return Err(RenderError::FontIntegrity {
            target: FONT_FAMILY.to_string(),
            message: "loaded font data yielded zero faces in fontdb".to_string(),
        });
    }
    db.set_sans_serif_family(FONT_FAMILY);
    db.set_serif_family(FONT_FAMILY);
    db.set_monospace_family(FONT_FAMILY);

    let mut opt = Options {
        font_family: FONT_FAMILY.to_string(),
        fontdb: Arc::new(db),
        resources_dir: None,
        ..Options::default()
    };
    opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
    opt.image_href_resolver.resolve_data = Box::new(|_, _, _| None);

    let tree = Tree::from_str(svg_str, &opt).map_err(|e| RenderError::SvgRasterize {
        target: "<svg>".to_string(),
        message: format!("usvg parse failed: {e}"),
    })?;

    let mut pixmap =
        Pixmap::new(CANVAS_PX, CANVAS_PX).ok_or_else(|| RenderError::SvgRasterize {
            target: "<pixmap>".to_string(),
            message: "failed to allocate 1200x1200 pixmap".to_string(),
        })?;
    // Pre-fill opaque land background so any transparent areas composite cleanly to 24-bit RGB.
    pixmap.fill(Color::from_rgba8(
        LAND_RGB[0],
        LAND_RGB[1],
        LAND_RGB[2],
        255,
    ));

    let size = tree.size();
    let sx = (CANVAS_PX as f32) / size.width().max(1.0);
    let sy = (CANVAS_PX as f32) / size.height().max(1.0);
    resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());

    let rgba = pixmap.data();
    let mut rgb = Vec::with_capacity((CANVAS_PX * CANVAS_PX * 3) as usize);
    for px in rgba.chunks_exact(4) {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    Ok(rgb)
}

/// Encode a 24-bit RGB buffer into PNG bytes with explicit `pHYs` chunk (`ppm` pixels per meter)
/// and `png::Compression::Fast`.
pub fn encode_png_with_phys(
    rgb: &[u8],
    width: u32,
    height: u32,
    ppm: u32,
) -> Result<Vec<u8>, RenderError> {
    let expected = (width as usize) * (height as usize) * 3;
    if rgb.len() != expected {
        return Err(RenderError::SvgRasterize {
            target: "<png>".to_string(),
            message: format!("RGB buffer length {} != expected {}", rgb.len(), expected),
        });
    }

    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        encoder.set_pixel_dims(Some(png::PixelDimensions {
            xppu: ppm,
            yppu: ppm,
            unit: png::Unit::Meter,
        }));
        let mut writer = encoder
            .write_header()
            .map_err(|e| RenderError::SvgRasterize {
                target: "<png>".to_string(),
                message: format!("failed to write PNG header: {e}"),
            })?;
        writer
            .write_image_data(rgb)
            .map_err(|e| RenderError::SvgRasterize {
                target: "<png>".to_string(),
                message: format!("failed to write PNG image data: {e}"),
            })?;
    }
    Ok(out)
}

/// Inspect `usvg` version support helper (keeps `usvg` import used for clarity).
#[allow(dead_code)]
fn _usvg_version_guard(_: &usvg::Options) {}
