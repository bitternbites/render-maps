use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use render_maps::error::RenderError;
use render_maps::io::cache::CacheStore;
use render_maps::io::fetch::{sha256_hex, Fetcher};
use render_maps::io::input::{parse_google_maps_url, validate_stem, Coord};
use render_maps::map::projection::{latlon_to_world_px, TileCoord, Viewport};
use render_maps::render::rasterize::{encode_png_with_phys, rasterize_svg_to_rgb};
use render_maps::render::verify::decode_png_to_rgb;
use render_maps::style::{
    CANVAS_PX, MAX_SMOOTH_DRIFT_PX, MAX_SVG_BYTES, MVT_MARGIN_PX, PNG_PHYS_PPM,
};
use render_maps::{
    rasterize_with_font, render_from_tiles, run_rasterize_with, run_render_with, FontSource,
    RasterizeArgs, RenderArgs,
};

fn subset_font() -> Vec<u8> {
    fs::read("tests/fixtures/fonts/test-cjk-subset.otf")
        .expect("tests/fixtures/fonts/test-cjk-subset.otf must exist")
}

fn load_fixture_mvt(dir: &str, coord: Coord, zoom: u8) -> BTreeMap<TileCoord, Vec<u8>> {
    let vp = Viewport::new(coord, zoom);
    let grid = vp.mvt_grid(MVT_MARGIN_PX);
    let mut map = BTreeMap::new();
    for &(_, _, tile) in &grid.tiles {
        let p = Path::new(dir)
            .join(tile.z.to_string())
            .join(tile.x.to_string())
            .join(format!("{}.pbf", tile.y));
        let bytes = fs::read(&p).unwrap_or_else(|e| panic!("missing fixture {}: {e}", p.display()));
        map.insert(tile, bytes);
    }
    map
}

fn synthetic_osm_tiles(coord: Coord, zoom: u8) -> BTreeMap<TileCoord, Vec<u8>> {
    let vp = Viewport::new(coord, zoom);
    let (grid, _, _) = vp.osm_grid();
    let mut rgb = vec![0u8; 256 * 256 * 3];
    for y in 0..256usize {
        for x in 0..256usize {
            let idx = (y * 256 + x) * 3;
            rgb[idx] = ((x + y) % 256) as u8;
            rgb[idx + 1] = 200;
            rgb[idx + 2] = 180;
        }
    }
    let tile_png = encode_png_with_phys(&rgb, 256, 256, 3780).unwrap();
    let mut map = BTreeMap::new();
    for &(_, _, tile) in &grid.tiles {
        map.insert(tile, tile_png.clone());
    }
    map
}

fn inspect_png_header(
    png_bytes: &[u8],
) -> (u32, u32, png::ColorType, Option<png::PixelDimensions>) {
    let decoder = png::Decoder::new(png_bytes);
    let reader = decoder.read_info().expect("valid PNG");
    let info = reader.info();
    (info.width, info.height, info.color_type, info.pixel_dims)
}

/// Extract numeric coordinate tokens from SVG `<path d="...">` attributes and verify all lie in `[-16, 1216]`.
fn assert_all_svg_path_coords_in_clip_box(svg: &str) {
    let mut rest = svg;
    while let Some(pos) = rest.find(" d=\"") {
        let after = &rest[pos + 4..];
        let end = after.find('"').expect("closing quote on path d");
        let d = &after[..end];
        for token in
            d.split(|c: char| c.is_ascii_whitespace() || c == ',' || c.is_ascii_alphabetic())
        {
            if token.is_empty() {
                continue;
            }
            let val: f64 = token
                .parse()
                .unwrap_or_else(|e| panic!("unparseable path number '{token}': {e}"));
            assert!(
                (-16.1..=1216.1).contains(&val),
                "SVG path coord {val} outside [-16, 1216] clip box"
            );
        }
        rest = &after[end + 1..];
    }
}

// ---------------------------------------------------------------------------
// Group 1: CLI validation, URL parsing, deferred formats, zoom & stem guards
// ---------------------------------------------------------------------------

