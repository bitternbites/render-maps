//! Deterministic muted-color ecology map generator for 70 mm square prints.
//!
//! This crate turns a Google Maps coordinate link (or pre-fetched vector tiles)
//! into a 1200x1200 px (435 DPI) vector SVG, a rasterized 24-bit RGB PNG, and
//! an optional 50/50 OpenStreetMap verification overlay.
//!
//! # Pipeline Overview
//!
//! 1. [`io`] parses coordinates, manages the XDG cache, and fetches OpenFreeMap
//!    MVT tiles, OSM verification tiles, and the locked CJK font.
//! 2. [`map`] projects coordinates, decodes and classifies MVT features, merges
//!    and smooths geometry across tile boundaries, and places labels.
//! 3. [`render`] emits the vector SVG, rasterizes it with an isolated font
//!    database, and composites optional OSM verification overlays.
//!
//! Library callers and deterministic tests can bypass network I/O via
//! [`render_from_tiles`].

pub mod error;
pub mod io;
pub mod map;
pub mod render;
pub mod style;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::error::RenderError;
use crate::io::cache::{CacheStore, StagedTempFile};
use crate::io::fetch::{load_cached_font, CacheStats, Fetcher};
use crate::io::input::{default_stem, parse_google_maps_url, validate_stem, Coord};
use crate::map::classify::{classify_features, ClassifiedFeatures};
use crate::map::geometry::{build_geometry, DriftMetrics, ProcessedGeometry};
use crate::map::layout::{CollisionPlacer, LayoutResult, TextMeasurer};
use crate::map::mvt::decode_mvt_grid;
use crate::map::projection::{TileCoord, Viewport};
use crate::render::rasterize::{encode_png_with_phys, rasterize_svg_to_rgb, read_svg_bounded};
use crate::render::svg_emit::emit_svg;
use crate::render::verify::{blend_overlay_50_50, build_osm_basemap_rgb, decode_png_to_rgb};
use crate::style::{CANVAS_PX, FONT_SHA256, MAX_ZOOM, MIN_ZOOM, MVT_MARGIN_PX, PNG_PHYS_PPM};

/// Controls where `run_render_with` and `run_rasterize_with` obtain the locked CJK font bytes.
#[derive(Debug, Clone, Copy)]
pub enum FontSource<'a> {
    /// Provision and verify `NotoSansCJKtc-Regular.otf` in `$XDG_CACHE_HOME/render-maps/v1/fonts/`.
    CachedLocked,
    /// Inject an in-memory font buffer (e.g. `< 100 KB` subset fixture in offline tests).
    InMemory(&'a [u8]),
}

