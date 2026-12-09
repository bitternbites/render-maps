//! Emits the 1200x1200 vector SVG with patterns, smooth paths, and labels.
//!
//! Serializes fill patterns, natural zones, water, roads, transit, landmark
//! badges (using Material Design Icon paths), haloed text labels, the center
//! pin marker, and custom `render-maps` XML metadata in deterministic order.

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::map::classify::{LandmarkIcon, NaturalZoneKind, RoadKind, WaterwayKind};
use crate::map::geometry::{PathSegment, ProcessedGeometry, SmoothPath, SmoothPolygon};
use crate::map::layout::{LayoutResult, TextAnchor};
use crate::map::projection::Viewport;
use crate::style::{
    ACCENT, BEACH, BEACH_DOTS, CANVAS_PX, DPI_LABEL, FONT_FAMILY, FOREST, FOREST_PATTERN,
    GRASSLAND, GRASSLAND_PATTERN, LABEL_FONT_PX, LAND, LANDMARK_BADGE_R, LANDMARK_BADGE_STROKE,
    LANDMARK_FONT_PX, MARKER_DOT_R, MARKER_HALO_OPACITY, MARKER_HALO_R, MARKER_RING_R, PARK,
    PHYSICAL_MM, RESERVE, RESERVE_CANOPY, ROAD_MOTORWAY, ROAD_MOTORWAY_WIDTH, ROAD_PRIMARY,
    ROAD_PRIMARY_WIDTH, ROAD_SECONDARY, ROAD_SECONDARY_WIDTH, ROAD_TRUNK_WIDTH, TEXT, TEXT_HALO,
    TEXT_HALO_WIDTH, TILE_SIZE, TRANSIT_WIDTH, WATER, WATERWAY_CANAL_WIDTH,
    WATERWAY_RIVER_WIDTH, WATERWAY_STREAM_WIDTH, WETLAND, WETLAND_DASHES,
};

// Material Design Icons (24x24 viewBox, Apache-2.0) with spaced numeric tokens.
const MDI_LOCATION_ON: &str = "M12 2 C8.13 2 5 5.13 5 9 c0 5.25 7 13 7 13 s7 -7.75 7 -13 c0 -3.87 -3.13 -7 -7 -7 z m0 9.5 c-1.38 0 -2.5 -1.12 -2.5 -2.5 s1.12 -2.5 2.5 -2.5 s2.5 1.12 2.5 2.5 s-1.12 2.5 -2.5 2.5 z";
const MDI_PARK: &str = "M17 12 h2 L12 2 L5.05 12 H7 l-3.9 6 h6.92 v4 h3.96 v-4 H21 z";
const MDI_MUSEUM: &str = "M22 11 V9 L12 2 L2 9 v2 h2 v9 H2 v2 h20 v-2 h-2 v-9 h2 z m-6 7 h-2 v-4 l-2 3 l-2 -3 v4 H8 v-7 h2 l2 3 l2 -3 h2 v7 z";
const MDI_SHOPPING_BAG: &str = "M18 6 h-2 c0 -2.21 -1.79 -4 -4 -4 S8 3.79 8 6 H6 c-1.1 0 -2 0.9 -2 2 v12 c0 1.1 0.9 2 2 2 h12 c1.1 0 2 -0.9 2 -2 V8 c0 -1.1 -0.9 -2 -2 -2 z m-6 -2 c1.1 0 2 0.9 2 2 h-4 c0 -1.1 0.9 -2 2 -2 z m6 16 H6 V8 h2 v2 c0 0.55 0.45 1 1 1 s1 -0.45 1 -1 V8 h4 v2 c0 0.55 0.45 1 1 1 s1 -0.45 1 -1 V8 h2 v12 z";
const MDI_TERRAIN: &str =
    "M14 6 l-3.75 5 l2.85 3.8 l-1.6 1.2 C9.81 13.75 7 10 7 10 l-6 8 h22 L14 6 z";