#[test]
fn group1_input_validation_and_cli_guards() {
    let c =
        parse_google_maps_url("https://www.google.com/maps?q=loc:25.1676167,121.4200611").unwrap();
    assert!((c.lat - 25.1676167).abs() < 1e-7);

    assert!(matches!(
        parse_google_maps_url("https://maps.app.goo.gl/abc"),
        Err(RenderError::DeferredInputFormat { .. })
    ));
    assert!(matches!(
        parse_google_maps_url("https://www.google.com/maps/place/X/!3d25.0!4d121.5"),
        Err(RenderError::DeferredInputFormat { .. })
    ));
    assert!(matches!(
        parse_google_maps_url("track.gpx"),
        Err(RenderError::DeferredInputFormat { .. })
    ));
    assert!(matches!(
        parse_google_maps_url("https://www.google.com/maps?q=loc:89.0,121.5"),
        Err(RenderError::InvalidInput { .. })
    ));

    for bad_stem in ["../x", "a/b", ".hidden", ""] {
        assert!(
            matches!(
                validate_stem(bad_stem),
                Err(RenderError::InvalidInput { .. })
            ),
            "expected stem '{bad_stem}' to fail"
        );
    }

    // CLI binary rejects out-of-range --zoom 13 and --zoom 17, and rejects unpaired --osm
    let bin = env!("CARGO_BIN_EXE_render-maps");
    for bad_zoom in ["13", "17"] {
        let out = Command::new(bin)
            .args([
                "render",
                "https://www.google.com/maps?q=loc:25.1676167,121.4200611",
                "--zoom",
                bad_zoom,
            ])
            .output()
            .expect("spawn render-maps");
        assert!(!out.status.success(), "--zoom {bad_zoom} should fail");
    }

    let unpaired = Command::new(bin)
        .args(["rasterize", "dummy.svg", "--osm", "dummy-osm.png"])
        .output()
        .expect("spawn render-maps");
    assert!(
        !unpaired.status.success(),
        "--osm without --overlay must fail"
    );
}

// ---------------------------------------------------------------------------
// Group 3, 4, 5: Bali coastal offline E2E, byte determinism,
//                ocean fill, PNG RGB + pHYs 17143, drift <= 2.5px, clip bounds
// ---------------------------------------------------------------------------

#[test]
fn group3_4_5_bali_coastal_offline_e2e_and_determinism() {
    let font = subset_font();

    // --- Bali coastal (25.1676167, 121.4200611) ---
    let bali = Coord {
        lat: 25.1676167,
        lon: 121.4200611,
    };
    let bali_mvt = load_fixture_mvt(
        "tests/fixtures/bali_coastal/mvt/openfreemap/fixture",
        bali,
        15,
    );
    let bali_osm = synthetic_osm_tiles(bali, 15);

    let out1 = render_from_tiles(bali, 15, &bali_mvt, Some(&bali_osm), &font).unwrap();
    let out2 = render_from_tiles(bali, 15, &bali_mvt, Some(&bali_osm), &font).unwrap();

    // Byte-for-byte determinism across all 4 outputs
    assert_eq!(out1.svg, out2.svg, "Bali SVG must be byte-identical");
    assert_eq!(out1.png, out2.png, "Bali PNG must be byte-identical");
    assert_eq!(
        out1.osm_png, out2.osm_png,
        "Bali OSM PNG must be byte-identical"
    );
    assert_eq!(
        out1.overlay_png, out2.overlay_png,
        "Bali overlay PNG must be byte-identical"
    );

    // Geometry drift & viewport clip contracts
    assert!(
        out1.drift.max_px <= MAX_SMOOTH_DRIFT_PX,
        "Bali max drift {:.3}px exceeded {MAX_SMOOTH_DRIFT_PX}px",
        out1.drift.max_px
    );
    assert_all_svg_path_coords_in_clip_box(&out1.svg);

    // PNG 24-bit RGB & pHYs 17143 px/m
    for bytes in [
        &out1.png,
        out1.osm_png.as_ref().unwrap(),
        out1.overlay_png.as_ref().unwrap(),
    ] {
        let (w, h, ct, dims) = inspect_png_header(bytes);
        assert_eq!((w, h), (CANVAS_PX, CANVAS_PX));
        assert_eq!(ct, png::ColorType::Rgb);
        let dims = dims.expect("pHYs chunk must be present");
        assert_eq!(dims.xppu, PNG_PHYS_PPM);
        assert_eq!(dims.yppu, PNG_PHYS_PPM);
        assert_eq!(dims.unit, png::Unit::Meter);
    }

    // Verify Taiwan Strait ocean water fill (#B4C8D0 = [180, 200, 208]) in NW quadrant of Bali map
    let (_, _, bali_rgb) = decode_png_to_rgb(&out1.png, "bali.png").unwrap();
    let mut ocean_pixels = 0usize;
    for y in 0..350usize {
        for x in 0..350usize {
            let idx = (y * (CANVAS_PX as usize) + x) * 3;
            let (r, g, b) = (bali_rgb[idx], bali_rgb[idx + 1], bali_rgb[idx + 2]);
            if r.abs_diff(0xB4) <= 2 && g.abs_diff(0xC8) <= 2 && b.abs_diff(0xD0) <= 2 {
                ocean_pixels += 1;
            }
        }
    }
    assert!(
        ocean_pixels > 20_000,
        "expected extensive Taiwan Strait ocean fill (#B4C8D0) in Bali NW quadrant, got {ocean_pixels} px"
    );
}