#[derive(Debug, Clone)]
pub struct RenderArgs {
    pub url: String,
    pub out_dir: PathBuf,
    pub name: Option<String>,
    pub zoom: u8,
    pub no_verify: bool,
    pub refresh: bool,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct RasterizeArgs {
    pub svg_path: PathBuf,
    pub out_png: Option<PathBuf>,
    pub osm_png: Option<PathBuf>,
    pub overlay_png: Option<PathBuf>,
    pub force: bool,
}

#[derive(Debug, Clone)]
pub struct OfflineRenderOutput {
    pub svg: String,
    pub png: Vec<u8>,
    pub osm_png: Option<Vec<u8>>,
    pub overlay_png: Option<Vec<u8>>,
    pub drift: DriftMetrics,
    pub layout: LayoutResult,
    pub raw_feature_count: usize,
}

struct FinalizedRender {
    svg: String,
    png: Vec<u8>,
    osm_png: Option<Vec<u8>>,
    overlay_png: Option<Vec<u8>>,
    layout: LayoutResult,
}

/// Shared deterministic Phase 2 pipeline: label placement -> SVG -> PNG (+ optional 50/50 overlay).
fn finalize_render(
    vp: &Viewport,
    classified: &ClassifiedFeatures,
    geom: &ProcessedGeometry,
    font_bytes: &[u8],
    osm_rgb_opt: Option<&[u8]>,
) -> Result<FinalizedRender, RenderError> {
    let measurer = TextMeasurer::new(font_bytes)?;
    let layout =
        CollisionPlacer::new().place_all(&classified.labels, &classified.landmarks, &measurer);
    let svg = emit_svg(vp, geom, &layout);
    let rendered_rgb = rasterize_svg_to_rgb(&svg, font_bytes)?;
    let png = encode_png_with_phys(&rendered_rgb, CANVAS_PX, CANVAS_PX, PNG_PHYS_PPM)?;

    let (osm_png, overlay_png) = if let Some(osm_rgb) = osm_rgb_opt {
        let overlay_rgb = blend_overlay_50_50(&rendered_rgb, osm_rgb)?;
        (
            Some(encode_png_with_phys(
                osm_rgb,
                CANVAS_PX,
                CANVAS_PX,
                PNG_PHYS_PPM,
            )?),
            Some(encode_png_with_phys(
                &overlay_rgb,
                CANVAS_PX,
                CANVAS_PX,
                PNG_PHYS_PPM,
            )?),
        )
    } else {
        (None, None)
    };

    Ok(FinalizedRender {
        svg,
        png,
        osm_png,
        overlay_png,
        layout,
    })
}

/// Pure offline rendering entrypoint for deterministic tests and library callers.
pub fn render_from_tiles(
    coord: Coord,
    zoom: u8,
    raw_mvt_tiles: &BTreeMap<TileCoord, Vec<u8>>,
    raw_osm_tiles: Option<&BTreeMap<TileCoord, Vec<u8>>>,
    font_bytes: &[u8],
) -> Result<OfflineRenderOutput, RenderError> {
    if !(MIN_ZOOM..=MAX_ZOOM).contains(&zoom) {
        return Err(RenderError::InvalidInput {
            target: format!("zoom={zoom}"),
            message: format!("zoom must be within {MIN_ZOOM}..={MAX_ZOOM}"),
        });
    }

    let vp = Viewport::new(coord, zoom);
    let mvt_grid = vp.mvt_grid(MVT_MARGIN_PX);
    let decoded = decode_mvt_grid(&mvt_grid, raw_mvt_tiles)?;
    let classified = classify_features(&decoded, &vp, &mvt_grid);
    let geom = build_geometry(&classified, &vp, &mvt_grid);

    let osm_rgb = if let Some(osm_tiles) = raw_osm_tiles {
        let (osm_grid, dx, dy) = vp.osm_grid();
        Some(build_osm_basemap_rgb(osm_tiles, &osm_grid, dx, dy)?)
    } else {
        None
    };

    let finalized = finalize_render(&vp, &classified, &geom, font_bytes, osm_rgb.as_deref())?;

    Ok(OfflineRenderOutput {
        svg: finalized.svg,
        png: finalized.png,
        osm_png: finalized.osm_png,
        overlay_png: finalized.overlay_png,
        drift: geom.drift,
        layout: finalized.layout,
        raw_feature_count: classified.raw_feature_count,
    })
}

/// Pure offline SVG rasterization entrypoint (with optional 50/50 OSM overlay blending).
pub fn rasterize_with_font(
    svg_str: &str,
    font_bytes: &[u8],
    osm_png_bytes: Option<&[u8]>,
) -> Result<(Vec<u8>, Option<Vec<u8>>), RenderError> {
    let rendered_rgb = rasterize_svg_to_rgb(svg_str, font_bytes)?;
    let png = encode_png_with_phys(&rendered_rgb, CANVAS_PX, CANVAS_PX, PNG_PHYS_PPM)?;

    let overlay_png = if let Some(osm_bytes) = osm_png_bytes {
        let (w, h, osm_rgb) = decode_png_to_rgb(osm_bytes, "<osm-png>")?;
        if w != CANVAS_PX || h != CANVAS_PX {
            return Err(RenderError::InvalidInput {
                target: "<osm-png>".to_string(),
                message: format!(
                    "OSM verification image must be {CANVAS_PX}x{CANVAS_PX}, got {w}x{h}"
                ),
            });
        }
        let overlay_rgb = blend_overlay_50_50(&rendered_rgb, &osm_rgb)?;
        Some(encode_png_with_phys(
            &overlay_rgb,
            CANVAS_PX,
            CANVAS_PX,
            PNG_PHYS_PPM,
        )?)
    } else {
        None
    };

    Ok((png, overlay_png))
}

fn commit_staged_files(
    items: Vec<(PathBuf, Vec<u8>)>,
    force: bool,
) -> Result<Vec<PathBuf>, RenderError> {
    let mut staged: Vec<StagedTempFile> = Vec::with_capacity(items.len());
    for (path, bytes) in items {
        staged.push(StagedTempFile::write(path, &bytes)?);
    }

    let mut committed: Vec<PathBuf> = Vec::with_capacity(staged.len());
    for file in staged {
        let path = file.target().to_path_buf();
        let res = if force {
            file.commit_replace(true)
        } else {
            file.commit_no_clobber(true)
        };
        if let Err(err) = res {
            if !committed.is_empty() {
                tracing::error!(
                    committed = ?committed,
                    failed_target = %path.display(),
                    "commit aborted partway; previously committed files remain on disk"
                );
            }
            return Err(err);
        }
        committed.push(path);
    }
    Ok(committed)
}

/// Top-level CLI `render` entrypoint using XDG cache and default production endpoints.
pub async fn run_render(args: RenderArgs) -> Result<Vec<PathBuf>, RenderError> {
    let cache = CacheStore::from_env()?;
    let fetcher = Fetcher::new()?;
    run_render_with(args, cache, fetcher, FontSource::CachedLocked).await
}

/// Parameterized `render` orchestrator (Phase 1 `tokio::try_join!` -> Phase 2 single `spawn_blocking`).
pub async fn run_render_with(
    args: RenderArgs,
    cache: CacheStore,
    fetcher: Fetcher,
    font_source: FontSource<'_>,
) -> Result<Vec<PathBuf>, RenderError> {
    if !(MIN_ZOOM..=MAX_ZOOM).contains(&args.zoom) {
        return Err(RenderError::InvalidInput {
            target: format!("--zoom {}", args.zoom),
            message: format!("zoom must be within {MIN_ZOOM}..={MAX_ZOOM}"),
        });
    }

    let coord = parse_google_maps_url(&args.url)?;
    let stem = match args.name.as_deref() {
        Some(s) => validate_stem(s)?.to_string(),
        None => default_stem(coord, args.zoom),
    };

    let svg_path = args.out_dir.join(format!("{stem}.svg"));
    let png_path = args.out_dir.join(format!("{stem}.png"));
    let osm_path = args.out_dir.join(format!("{stem}-osm.png"));
    let overlay_path = args.out_dir.join(format!("{stem}-overlay.png"));

    if !args.force {
        let mut targets = vec![&svg_path, &png_path];
        if !args.no_verify {
            targets.push(&osm_path);
            targets.push(&overlay_path);
        }
        for p in targets {
            if p.exists() {
                return Err(RenderError::OutputExists { path: p.clone() });
            }
        }
    }

    let vp = Viewport::new(coord, args.zoom);
    let mvt_grid = vp.mvt_grid(MVT_MARGIN_PX);
    let mvt_coords: Vec<TileCoord> = mvt_grid.tiles.iter().map(|&(_, _, t)| t).collect();
    let (osm_grid, osm_dx, osm_dy) = vp.osm_grid();
    let osm_coords: Vec<TileCoord> = osm_grid.tiles.iter().map(|&(_, _, t)| t).collect();

    let in_memory_font: Option<Arc<Vec<u8>>> = match font_source {
        FontSource::CachedLocked => None,
        FontSource::InMemory(bytes) => Some(Arc::new(bytes.to_vec())),
    };

    tracing::info!(
        lat = coord.lat,
        lon = coord.lon,
        zoom = args.zoom,
        no_verify = args.no_verify,
        "starting Phase 1 (font + MVT geometry + optional OSM basemap)"
    );
    let p1_start = Instant::now();

    // Phase 1 Branch 1: Font provisioning
    let font_fut = {
        let fetcher = fetcher.clone();
        let cache = cache.clone();
        async move {
            if let Some(mem) = in_memory_font {
                Ok(mem)
            } else {
                fetcher.ensure_font(&cache).await
            }
        }
    };

    // Phase 1 Branch 2: MVT fetch -> decode -> classify -> geometry build
    let mvt_fut = {
        let fetcher = fetcher.clone();
        let cache = cache.clone();
        let vp_clone = vp;
        let grid_clone = mvt_grid.clone();
        let refresh = args.refresh;
        async move {
            let (raw_tiles, stats) = fetcher
                .fetch_mvt_tiles(&cache, &mvt_coords, refresh)
                .await?;
            let (classified, geom) = tokio::task::spawn_blocking(
                move || -> Result<(ClassifiedFeatures, ProcessedGeometry), RenderError> {
                    let decoded = decode_mvt_grid(&grid_clone, &raw_tiles)?;
                    let classified = classify_features(&decoded, &vp_clone, &grid_clone);
                    let geom = build_geometry(&classified, &vp_clone, &grid_clone);
                    Ok((classified, geom))
                },
            )
            .await
            .map_err(|e| RenderError::MvtDecode {
                target: "mvt_geometry".to_string(),
                message: format!("MVT geometry task panicked: {e}"),
            })??;
            Ok::<(ClassifiedFeatures, ProcessedGeometry, CacheStats), RenderError>((
                classified, geom, stats,
            ))
        }
    };

    // Phase 1 Branch 3: Optional OSM verification basemap fetch + bilinear crop
    let osm_fut = {
        let fetcher = fetcher.clone();
        let cache = cache.clone();
        let no_verify = args.no_verify;
        let refresh = args.refresh;
        async move {
            if no_verify {
                return Ok::<Option<(Vec<u8>, CacheStats)>, RenderError>(None);
            }
            let (raw_tiles, stats) = fetcher
                .fetch_osm_tiles(&cache, &osm_coords, refresh)
                .await?;
            let osm_rgb = tokio::task::spawn_blocking(move || {
                build_osm_basemap_rgb(&raw_tiles, &osm_grid, osm_dx, osm_dy)
            })
            .await
            .map_err(|e| RenderError::SvgRasterize {
                target: "osm_stitch".to_string(),
                message: format!("OSM basemap stitch task panicked: {e}"),
            })??;
            Ok(Some((osm_rgb, stats)))
        }
    };

    let (font_bytes, (classified, geom, mvt_stats), osm_opt) =
        tokio::try_join!(font_fut, mvt_fut, osm_fut)?;

    let p1_ms = p1_start.elapsed().as_millis() as u64;
    tracing::debug!(
        phase1_ms = p1_ms,
        mvt_hits = mvt_stats.hits,
        mvt_misses = mvt_stats.misses,
        osm_hits = osm_opt.as_ref().map(|(_, s)| s.hits).unwrap_or(0),
        osm_misses = osm_opt.as_ref().map(|(_, s)| s.misses).unwrap_or(0),
        raw_features = classified.raw_feature_count,
        drift_max_px = format_args!("{:.3}", geom.drift.max_px),
        drift_p95_px = format_args!("{:.3}", geom.drift.p95_px),
        drift_max_m = format_args!("{:.2}", geom.drift.max_meters),
        smooth_fallbacks = geom.drift.fallback_count,
        "Phase 1 complete"
    );

    // Phase 2: Single-threaded deterministic layout -> SVG -> resvg -> PNG (+ optional 50/50 overlay)
    let p2_start = Instant::now();
    let osm_rgb_opt = osm_opt.map(|(rgb, _)| rgb);

    let p2 = tokio::task::spawn_blocking(move || {
        finalize_render(&vp, &classified, &geom, &font_bytes, osm_rgb_opt.as_deref())
    })
    .await
    .map_err(|e| RenderError::SvgRasterize {
        target: "phase2".to_string(),
        message: format!("Phase 2 render task panicked: {e}"),
    })??;
    let FinalizedRender {
        svg: svg_str,
        png: png_bytes,
        osm_png: osm_png_opt,
        overlay_png: overlay_png_opt,
        layout: layout_res,
    } = p2;

    let p2_ms = p2_start.elapsed().as_millis() as u64;
    tracing::debug!(
        phase2_ms = p2_ms,
        svg_bytes = svg_str.len(),
        placed_labels = layout_res.labels.len(),
        placed_landmarks = layout_res.landmarks.len(),
        dropped_total = layout_res.report.dropped.len(),
        "Phase 2 complete"
    );
    for d in &layout_res.report.dropped {
        tracing::debug!(
            kind = d.kind,
            name = %d.name,
            reason = d.reason.as_str(),
            "dropped candidate during collision layout"
        );
    }

    let mut outputs: Vec<(PathBuf, Vec<u8>)> =
        vec![(svg_path, svg_str.into_bytes()), (png_path, png_bytes)];
    if let (Some(osm_bytes), Some(overlay_bytes)) = (osm_png_opt, overlay_png_opt) {
        outputs.push((osm_path, osm_bytes));
        outputs.push((overlay_path, overlay_bytes));
    }

    let committed = commit_staged_files(outputs, args.force)?;
    for p in &committed {
        tracing::info!(path = %p.display(), "wrote output file");
    }
    Ok(committed)
}

fn default_rasterize_out_path(svg_path: &Path) -> PathBuf {
    svg_path.with_extension("png")
}

struct PreparedRasterize {
    svg_path: PathBuf,
    svg_str: String,
    out_png: PathBuf,
    overlay_png: Option<PathBuf>,
    osm_bytes: Option<Vec<u8>>,
    force: bool,
}

fn prepare_rasterize(args: RasterizeArgs) -> Result<PreparedRasterize, RenderError> {
    if args.osm_png.is_some() != args.overlay_png.is_some() {
        return Err(RenderError::InvalidInput {
            target: "--osm / --overlay".to_string(),
            message: "--osm and --overlay must be provided together".to_string(),
        });
    }

    let out_png = args
        .out_png
        .unwrap_or_else(|| default_rasterize_out_path(&args.svg_path));

    if !args.force {
        if out_png.exists() {
            return Err(RenderError::OutputExists { path: out_png });
        }
        if let Some(ref ov) = args.overlay_png {
            if ov.exists() {
                return Err(RenderError::OutputExists { path: ov.clone() });
            }
        }
    }

    let svg_str = read_svg_bounded(&args.svg_path)?;
    let osm_bytes = if let Some(ref osm_path) = args.osm_png {
        Some(fs::read(osm_path).map_err(|e| RenderError::CacheIo {
            target: osm_path.display().to_string(),
            message: format!("failed to read OSM verification PNG: {e}"),
        })?)
    } else {
        None
    };

    Ok(PreparedRasterize {
        svg_path: args.svg_path,
        svg_str,
        out_png,
        overlay_png: args.overlay_png,
        osm_bytes,
        force: args.force,
    })
}

/// Top-level CLI `rasterize` entrypoint using XDG cache and default locked font.
/// Validates inputs first and avoids constructing an HTTP client when the locked font is cached.
pub async fn run_rasterize(args: RasterizeArgs) -> Result<Vec<PathBuf>, RenderError> {
    let prep = prepare_rasterize(args)?;
    let cache = CacheStore::from_env()?;
    let font_bytes = match load_cached_font(&cache, FONT_SHA256).await? {
        Some(cached) => cached,
        None => Fetcher::new()?.ensure_font(&cache).await?,
    };
    finish_rasterize(prep, font_bytes).await
}

/// Parameterized `rasterize` orchestrator supporting offline font injection in tests.
pub async fn run_rasterize_with(
    args: RasterizeArgs,
    cache: CacheStore,
    fetcher: Fetcher,
    font_source: FontSource<'_>,
) -> Result<Vec<PathBuf>, RenderError> {
    let prep = prepare_rasterize(args)?;
    let font_bytes: Arc<Vec<u8>> = match font_source {
        FontSource::CachedLocked => fetcher.ensure_font(&cache).await?,
        FontSource::InMemory(b) => Arc::new(b.to_vec()),
    };
    finish_rasterize(prep, font_bytes).await
}

async fn finish_rasterize(
    prep: PreparedRasterize,
    font_bytes: Arc<Vec<u8>>,
) -> Result<Vec<PathBuf>, RenderError> {
    let svg_path = prep.svg_path;
    let svg_str = prep.svg_str;
    let osm_bytes = prep.osm_bytes;
    let (png_bytes, overlay_bytes_opt) = tokio::task::spawn_blocking(move || {
        rasterize_with_font(&svg_str, &font_bytes, osm_bytes.as_deref())
    })
    .await
    .map_err(|e| RenderError::SvgRasterize {
        target: svg_path.display().to_string(),
        message: format!("rasterize task panicked: {e}"),
    })??;

    let mut outputs = vec![(prep.out_png, png_bytes)];
    if let (Some(ov_path), Some(ov_bytes)) = (prep.overlay_png, overlay_bytes_opt) {
        outputs.push((ov_path, ov_bytes));
    }

    let committed = commit_staged_files(outputs, prep.force)?;
    for p in &committed {
        tracing::info!(path = %p.display(), "wrote output file");
    }
    Ok(committed)
}