const MDI_DIRECTIONS_BOAT: &str = "M20 21 c-1.39 0 -2.78 -0.47 -4 -1.32 c-2.44 1.71 -5.56 1.71 -8 0 C6.78 20.53 5.39 21 4 21 H2 v2 h2 c1.38 0 2.74 -0.35 4 -0.99 c2.52 1.29 5.48 1.29 8 0 c1.26 0.65 2.62 0.99 4 0.99 h2 v-2 h-2 z M3.95 19 H4 c1.6 0 3.02 -0.88 4 -2 c0.98 1.12 2.4 2 4 2 s3.02 -0.88 4 -2 c0.98 1.12 2.4 2 4 2 h0.05 l1.89 -6.68 c0.08 -0.26 0.06 -0.54 -0.06 -0.78 s-0.34 -0.42 -0.6 -0.5 L20 10.62 V6 c0 -1.1 -0.9 -2 -2 -2 h-3 V1 H9 v3 H6 c-1.1 0 -2 0.9 -2 2 v4.62 l-1.29 0.42 c-0.26 0.08 -0.48 0.26 -0.6 0.5 s-0.15 0.52 -0.06 0.78 L3.95 19 z M6 6 h12 v3.97 L12 8 L6 9.97 V6 z";

fn landmark_mdi_path(icon: LandmarkIcon) -> &'static str {
    match icon {
        LandmarkIcon::Park => MDI_PARK,
        LandmarkIcon::Museum => MDI_MUSEUM,
        LandmarkIcon::Shopping => MDI_SHOPPING_BAG,
        LandmarkIcon::Peak => MDI_TERRAIN,
        LandmarkIcon::Harbor => MDI_DIRECTIONS_BOAT,
        LandmarkIcon::Place => MDI_LOCATION_ON,
    }
}

/// Escape XML special characters (`&`, `<`, `>`, `"`, `'`).
pub fn xml_escape(s: &str) -> Cow<'_, str> {
    if !s
        .bytes()
        .any(|b| matches!(b, b'&' | b'<' | b'>' | b'"' | b'\''))
    {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    Cow::Owned(out)
}

fn format_path_into(out: &mut String, path: &SmoothPath) {
    let _ = write!(out, "M{:.1},{:.1}", path.start.0, path.start.1);
    for seg in &path.segments {
        match *seg {
            PathSegment::LineTo(x, y) => {
                let _ = write!(out, " L{:.1},{:.1}", x, y);
            }
            PathSegment::CubicTo { c1, c2, end } => {
                let _ = write!(
                    out,
                    " C{:.1},{:.1} {:.1},{:.1} {:.1},{:.1}",
                    c1.0, c1.1, c2.0, c2.1, end.0, end.1
                );
            }
        }
    }
    if path.closed {
        out.push('Z');
    }
}

fn format_polygon_d(poly: &SmoothPolygon) -> String {
    let mut d = String::new();
    for (idx, ring) in poly.rings.iter().enumerate() {
        if idx > 0 {
            d.push(' ');
        }
        format_path_into(&mut d, ring);
    }
    d
}

fn natural_zone_fill(kind: NaturalZoneKind) -> &'static str {
    match kind {
        NaturalZoneKind::Forest => "url(#pat-forest)",
        NaturalZoneKind::Grassland => "url(#pat-grassland)",
        NaturalZoneKind::Park => PARK,
        NaturalZoneKind::Wetland => "url(#pat-wetland)",
        NaturalZoneKind::Reserve => "url(#pat-reserve)",
        NaturalZoneKind::Beach => "url(#pat-beach)",
    }
}