#[test]
fn group3_4_5_mountain_offline_e2e_and_determinism() {
    let font = subset_font();
    let coord = Coord {
        lat: 24.9441083,
        lon: 121.6224184,
    };
    let mvt = load_fixture_mvt("tests/fixtures/mountain/mvt/openfreemap/fixture", coord, 14);
    let out1 = render_from_tiles(coord, 14, &mvt, None, &font).unwrap();
    let out2 = render_from_tiles(coord, 14, &mvt, None, &font).unwrap();

    assert_eq!(out1.svg, out2.svg, "Mountain SVG must be byte-identical");
    assert_eq!(out1.png, out2.png, "Mountain PNG must be byte-identical");
    assert!(
        out1.drift.max_px <= MAX_SMOOTH_DRIFT_PX,
        "Mountain max drift {:.3}px exceeded {MAX_SMOOTH_DRIFT_PX}px",
        out1.drift.max_px
    );
    assert_all_svg_path_coords_in_clip_box(&out1.svg);

    let (w, h, ct, dims) = inspect_png_header(&out1.png);
    assert_eq!((w, h), (CANVAS_PX, CANVAS_PX));
    assert_eq!(ct, png::ColorType::Rgb);
    let dims = dims.expect("pHYs chunk must be present");
    assert_eq!(dims.xppu, PNG_PHYS_PPM);
    assert_eq!(dims.yppu, PNG_PHYS_PPM);
    assert!(
        out1.svg.contains("url(#pat-forest)"),
        "Mountain map must include forest natural-zone fills"
    );
}

#[test]
fn group3_4_5_urban_offline_e2e_and_determinism() {
    let font = subset_font();
    let coord = Coord {
        lat: 25.0317958,
        lon: 121.5347839,
    };
    let mvt = load_fixture_mvt("tests/fixtures/urban/mvt/openfreemap/fixture", coord, 16);
    let out1 = render_from_tiles(coord, 16, &mvt, None, &font).unwrap();
    let out2 = render_from_tiles(coord, 16, &mvt, None, &font).unwrap();

    assert_eq!(out1.svg, out2.svg, "Urban SVG must be byte-identical");
    assert_eq!(out1.png, out2.png, "Urban PNG must be byte-identical");
    assert!(
        out1.drift.max_px <= MAX_SMOOTH_DRIFT_PX,
        "Urban max drift {:.3}px exceeded {MAX_SMOOTH_DRIFT_PX}px",
        out1.drift.max_px
    );
    assert_all_svg_path_coords_in_clip_box(&out1.svg);

    let (w, h, ct, dims) = inspect_png_header(&out1.png);
    assert_eq!((w, h), (CANVAS_PX, CANVAS_PX));
    assert_eq!(ct, png::ColorType::Rgb);
    let dims = dims.expect("pHYs chunk must be present");
    assert_eq!(dims.xppu, PNG_PHYS_PPM);
    assert_eq!(dims.yppu, PNG_PHYS_PPM);
    assert!(
        out1.svg.contains("<g id=\"transit\"") && out1.svg.contains("stroke=\"#C4C2BC\""),
        "Urban map must emit transit centerlines"
    );
}

