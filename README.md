# render-maps

A pure-Rust CLI that turns a Google Maps link into square muted-color SVG and print-ready PNG maps for 7 cm × 7 cm journal prints, with optional OpenStreetMap overlay verification.

| Coastal (`25.1676167, 121.4200611`, z15) | Mountain (`24.9441083, 121.6224184`, z14) | Urban (`25.0317958, 121.5347839`, z16) |
| :---: | :---: | :---: |
| <img src="docs/assets/coastal-example.png" width="260" alt="Coastal map for 25.1676167, 121.4200611"> | <img src="docs/assets/mountain-example.png" width="260" alt="Mountain map for 24.9441083, 121.6224184"> | <img src="docs/assets/urban-example.png" width="260" alt="Urban map for 25.0317958, 121.5347839"> |

## Install

Requires Rust 1.80+:

```bash
cargo install --path .
```

## CLI Usage

### 1. Render a map

```bash
# Always quote URLs containing '?' or '&'
render-maps render 'https://www.google.com/maps?q=loc:25.1676167,121.4200611' \
  --out-dir ./maps \
  --name 2026-12-07-bali
```

Writes 4 files by default, or only the first 2 when `--no-verify` is passed:

- `<stem>.svg` — Editable 1200×1200 muted-color vector map with projection metadata and tail landmarks/markers groups.
- `<stem>.png` — Print-ready 1200×1200 24-bit RGB PNG at 435 DPI for 70 mm × 70 mm prints.
- `<stem>-osm.png` — Subpixel-aligned 1200×1200 OSM raster basemap.
- `<stem>-overlay.png` — 50/50 alignment verification blend of the rendered PNG and OSM basemap.

Flags:

| Flag | Default | Description |
| --- | --- | --- |
| `--out-dir <DIR>` | `.` | Destination directory |
| `--name <STEM>` | `map-<lat6>-<lon6>-z<zoom>` | Safe filename stem; rejects path separators, `..`, and leading dots |
| `--zoom <14..=16>` | 15 | Web Mercator zoom level |
| `--no-verify` | false | Skip OSM raster fetch and emit only SVG and PNG |
| `--refresh` | false | Re-fetch MVT and OSM tiles and prune stale MVT snapshot dirs |
| `--force` | false | Allow overwriting existing output files |
| `-v` / `-q` | INFO | Mutually exclusive DEBUG or ERROR-only logs to stderr |

### 2. Re-rasterize an edited SVG

After editing the landmarks or markers groups in the generated SVG, re-render using the same locked CJK font:

```bash
render-maps rasterize ./maps/2026-12-07-bali.svg \
  --force \
  --osm ./maps/2026-12-07-bali-osm.png \
  --overlay ./maps/2026-12-07-bali-overlay.png
```

Flags: `--out <FILE>` defaults to the SVG path with a PNG extension; `--osm <FILE>` and `--overlay <FILE>` must be paired; `--force`, `-v`, and `-q` work as above.

Rasterization enforces strict isolation: SVG files over 10 MB are rejected, system font fallback is disabled, all generic font families map to Noto Sans CJK TC, and external or local image href resolution is disabled.

## XDG Cache Layout

Cache root is `$XDG_CACHE_HOME/render-maps/v1/`, falling back to `~/.cache/render-maps/v1/`:

```text
v1/
├── mvt/openfreemap/
│   ├── tilejson.json
│   └── <version>/<z>/<x>/<y>.pbf
├── osm-tiles/<z>/<x>/<y>.png
└── fonts/
    └── NotoSansCJKtc-Regular.otf
```

## Agent Post-Editing Contract

Every generated SVG embeds EPSG:3857 projection metadata within its first ~15 lines:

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

To place an extra latitude and longitude onto the 1200×1200 canvas:

```text
n       = tile_size * 2^zoom
world_x = (lon + 180.0) / 360.0 * n
world_y = (1.0 - ln(tan(rad(lat)) + sec(rad(lat))) / pi) / 2.0 * n
x_px    = world_x - origin_world_x
y_px    = world_y - origin_world_y
```

Append into the tail `<g id="landmarks">` group with a Material Design Icon inside the circular badge:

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

## Architecture

- **Pure Rust end-to-end**: No Python, no external rsvg-convert, and no runtime AI parameter tweaking.
- **Data source**: Fixed [OpenFreeMap](https://tiles.openfreemap.org/planet) OpenMapTiles vector tiles up to zoom 14, with automatic HTTP 404/410 TileJSON snapshot self-heal.
- **Two-phase async pipeline**:
  - **Phase 1**: Concurrently fetches the SHA-256 verified NotoSansCJKtc-Regular.otf font, OpenFreeMap MVT tiles at concurrency 4 with cross-tile polygon union and drift-bounded Catmull-Rom smoothing within 2.5 px, and the optional OSM raster basemap at concurrency 2.
  - **Phase 2**: Runs deterministic single-threaded text shaping and 2D collision placement for up to 6 labels and 3 landmarks, emits the SVG, rasterizes it with resvg into a 24-bit RGB PNG at 435 DPI for 70 mm × 70 mm prints, and commits all output files atomically.

## Roadmap

- Add a `--poi` flag to pick specific map markers and landmarks to display.
- Improve green-area coloring and reduce polygon fragmentation across parks, forests, and reserves.