fn write_natural_patterns(svg: &mut String) {
    let _ = writeln!(svg, "  <defs>");
    // Forest: staggered soft woodland canopy arcs
    let _ = writeln!(
        svg,
        "    <pattern id=\"pat-forest\" width=\"24\" height=\"22\" patternUnits=\"userSpaceOnUse\">"
    );
    let _ = writeln!(
        svg,
        "      <rect width=\"24\" height=\"22\" fill=\"{FOREST}\"/>"
    );
    let _ = writeln!(
        svg,
        "      <path d=\"M3 10 Q7 4 11 10 M15 21 Q19 15 23 21\" fill=\"none\" stroke=\"{FOREST_PATTERN}\" stroke-width=\"1.6\" stroke-linecap=\"round\" stroke-opacity=\"0.65\"/>"
    );
    let _ = writeln!(svg, "    </pattern>");

    // Grassland: delicate staggered grass tuft ticks
    let _ = writeln!(
        svg,
        "    <pattern id=\"pat-grassland\" width=\"20\" height=\"18\" patternUnits=\"userSpaceOnUse\">"
    );
    let _ = writeln!(
        svg,
        "      <rect width=\"20\" height=\"18\" fill=\"{GRASSLAND}\"/>"
    );
    let _ = writeln!(
        svg,
        "      <path d=\"M4 8 L5 5 M7 8 L6 5 M14 17 L15 14 M17 17 L16 14\" fill=\"none\" stroke=\"{GRASSLAND_PATTERN}\" stroke-width=\"1.3\" stroke-linecap=\"round\" stroke-opacity=\"0.65\"/>"
    );
    let _ = writeln!(svg, "    </pattern>");

    // Wetland: staggered horizontal marsh dashes (matching 2026-12-07 reference)
    let _ = writeln!(
        svg,
        "    <pattern id=\"pat-wetland\" width=\"24\" height=\"14\" patternUnits=\"userSpaceOnUse\">"
    );
    let _ = writeln!(
        svg,
        "      <rect width=\"24\" height=\"14\" fill=\"{WETLAND}\"/>"
    );
    let _ = writeln!(
        svg,
        "      <path d=\"M2 4 L9 4 M14 11 L21 11\" fill=\"none\" stroke=\"{WETLAND_DASHES}\" stroke-width=\"1.8\" stroke-linecap=\"round\" stroke-opacity=\"0.78\"/>"
    );
    let _ = writeln!(svg, "    </pattern>");

    // Nature reserve / mangrove: soft organic canopy curls (matching 2026-12-07 reference)
    let _ = writeln!(
        svg,
        "    <pattern id=\"pat-reserve\" width=\"32\" height=\"28\" patternUnits=\"userSpaceOnUse\">"
    );
    let _ = writeln!(
        svg,
        "      <rect width=\"32\" height=\"28\" fill=\"{RESERVE}\"/>"
    );
    let _ = writeln!(
        svg,
        "      <path d=\"M6 10 C4 6 10 4 12 8 C13 11 8 12 8 9 M22 24 C20 20 26 18 28 22 C29 25 24 26 24 23\" fill=\"none\" stroke=\"{RESERVE_CANOPY}\" stroke-width=\"1.6\" stroke-linecap=\"round\" stroke-opacity=\"0.50\"/>"
    );
    let _ = writeln!(svg, "    </pattern>");

    // Beach / sand: staggered fine sand stipple dots (matching 2026-12-07 reference)
    let _ = writeln!(
        svg,
        "    <pattern id=\"pat-beach\" width=\"16\" height=\"16\" patternUnits=\"userSpaceOnUse\">"
    );
    let _ = writeln!(
        svg,
        "      <rect width=\"16\" height=\"16\" fill=\"{BEACH}\"/>"
    );
    let _ = writeln!(
        svg,
        "      <circle cx=\"4\" cy=\"4\" r=\"1.3\" fill=\"{BEACH_DOTS}\" fill-opacity=\"0.85\"/>"
    );
    let _ = writeln!(
        svg,
        "      <circle cx=\"12\" cy=\"12\" r=\"1.3\" fill=\"{BEACH_DOTS}\" fill-opacity=\"0.85\"/>"
    );
    let _ = writeln!(
        svg,
        "      <circle cx=\"12\" cy=\"4\" r=\"0.9\" fill=\"{BEACH_DOTS}\" fill-opacity=\"0.60\"/>"
    );
    let _ = writeln!(
        svg,
        "      <circle cx=\"4\" cy=\"12\" r=\"0.9\" fill=\"{BEACH_DOTS}\" fill-opacity=\"0.60\"/>"
    );
    let _ = writeln!(svg, "    </pattern>");
    let _ = writeln!(svg, "  </defs>");
}