// ---------------------------------------------------------------------------
// Group 6: resvg paint-order="stroke" pixel verification + omitted font-family
// ---------------------------------------------------------------------------

#[test]
fn group6_resvg_paint_order_stroke_and_generic_font_fallback() {
    let font = subset_font();

    // Render bold CJK character with green fill (#00AA00) and red 12px halo (#FF0000) + paint-order="stroke"
    // AND omit font-family on the <text> element to verify generic family binding!
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="1200" viewBox="0 0 1200 1200">
  <rect x="0" y="0" width="1200" height="1200" fill="#E8E4DC"/>
  <text x="600" y="600" font-size="160" text-anchor="middle" dominant-baseline="central" fill="#00AA00" stroke="#FF0000" stroke-width="16" paint-order="stroke" stroke-linejoin="round">淡水河</text>
</svg>"##;

    let rgb = rasterize_svg_to_rgb(svg, &font).unwrap();
    let mut green_fill_pixels = 0usize;
    let mut red_halo_pixels = 0usize;
    for px in rgb.chunks_exact(3) {
        if px[1] > 140 && px[0] < 40 && px[2] < 40 {
            green_fill_pixels += 1;
        }
        if px[0] > 200 && px[1] < 40 && px[2] < 40 {
            red_halo_pixels += 1;
        }
    }
    assert!(
        green_fill_pixels > 500,
        "paint-order='stroke' must keep green text fill visible on top of halo (got {green_fill_pixels} px)"
    );
    assert!(
        red_halo_pixels > 500,
        "red outer halo stroke must also be visible around CJK strokes (got {red_halo_pixels} px)"
    );
}

// ---------------------------------------------------------------------------
// Group 7: Agent post-edit loop (metadata -> insert marker -> rasterize --osm --overlay)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn group7_agent_post_edit_loop_with_metadata_and_rasterize() {
    let font = subset_font();
    let dir = TempDir::new().unwrap();
    let cache = CacheStore::with_root(dir.path().join("cache"));
    let fetcher = Fetcher::new().unwrap();

    let bali = Coord {
        lat: 25.1676167,
        lon: 121.4200611,
    };
    let mvt = load_fixture_mvt(
        "tests/fixtures/bali_coastal/mvt/openfreemap/fixture",
        bali,
        15,
    );
    let osm = synthetic_osm_tiles(bali, 15);
    let rendered = render_from_tiles(bali, 15, &mvt, Some(&osm), &font).unwrap();

    let svg_path = dir.path().join("bali.svg");
    let png_path = dir.path().join("bali.png");
    let osm_path = dir.path().join("bali-osm.png");
    let overlay_path = dir.path().join("bali-overlay.png");

    // Parse origin_world_x / origin_world_y from <metadata> just like a downstream agent
    let extract_attr = |attr: &str| -> f64 {
        let needle = format!("{attr}=\"");
        let start = rendered.svg.find(&needle).unwrap() + needle.len();
        let end = rendered.svg[start..].find('"').unwrap() + start;
        rendered.svg[start..end].parse::<f64>().unwrap()
    };
    let origin_x = extract_attr("origin_world_x");
    let origin_y = extract_attr("origin_world_y");

    // Compute pixel position of a second coordinate (e.g. slightly NE of center)
    let (wx, wy) = latlon_to_world_px(25.1700, 121.4230, 15);
    let px = wx - origin_x;
    let py = wy - origin_y;
    assert!((100.0..1100.0).contains(&px) && (100.0..1100.0).contains(&py));

    // Insert bright red marker circle into <g id="markers">
    let added = format!(
        "    <circle cx=\"{px:.1}\" cy=\"{py:.1}\" r=\"18\" fill=\"#FF0000\"/>\n  </g>\n</svg>"
    );
    let edited_svg = rendered.svg.replacen("  </g>\n</svg>", &added, 1);
    assert_ne!(edited_svg, rendered.svg);

    fs::write(&svg_path, &edited_svg).unwrap();
    fs::write(&png_path, &rendered.png).unwrap();
    fs::write(&osm_path, rendered.osm_png.as_ref().unwrap()).unwrap();
    fs::write(&overlay_path, rendered.overlay_png.as_ref().unwrap()).unwrap();

    // Without --force, rasterize must refuse to overwrite existing PNG
    let err = run_rasterize_with(
        RasterizeArgs {
            svg_path: svg_path.clone(),
            out_png: Some(png_path.clone()),
            osm_png: None,
            overlay_png: None,
            force: false,
        },
        cache.clone(),
        fetcher.clone(),
        FontSource::InMemory(&font),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RenderError::OutputExists { .. }));

    // With --force --osm --overlay, rasterize updates both PNG and 50/50 overlay
    run_rasterize_with(
        RasterizeArgs {
            svg_path: svg_path.clone(),
            out_png: Some(png_path.clone()),
            osm_png: Some(osm_path.clone()),
            overlay_png: Some(overlay_path.clone()),
            force: true,
        },
        cache,
        fetcher,
        FontSource::InMemory(&font),
    )
    .await
    .unwrap();

    let new_png = fs::read(&png_path).unwrap();
    let new_overlay = fs::read(&overlay_path).unwrap();
    let (w, h, ct, dims) = inspect_png_header(&new_png);
    assert_eq!((w, h, ct), (CANVAS_PX, CANVAS_PX, png::ColorType::Rgb));
    assert_eq!(dims.unwrap().xppu, PNG_PHYS_PPM);

    // Check inserted bright red pixel at (px, py)
    let (_, _, rgb) = decode_png_to_rgb(&new_png, "new.png").unwrap();
    let idx = ((py.round() as usize) * (CANVAS_PX as usize) + (px.round() as usize)) * 3;
    assert_eq!((rgb[idx], rgb[idx + 1], rgb[idx + 2]), (255, 0, 0));
    assert_ne!(
        &new_overlay,
        rendered.overlay_png.as_ref().unwrap(),
        "overlay PNG must reflect the edited SVG marker"
    );
}

