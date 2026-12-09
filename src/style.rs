//! Canvas dimensions, muted palette, typography, and geometry thresholds.
//!
//! All visual constants are locked to the 70 mm x 70 mm (1200x1200 px at
//! 435 DPI) print specification, including stroke widths, label budgets,
//! RDP/Catmull-Rom tolerances, upstream tile endpoints, and the SHA-256 pinned
//! Noto Sans CJK TC font asset.

// Canvas, print, and zoom specifications
pub const CANVAS_PX: u32 = 1200;
pub const PHYSICAL_MM: f64 = 70.0;
pub const PNG_PHYS_PPM: u32 = 17143; // 1200 / 0.07m = 17142.86 px/m (~435.43 DPI)
pub const DPI_LABEL: u32 = 435;
pub const TILE_SIZE: f64 = 256.0;
pub const NORM_EXTENT: i32 = 4096;

pub const DEFAULT_ZOOM: u8 = 15;
pub const MIN_ZOOM: u8 = 14;
pub const MAX_ZOOM: u8 = 16;
pub const MAX_MVT_ZOOM: u8 = 14;

pub const MVT_MARGIN_PX: f64 = 128.0;
pub const CLIP_MARGIN_PX: f64 = 16.0;
pub const MAX_SVG_BYTES: u64 = 10 * 1024 * 1024;

// Muted color palette (locked to reference examples)
pub const LAND: &str = "#E8E4DC";
pub const LAND_RGB: [u8; 3] = [0xE8, 0xE4, 0xDC];
pub const WATER: &str = "#B4C8D0";
pub const FOREST: &str = "#B8C7B2";
pub const FOREST_PATTERN: &str = "#7F947C";
pub const GRASSLAND: &str = "#D7DEC7";
pub const GRASSLAND_PATTERN: &str = "#99A889";
pub const PARK: &str = "#C7D8C5";
pub const WETLAND: &str = "#CFD5BD";
pub const WETLAND_DASHES: &str = "#8B9678";
pub const RESERVE: &str = "#A4B7A1";
pub const RESERVE_CANOPY: &str = "#6C836A";
pub const BEACH: &str = "#E0D5BC";
pub const BEACH_DOTS: &str = "#B5A689";

pub const ROAD_MOTORWAY: &str = "#F8F6F1";
pub const ROAD_PRIMARY: &str = "#F5F3EE";
pub const ROAD_SECONDARY: &str = "#EFECE5";
pub const TRANSIT: &str = "#A6A49E";

pub const TEXT: &str = "#666560";
pub const TEXT_HALO: &str = "#F5F3EE";
pub const ACCENT: &str = "#B85A4D";

// Stroke widths (px at 1200x1200 canvas)
pub const ROAD_MOTORWAY_WIDTH: f64 = 10.0;
pub const ROAD_TRUNK_WIDTH: f64 = 8.0;
pub const ROAD_PRIMARY_WIDTH: f64 = 8.0;
pub const ROAD_SECONDARY_WIDTH: f64 = 5.0;
pub const WATERWAY_RIVER_WIDTH: f64 = 10.0;
pub const WATERWAY_CANAL_WIDTH: f64 = 8.0;
pub const WATERWAY_STREAM_WIDTH: f64 = 4.0;
pub const TRANSIT_WIDTH: f64 = 4.5;

// Typography, badge, and marker dimensions (locked to 7cm x 7cm reference examples)
pub const LABEL_FONT_PX: f64 = 42.0;
pub const LANDMARK_FONT_PX: f64 = 40.0;
pub const TEXT_HALO_WIDTH: f64 = 8.0;
pub const TEXT_HALO_PAD: f64 = 4.0; // per-side expansion for 8px stroke

pub const LANDMARK_BADGE_R: f64 = 26.0;
pub const LANDMARK_BADGE_STROKE: f64 = 2.5;
pub const LANDMARK_LABEL_GAP: f64 = 12.0;

pub const MARKER_HALO_R: f64 = 34.0;
pub const MARKER_HALO_OPACITY: f64 = 0.22;
pub const MARKER_RING_R: f64 = 16.0;
pub const MARKER_DOT_R: f64 = 10.0;
pub const MARKER_RESERVE_PAD: f64 = 6.0;

// Layout and geometry thresholds
pub const MAX_LABELS: usize = 6;
pub const MAX_LANDMARKS: usize = 3;
pub const SAFE_EDGE_PX: f64 = 24.0;
pub const MIN_NATURAL_AREA_PX2: f64 = 220.0;
pub const MIN_WATER_AREA_PX2: f64 = 80.0;
pub const RDP_HARD_EPS_PX: f64 = 1.0;
pub const RDP_NATURAL_EPS_PX: f64 = 1.5;
pub const MAX_SMOOTH_DRIFT_PX: f64 = 2.5;
pub const STITCH_DIST_EPS_PX: f64 = 1.5;
pub const STITCH_MAX_ANGLE_DEG: f64 = 45.0;

// Upstream endpoints & pinned font asset (verified in Phase 0)
pub const OPENFREEMAP_TILEJSON_URL: &str = "https://tiles.openfreemap.org/planet";
pub const OSM_TILE_URL_TEMPLATE: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
pub const USER_AGENT: &str = concat!(
    "render-maps/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/bitternbites/render-maps)"
);

pub const FONT_FILENAME: &str = "NotoSansCJKtc-Regular.otf";
pub const FONT_FAMILY: &str = "Noto Sans CJK TC";
pub const FONT_URL: &str = "https://github.com/notofonts/noto-cjk/raw/Sans2.004/Sans/OTF/TraditionalChinese/NotoSansCJKtc-Regular.otf";
pub const FONT_SHA256: &str = "dce08bd4fd91aa8aa76ed8fea4b694c2dfb8550f67871e326843212ddbeb88b4";

pub const RENDER_MAPS_XMLNS: &str = "https://bitternbites.dev/ns/render-maps/v1";
pub const METADATA_SCHEMA_VERSION: u32 = 1;