fn waterway_width(kind: WaterwayKind) -> f64 {
    match kind {
        WaterwayKind::Stream => WATERWAY_STREAM_WIDTH,
        WaterwayKind::Canal => WATERWAY_CANAL_WIDTH,
        WaterwayKind::River => WATERWAY_RIVER_WIDTH,
    }
}

fn road_style(kind: RoadKind) -> (&'static str, f64) {
    match kind {
        RoadKind::Secondary => (ROAD_SECONDARY, ROAD_SECONDARY_WIDTH),
        RoadKind::Primary => (ROAD_PRIMARY, ROAD_PRIMARY_WIDTH),
        RoadKind::Trunk => (ROAD_PRIMARY, ROAD_TRUNK_WIDTH),
        RoadKind::Motorway => (ROAD_MOTORWAY, ROAD_MOTORWAY_WIDTH),
    }
}

/// Serialize the processed vector geometry and placed labels/landmarks into a deterministic,
/// agent-friendly muted-color SVG document.
pub fn emit_svg(vp: &Viewport, geom: &ProcessedGeometry, layout: &LayoutResult) -> String {
    let mut svg = String::with_capacity(64 * 1024);

    let cx = (CANVAS_PX as f64) / 2.0;
    let cy = (CANVAS_PX as f64) / 2.0;

    // Header & versioned EPSG:3857 projection metadata (within first ~15 lines)
    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{CANVAS_PX}\" height=\"{CANVAS_PX}\" viewBox=\"0 0 {CANVAS_PX} {CANVAS_PX}\">"
    );
    let _ = writeln!(svg, "  <metadata id=\"render-maps-meta\">");
    let _ = writeln!(
        svg,
        "    <render-maps:projection xmlns:render-maps=\"https://bitternbites.dev/ns/render-maps/v1\""
    );
    let _ = writeln!(svg, "      schema_version=\"1\"");
    let _ = writeln!(svg, "      projection=\"EPSG:3857\"");
    let _ = writeln!(svg, "      tile_size=\"{}\"", TILE_SIZE as u32);
    let _ = writeln!(svg, "      center_lat=\"{:.7}\"", vp.center.lat);
    let _ = writeln!(svg, "      center_lon=\"{:.7}\"", vp.center.lon);
    let _ = writeln!(svg, "      zoom=\"{}\"", vp.zoom);
    let _ = writeln!(svg, "      width=\"{}\"", vp.width);
    let _ = writeln!(svg, "      height=\"{}\"", vp.height);
    let _ = writeln!(svg, "      dpi=\"{DPI_LABEL}\"");
    let _ = writeln!(svg, "      physical_mm=\"{}\"", PHYSICAL_MM as u32);
    let _ = writeln!(svg, "      origin_world_x=\"{:.1}\"", vp.origin_world_x);
    let _ = writeln!(svg, "      origin_world_y=\"{:.1}\"", vp.origin_world_y);
    let _ = writeln!(svg, "      primary_marker_x=\"{cx:.1}\"");
    let _ = writeln!(svg, "      primary_marker_y=\"{cy:.1}\" />");
    let _ = writeln!(svg, "  </metadata>");
    write_natural_patterns(&mut svg);

    // Layer 1: background
    let _ = writeln!(svg, "  <g id=\"background\">");
    let _ = writeln!(
        svg,
        "    <rect x=\"0\" y=\"0\" width=\"{CANVAS_PX}\" height=\"{CANVAS_PX}\" fill=\"{LAND}\"/>"
    );
    let _ = writeln!(svg, "  </g>");

    // Layer 2: natural-zones (fixed z-order via BTreeMap<NaturalZoneKind, _>)
    let _ = writeln!(svg, "  <g id=\"natural-zones\">");
    for (&kind, polys) in &geom.natural_zones {
        let fill = natural_zone_fill(kind);
        for poly in polys {
            let d = format_polygon_d(poly);
            if !d.is_empty() {
                let _ = writeln!(
                    svg,
                    "    <path d=\"{d}\" fill=\"{fill}\" fill-rule=\"evenodd\"/>"
                );
            }
        }
    }
    let _ = writeln!(svg, "  </g>");

    // Layer 3: water (water-areas + waterways)
    let _ = writeln!(svg, "  <g id=\"water\">");
    let _ = writeln!(
        svg,
        "    <g id=\"water-areas\" fill=\"{WATER}\" fill-rule=\"evenodd\">"
    );
    for poly in &geom.water_areas {
        let d = format_polygon_d(poly);
        if !d.is_empty() {
            let _ = writeln!(svg, "      <path d=\"{d}\"/>");
        }
    }
    let _ = writeln!(svg, "    </g>");
    let _ = writeln!(
        svg,
        "    <g id=\"waterways\" fill=\"none\" stroke=\"{WATER}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"
    );
    for (&kind, lines) in &geom.waterways {
        let w = waterway_width(kind);
        for line in lines {
            let mut d = String::new();
            format_path_into(&mut d, line);
            let _ = writeln!(svg, "      <path d=\"{d}\" stroke-width=\"{w:.1}\"/>");
        }
    }
    let _ = writeln!(svg, "    </g>");
    let _ = writeln!(svg, "  </g>");

    // Layer 4: roads (fixed z-order Secondary -> Primary -> Trunk -> Motorway)
    let _ = writeln!(
        svg,
        "  <g id=\"roads\" fill=\"none\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"
    );
    for (&kind, lines) in &geom.roads {
        let (color, width) = road_style(kind);
        for line in lines {
            let mut d = String::new();
            format_path_into(&mut d, line);
            let _ = writeln!(
                svg,
                "    <path d=\"{d}\" stroke=\"{color}\" stroke-width=\"{width:.1}\"/>"
            );
        }
    }
    let _ = writeln!(svg, "  </g>");

    // Layer 5: transit (light gray subtly tinted per MRT line, no station labels)
    let _ = writeln!(
        svg,
        "  <g id=\"transit\" fill=\"none\" stroke-width=\"{TRANSIT_WIDTH:.1}\" stroke-linecap=\"round\" stroke-linejoin=\"round\">"
    );
    for line in &geom.transit {
        let mut d = String::new();
        format_path_into(&mut d, &line.path);
        let _ = writeln!(svg, "    <path d=\"{d}\" stroke=\"{}\"/>", line.color);
    }
    let _ = writeln!(svg, "  </g>");

    // Layer 6: labels (42 px geographic water/sea/river labels)
    let _ = writeln!(
        svg,
        "  <g id=\"labels\" font-family=\"{FONT_FAMILY}\" font-size=\"{}\" text-anchor=\"middle\" dominant-baseline=\"central\">",
        LABEL_FONT_PX as u32
    );
    for lbl in &layout.labels {
        let escaped = xml_escape(&lbl.name);
        let _ = writeln!(
            svg,
            "    <text x=\"{:.1}\" y=\"{:.1}\" fill=\"{TEXT}\" stroke=\"{TEXT_HALO}\" stroke-width=\"{}\" paint-order=\"stroke\" stroke-linejoin=\"round\">{escaped}</text>",
            lbl.x,
            lbl.y,
            TEXT_HALO_WIDTH as u32
        );
    }
    let _ = writeln!(svg, "  </g>");

    // Layer 7: landmarks (40 px + circular badge with Material Design Icon, near tail for agent editing)
    let _ = writeln!(
        svg,
        "  <g id=\"landmarks\" font-family=\"{FONT_FAMILY}\" font-size=\"{}\" text-anchor=\"middle\" dominant-baseline=\"central\">",
        LANDMARK_FONT_PX as u32
    );
    for lm in &layout.landmarks {
        let escaped = xml_escape(&lm.name);
        let mdi_d = landmark_mdi_path(lm.icon);
        let icon_scale = 1.3_f64;
        let icon_tx = lm.badge_x - 12.0 * icon_scale;
        let icon_ty = lm.badge_y - 12.0 * icon_scale;
        let _ = writeln!(
            svg,
            "    <circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"{}\" fill=\"{TEXT_HALO}\" stroke=\"{TEXT}\" stroke-width=\"{LANDMARK_BADGE_STROKE:.1}\"/>",
            lm.badge_x,
            lm.badge_y,
            LANDMARK_BADGE_R as u32
        );
        let _ = writeln!(
            svg,
            "    <path d=\"{mdi_d}\" fill=\"{TEXT}\" transform=\"translate({icon_tx:.1},{icon_ty:.1}) scale({icon_scale:.2})\"/>"
        );
        let anchor_attr = if lm.text_anchor == TextAnchor::Middle {
            String::new()
        } else {
            format!(" text-anchor=\"{}\"", lm.text_anchor.as_svg_attr())
        };
        let _ = writeln!(
            svg,
            "    <text x=\"{:.1}\" y=\"{:.1}\"{anchor_attr} fill=\"{TEXT}\" stroke=\"{TEXT_HALO}\" stroke-width=\"{}\" paint-order=\"stroke\" stroke-linejoin=\"round\">{escaped}</text>",
            lm.text_x,
            lm.text_y,
            TEXT_HALO_WIDTH as u32
        );
    }
    let _ = writeln!(svg, "  </g>");

    // Layer 8: markers (topmost target pin at canvas center: 3 concentric circles)
    let _ = writeln!(svg, "  <g id=\"markers\">");
    let _ = writeln!(
        svg,
        "    <circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{}\" fill=\"{ACCENT}\" fill-opacity=\"{MARKER_HALO_OPACITY:.2}\"/>",
        MARKER_HALO_R as u32
    );
    let _ = writeln!(
        svg,
        "    <circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{}\" fill=\"{TEXT_HALO}\"/>",
        MARKER_RING_R as u32
    );
    let _ = writeln!(
        svg,
        "    <circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"{}\" fill=\"{ACCENT}\"/>",
        MARKER_DOT_R as u32
    );
    let _ = writeln!(svg, "  </g>");
    let _ = writeln!(svg, "</svg>");

    svg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::input::Coord;
    use crate::map::layout::PlacedLandmark;

    #[test]
    fn xml_escapes_all_five_entities() {
        assert_eq!(
            xml_escape("A & B <C> \"D\" 'E'").as_ref(),
            "A &amp; B &lt;C&gt; &quot;D&quot; &apos;E&apos;"
        );
        assert!(matches!(xml_escape("淡水河"), Cow::Borrowed("淡水河")));
    }

    #[test]
    fn emits_metadata_and_eight_fixed_layers_in_order() {
        let vp = Viewport::new(
            Coord {
                lat: 25.1676167,
                lon: 121.4200611,
            },
            15,
        );
        let geom = ProcessedGeometry::default();
        let layout = LayoutResult {
            labels: vec![],
            landmarks: vec![PlacedLandmark {
                name: "A & <B>".into(),
                badge_x: 551.7,
                badge_y: 443.6,
                text_x: 551.7,
                text_y: 399.6,
                text_anchor: TextAnchor::Middle,
                icon: LandmarkIcon::Place,
            }],
            report: Default::default(),
        };
        let svg = emit_svg(&vp, &geom, &layout);

        // Verify metadata sits near top of file (first 20 lines)
        let header: String = svg.lines().take(20).collect::<Vec<_>>().join("\n");
        assert!(header.contains("id=\"render-maps-meta\""));
        assert!(header.contains("schema_version=\"1\""));
        assert!(header.contains("center_lat=\"25.1676167\""));
        assert!(header.contains("origin_world_x=\"7022996.5\""));
        assert!(header.contains("origin_world_y=\"3587433.1\""));

        // Verify exact 8-layer order
        let layer_ids = [
            "id=\"background\"",
            "id=\"natural-zones\"",
            "id=\"water\"",
            "id=\"roads\"",
            "id=\"transit\"",
            "id=\"labels\"",
            "id=\"landmarks\"",
            "id=\"markers\"",
        ];
        let mut last_pos = 0;
        for id in layer_ids {
            let pos = svg.find(id).expect("missing expected layer id");
            assert!(pos >= last_pos, "layer {id} appeared out of order");
            last_pos = pos;
        }
        assert!(svg.contains("A &amp; &lt;B&gt;"));
    }
}