// ---------------------------------------------------------------------------
// Group 8: Security isolation (>10MB SVG, local <image href>, overwrite guard)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn group8_security_isolation_and_size_limit() {
    let font = subset_font();
    let dir = TempDir::new().unwrap();
    let cache = CacheStore::with_root(dir.path().join("cache"));
    let fetcher = Fetcher::new().unwrap();

    // 1. > 10 MB SVG file rejected before parsing
    let huge_svg = dir.path().join("huge.svg");
    let huge_data = vec![b' '; (MAX_SVG_BYTES + 1024) as usize];
    fs::write(&huge_svg, huge_data).unwrap();
    let err = run_rasterize_with(
        RasterizeArgs {
            svg_path: huge_svg,
            out_png: Some(dir.path().join("huge.png")),
            osm_png: None,
            overlay_png: None,
            force: true,
        },
        cache,
        fetcher,
        FontSource::InMemory(&font),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RenderError::SvgRasterize { .. }));

    // 2. Local absolute path & file:// <image href> blocked by overridden ImageHrefResolver
    // Create a real bright-magenta local PNG on disk and attempt to load it via <image href="...">
    let secret_png = dir.path().join("secret.png");
    let magenta = [255u8, 0, 255].repeat(64 * 64);
    fs::write(
        &secret_png,
        encode_png_with_phys(&magenta, 64, 64, 3780).unwrap(),
    )
    .unwrap();

    let malicious_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="1200" viewBox="0 0 1200 1200">
  <rect x="0" y="0" width="1200" height="1200" fill="#E8E4DC"/>
  <image href="{abs}" x="0" y="0" width="600" height="600"/>
  <image href="file://{abs}" x="600" y="0" width="600" height="600"/>
  <image href="/etc/passwd" x="0" y="600" width="600" height="600"/>
</svg>"##,
        abs = secret_png.display()
    );
    let (png_bytes, _) = rasterize_with_font(&malicious_svg, &font, None).unwrap();
    let (_, _, rgb) = decode_png_to_rgb(&png_bytes, "malicious.png").unwrap();
    assert!(
        !rgb.chunks_exact(3).any(|p| p == [255, 0, 255]),
        "usvg ImageHrefResolver MUST block local absolute paths and file:// URLs"
    );
}

