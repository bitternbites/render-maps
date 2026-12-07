# render-maps

Deterministic, pure-Rust CLI that converts a Google Maps GPS link (`?q=loc:<lat>,<lon>`) into fixed Morandi-toned square vector (`.svg`) and print-ready raster (`.png`) maps designed for **7 cm × 7 cm** journal photo prints, plus optional OpenStreetMap 50/50 alignment verification outputs.

## Architecture

- **Pure Rust end-to-end**: No Python, no external `rsvg-convert`, no runtime AI parameter tweaking.
- **Data source**: Fixed [OpenFreeMap](https://tiles.openfreemap.org/planet) OpenMapTiles vector tiles (`z_mvt = min(zoom, 14)`) with automatic HTTP 404/410 TileJSON snapshot self-heal.
- **Two-phase async pipeline (`tokio`)**:
  - **Phase 1 (`tokio::try_join!`)**: Concurrent provisioning of the SHA-256–verified Traditional Chinese font (`NotoSansCJKtc-Regular.otf`), OpenFreeMap MVT fetch (`Semaphore(4)`) + integer-grid `i_overlay` polygon union & drift-bounded Catmull-Rom smoothing (`≤ 2.5 px`), and optional OSM raster verification basemap (`Semaphore(2)`).
  - **Phase 2 (`spawn_blocking`)**: Deterministic single-threaded `rustybuzz` text shaping & 2D collision placement (`max 6 #labels + max 3 #landmarks`) → SVG emission → hardened `resvg` rasterization → 24-bit RGB PNG encoding (`pHYs = 17143 px/m`, ~435 DPI for 70 mm × 70 mm) → atomic file commit.

## CLI Usage

### 1. Render a map

```bash
# Always quote URLs containing '?' or '&'
render-maps render 'https://www.google.com/maps?q=loc:25.1676167,121.4200611' \
  --out-dir ./maps \
  --name 2026-12-07-bali
```

Outputs (4 files by default; first 2 when `--no-verify` is passed):

- `<stem>.svg` — Editable Morandi vector map (`1200×1200`) with `<metadata>` and tail `<g id="landmarks">` / `<g id="markers">`.
- `<stem>.png` — Print-ready `1200×1200` 24-bit RGB PNG with `pHYs = 17143 px/m` (70 mm × 70 mm @ 435 DPI).
- `<stem>-osm.png` — Subpixel-aligned OSM raster basemap (`1200×1200`).
- `<stem>-overlay.png` — 50/50 alignment verification blend of `<stem>.png` and `<stem>-osm.png`.

Flags:

| Flag | Default | Description |
| --- | --- | --- |
| `--out-dir <DIR>` | `.` | Destination directory |
| `--name <STEM>` | `map-<lat6>-<lon6>-z<zoom>` | Safe filename stem (rejects `/`, `\`, `..`, leading `.`) |
| `--zoom <14..=16>` | `15` | Web Mercator zoom level |
| `--no-verify` | `false` | Skip OSM raster fetch; emit only `.svg` and `.png` |
| `--refresh` | `false` | Re-fetch MVT & OSM tiles and prune stale MVT snapshot dirs |
| `--force` | `false` | Allow overwriting existing output files |
| `-v` / `-q` | `INFO` | Diagnostic `DEBUG` logs or `ERROR`-only logs to `stderr` (mutually exclusive) |

### 2. Re-rasterize an edited SVG (`rasterize`)

After manually or programmatically editing `<g id="landmarks">` or `<g id="markers">` in `<stem>.svg`, re-render using the exact same locked CJK font:

```bash
render-maps rasterize ./maps/2026-12-07-bali.svg \
  --force \
  --osm ./maps/2026-12-07-bali-osm.png \
  --overlay ./maps/2026-12-07-bali-overlay.png
```

`rasterize` enforces strict isolation: SVG files over `10 MB` are rejected, system font fallback is disabled, all generic font families map to `Noto Sans CJK TC`, and external/local `<image href="...">` resolution is disabled.

## XDG Cache Layout

```text
$XDG_CACHE_HOME/render-maps/v1/   (falls back to ~/.cache/render-maps/v1/)
├── mvt/openfreemap/
│   ├── tilejson.json
│   └── <version>/<z>/<x>/<y>.pbf
├── osm-tiles/<z>/<x>/<y>.png
└── fonts/
    └── NotoSansCJKtc-Regular.otf
```

## Agent Post-Editing Contract (`<metadata>` & Templates)

Every generated `.svg` embeds EPSG:3857 projection metadata (`schema_version="1"`) within its first ~15 lines:

```xml
<metadata id="render-maps-meta">
  <render-maps:projection xmlns:render-maps="https://bitternbites.dev/ns/render-maps/v1"
    schema_version="1"
    projection="EPSG:3857"
    tile_size="256"
    center_lat="25.1676167"
    center_lon="121.4200611"
    zoom="15"
    width="1200"
    height="1200"
    dpi="435"
    physical_mm="70"
    origin_world_x="7022996.5"
    origin_world_y="3587433.1"
    primary_marker_x="600.0"
    primary_marker_y="600.0" />
</metadata>
```

To place an extra coordinate `(lat, lon)` onto the `1200×1200` canvas:

```text
n       = tile_size * 2^zoom
world_x = (lon + 180.0) / 360.0 * n
world_y = (1.0 - ln(tan(rad(lat)) + sec(rad(lat))) / pi) / 2.0 * n
x_px    = world_x - origin_world_x
y_px    = world_y - origin_world_y
```

Append into `<g id="landmarks">` (at file tail, with Material Design Icon inside the circular badge):

```xml
<circle cx="551.7" cy="443.6" r="26" fill="#F5F3EE" stroke="#666560" stroke-width="2.5"/>
<path d="M12 2 C8.13 2 5 5.13 5 9 c0 5.25 7 13 7 13 s7 -7.75 7 -13 c0 -3.87 -3.13 -7 -7 -7 z m0 9.5 c-1.38 0 -2.5 -1.12 -2.5 -2.5 s1.12 -2.5 2.5 -2.5 s2.5 1.12 2.5 2.5 s-1.12 2.5 -2.5 2.5 z" fill="#666560" transform="translate(536.1,428.0) scale(1.30)"/>
<text x="551.7" y="399.6" fill="#666560" stroke="#F5F3EE" stroke-width="8" paint-order="stroke" stroke-linejoin="round">挖子尾自然保留區</text>
```

Or append into `<g id="markers">`:

```xml
<circle cx="600.0" cy="600.0" r="34" fill="#B85A4D" fill-opacity="0.22"/>
<circle cx="600.0" cy="600.0" r="16" fill="#F5F3EE"/>
<circle cx="600.0" cy="600.0" r="10" fill="#B85A4D"/>
```

## Verification

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```