// ---------------------------------------------------------------------------
// Group 9: Local TcpListener HTTP Mock tests
//   - --no-verify (2 outputs, 0 OSM hits)
//   - HTTP 404/410 TileJSON snapshot rotation self-heal (full batch re-fetch)
//   - HTTP 429/503 Retry-After backoff recovery
//   - --refresh bypasses cache & prunes stale MVT version dirs
//   - Downloaded font SHA-256 mismatch -> hard FontIntegrity without caching
// ---------------------------------------------------------------------------

type MockResponse = (u16, Vec<(&'static str, String)>, Vec<u8>);
type MockHandler = Arc<dyn Fn(&str) -> MockResponse + Send + Sync>;

async fn spawn_mock_http_server(handler: MockHandler) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let h = handler.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, headers, body) = h(path);
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    410 => "Gone",
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let mut resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    resp.push_str(&format!("{k}: {v}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn group9_http_mock_404_self_heal_429_retry_no_verify_refresh_and_font_sha_fail() {
    let font = subset_font();
    let font_sha = sha256_hex(&font);
    let bali = Coord {
        lat: 25.1676167,
        lon: 121.4200611,
    };
    let fixture_tiles = Arc::new(load_fixture_mvt(
        "tests/fixtures/bali_coastal/mvt/openfreemap/fixture",
        bali,
        15,
    ));

    let tj_calls = Arc::new(AtomicUsize::new(0));
    let retry_calls = Arc::new(AtomicUsize::new(0));
    let osm_calls = Arc::new(AtomicUsize::new(0));

    let base_holder = Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_handler = base_holder.clone();
    let tiles_for_handler = fixture_tiles.clone();
    let tj_for_handler = tj_calls.clone();
    let retry_for_handler = retry_calls.clone();
    let osm_for_handler = osm_calls.clone();
    let font_for_handler = font.clone();

    let base_url = spawn_mock_http_server(Arc::new(move |path: &str| {
        let base = base_for_handler.get().cloned().unwrap_or_default();
        if path == "/planet" {
            let n = tj_for_handler.fetch_add(1, Ordering::SeqCst);
            let ver = if n == 0 { "v_old" } else { "v_new" };
            let body = format!(r#"{{"tiles":["{base}/planet/{ver}/{{z}}/{{x}}/{{y}}.pbf"]}}"#);
            return (
                200,
                vec![("Content-Type", "application/json".into())],
                body.into_bytes(),
            );
        }
        if path.starts_with("/planet/v_old/") {
            // Simulate upstream weekly snapshot rotation returning HTTP 410 Gone
            return (410, vec![], b"gone".to_vec());
        }
        if let Some(rest) = path.strip_prefix("/planet/v_new/") {
            // First 2 requests hit transient 429 + 503 before succeeding
            let r = retry_for_handler.fetch_add(1, Ordering::SeqCst);
            if r == 0 {
                return (
                    429,
                    vec![("Retry-After", "0".into())],
                    b"rate limited".to_vec(),
                );
            }
            if r == 1 {
                return (503, vec![], b"unavailable".to_vec());
            }
            let parts: Vec<&str> = rest.trim_end_matches(".pbf").split('/').collect();
            if parts.len() == 3 {
                let tile = TileCoord {
                    z: parts[0].parse().unwrap(),
                    x: parts[1].parse().unwrap(),
                    y: parts[2].parse().unwrap(),
                };
                if let Some(bytes) = tiles_for_handler.get(&tile) {
                    return (200, vec![], bytes.clone());
                }
            }
            return (404, vec![], b"missing".to_vec());
        }
        if path.starts_with("/osm/") {
            osm_for_handler.fetch_add(1, Ordering::SeqCst);
            return (
                500,
                vec![],
                b"should not be called with --no-verify".to_vec(),
            );
        }
        if path == "/font-good.otf" {
            return (200, vec![], font_for_handler.clone());
        }
        if path == "/font-bad.otf" {
            return (200, vec![], b"tampered-font-bytes".to_vec());
        }
        (404, vec![], b"not found".to_vec())
    }))
    .await;
    base_holder.set(base_url.clone()).unwrap();

    let dir = TempDir::new().unwrap();
    let cache = CacheStore::with_root(dir.path().join("cache"));
    let out_dir = dir.path().join("out");

    // Pre-seed a stale version directory to verify --refresh prunes it later
    let stale_dir = cache.root().join("mvt/openfreemap/v_ancient");
    fs::create_dir_all(&stale_dir).unwrap();
    fs::write(stale_dir.join("dummy"), b"old").unwrap();

    let fetcher = Fetcher::with_endpoints(
        format!("{base_url}/planet"),
        format!("{base_url}/osm/{{z}}/{{x}}/{{y}}.png"),
        format!("{base_url}/font-good.otf"),
        font_sha,
        10,
    )
    .unwrap();

    // 1. Run with --no-verify: triggers v_old 410 self-heal -> v_new + 429/503 retries + 0 OSM calls
    let written = run_render_with(
        RenderArgs {
            url: "https://www.google.com/maps?q=loc:25.1676167,121.4200611".into(),
            out_dir: out_dir.clone(),
            name: Some("mock_test".into()),
            zoom: 15,
            no_verify: true,
            refresh: false,
            force: false,
        },
        cache.clone(),
        fetcher.clone(),
        FontSource::CachedLocked,
    )
    .await
    .unwrap();

    assert_eq!(
        written.len(),
        2,
        "--no-verify must write exactly 2 files (.svg, .png)"
    );
    assert_eq!(
        osm_calls.load(Ordering::SeqCst),
        0,
        "--no-verify must make 0 OSM calls"
    );
    assert!(
        tj_calls.load(Ordering::SeqCst) >= 2,
        "410 Gone must trigger TileJSON self-heal refresh"
    );
    assert!(
        stale_dir.exists(),
        "non-refresh run must NOT prune other cached MVT versions"
    );

    // 2. Overwrite protection: re-running without --force must return OutputExists and keep SVG intact
    let orig_svg = fs::read(&written[0]).unwrap();
    let err = run_render_with(
        RenderArgs {
            url: "https://www.google.com/maps?q=loc:25.1676167,121.4200611".into(),
            out_dir: out_dir.clone(),
            name: Some("mock_test".into()),
            zoom: 15,
            no_verify: true,
            refresh: false,
            force: false,
        },
        cache.clone(),
        fetcher.clone(),
        FontSource::CachedLocked,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RenderError::OutputExists { .. }));
    assert_eq!(fs::read(&written[0]).unwrap(), orig_svg);

    // 3. --refresh --force: bypasses cache and prunes stale MVT version dir
    run_render_with(
        RenderArgs {
            url: "https://www.google.com/maps?q=loc:25.1676167,121.4200611".into(),
            out_dir: out_dir.clone(),
            name: Some("mock_test".into()),
            zoom: 15,
            no_verify: true,
            refresh: true,
            force: true,
        },
        cache.clone(),
        fetcher,
        FontSource::CachedLocked,
    )
    .await
    .unwrap();
    assert!(
        !stale_dir.exists(),
        "--refresh must prune stale MVT version dirs"
    );

    // 4. Font SHA-256 mismatch on fresh download -> hard FontIntegrity without caching bad bytes
    let bad_cache = CacheStore::with_root(dir.path().join("bad-font-cache"));
    let bad_fetcher = Fetcher::with_endpoints(
        format!("{base_url}/planet"),
        format!("{base_url}/osm/{{z}}/{{x}}/{{y}}.png"),
        format!("{base_url}/font-bad.otf"),
        "0000000000000000000000000000000000000000000000000000000000000000".into(),
        10,
    )
    .unwrap();
    let font_err = bad_fetcher.ensure_font(&bad_cache).await.unwrap_err();
    assert!(matches!(font_err, RenderError::FontIntegrity { .. }));
    assert!(
        !bad_cache.font_path().exists(),
        "tampered font must NEVER be cached"
    );
}

// ---------------------------------------------------------------------------
// Live network font SHA-256 smoke test (ignored by default for offline `cargo test`)
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "requires live internet access to GitHub raw Noto CJK font"]
async fn live_font_download_matches_locked_sha256() {
    let dir = TempDir::new().unwrap();
    let cache = CacheStore::with_root(dir.path().to_path_buf());
    let fetcher = Fetcher::new().unwrap();
    let bytes = fetcher.ensure_font(&cache).await.unwrap();
    assert!(bytes.len() > 10_000_000);
    assert!(cache.font_path().exists());
}
