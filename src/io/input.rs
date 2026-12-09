//! Google Maps URL coordinate parsing and output filename stem validation.
//!
//! Accepts `https://www.google.com/maps?q=loc:<lat>,<lon>` links within Web
//! Mercator latitude bounds ([`MAX_MERCATOR_LAT`]) and rejects deferred v1
//! formats (short links, `/@` place URLs, GPX, and image files) with distinct
//! error variants. Also validates and generates safe output filename stems.

use url::Url;

use crate::error::RenderError;

pub const MAX_MERCATOR_LAT: f64 = 85.05112878;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coord {
    pub lat: f64,
    pub lon: f64,
}

/// Parse a Google Maps GPS link of the form `https://www.google.com/maps?q=loc:<lat>,<lon>`.
pub fn parse_google_maps_url(raw: &str) -> Result<Coord, RenderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RenderError::InvalidInput {
            target: raw.to_string(),
            message: "empty input URL".to_string(),
        });
    }

    let lower = trimmed.to_ascii_lowercase();
    for ext in [".gpx", ".jpg", ".jpeg", ".png", ".heic", ".webp", ".tiff"] {
        if lower.ends_with(ext) {
            return Err(RenderError::DeferredInputFormat {
                target: trimmed.to_string(),
                message: format!("file input ({ext}) is deferred from v1"),
            });
        }
    }

    let parsed = Url::parse(trimmed).map_err(|e| RenderError::InvalidInput {
        target: trimmed.to_string(),
        message: format!("failed to parse URL: {e}"),
    })?;

    match parsed.scheme() {
        "https" | "http" => {}
        other => {
            return Err(RenderError::InvalidInput {
                target: trimmed.to_string(),
                message: format!("unsupported URL scheme '{other}'"),
            });
        }
    }

    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "maps.app.goo.gl" || host == "goo.gl" {
        return Err(RenderError::DeferredInputFormat {
            target: trimmed.to_string(),
            message: "Google Maps short links (maps.app.goo.gl / goo.gl) are deferred from v1"
                .to_string(),
        });
    }

    if host != "www.google.com" && host != "google.com" && host != "maps.google.com" {
        return Err(RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("expected google.com host, got '{host}'"),
        });
    }

    let path = parsed.path();
    if path.contains("/@") || trimmed.contains("!3d") || trimmed.contains("!4d") {
        // Only treat as deferred if ?q=loc: is not provided.
        let has_q_loc = parsed
            .query_pairs()
            .any(|(k, v)| k == "q" && v.trim().to_ascii_lowercase().starts_with("loc:"));
        if !has_q_loc {
            return Err(RenderError::DeferredInputFormat {
                target: trimmed.to_string(),
                message: "Google Maps '/@lat,lon' and '!3d!4d' place URLs are deferred from v1"
                    .to_string(),
            });
        }
    }

    if !path.starts_with("/maps") && host != "maps.google.com" {
        return Err(RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("expected '/maps' path, got '{path}'"),
        });
    }

    let q_val = parsed
        .query_pairs()
        .find(|(k, _)| k == "q")
        .map(|(_, v)| v.into_owned())
        .ok_or_else(|| RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: "missing 'q=loc:<lat>,<lon>' query parameter".to_string(),
        })?;

    let q_trimmed = q_val.trim();
    let coords_part = q_trimmed
        .strip_prefix("loc:")
        .or_else(|| q_trimmed.strip_prefix("LOC:"))
        .ok_or_else(|| RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("expected 'q=loc:<lat>,<lon>', got 'q={q_trimmed}'"),
        })?;

    let parts: Vec<&str> = coords_part.split(',').collect();
    if parts.len() != 2 {
        return Err(RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("expected exactly 'lat,lon' in '{coords_part}'"),
        });
    }

    let lat: f64 = parts[0]
        .trim()
        .parse()
        .map_err(|_| RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("invalid latitude '{}'", parts[0].trim()),
        })?;
    let lon: f64 = parts[1]
        .trim()
        .parse()
        .map_err(|_| RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("invalid longitude '{}'", parts[1].trim()),
        })?;

    if !lat.is_finite() || !(-MAX_MERCATOR_LAT..=MAX_MERCATOR_LAT).contains(&lat) {
        return Err(RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!(
                "latitude {lat} out of Web Mercator bounds [-{MAX_MERCATOR_LAT}, {MAX_MERCATOR_LAT}]"
            ),
        });
    }
    if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
        return Err(RenderError::InvalidInput {
            target: trimmed.to_string(),
            message: format!("longitude {lon} out of bounds [-180.0, 180.0]"),
        });
    }

    Ok(Coord { lat, lon })
}

/// Validate `--name <STEM>` as a single safe filename component without path traversal.
pub fn validate_stem(stem: &str) -> Result<&str, RenderError> {
    if stem.is_empty() {
        return Err(RenderError::InvalidInput {
            target: stem.to_string(),
            message: "--name cannot be empty".to_string(),
        });
    }
    if stem.starts_with('.')
        || stem.contains("..")
        || stem.contains('/')
        || stem.contains('\\')
        || stem.chars().any(|c| c.is_control())
    {
        return Err(RenderError::InvalidInput {
            target: stem.to_string(),
            message: "--name must be a single filename without '/', '\\', '..', leading '.', or control characters".to_string(),
        });
    }
    Ok(stem)
}

/// Deterministic default output stem when `--name` is omitted.
pub fn default_stem(coord: Coord, zoom: u8) -> String {
    format!("map-{:.6}-{:.6}-z{}", coord.lat, coord.lon, zoom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_and_encoded_urls() {
        let c = parse_google_maps_url(
            "https://www.google.com/maps?q=loc:25.1676167,121.4200611&hl=zh-TW",
        )
        .unwrap();
        assert!((c.lat - 25.1676167).abs() < 1e-9);
        assert!((c.lon - 121.4200611).abs() < 1e-9);

        let c2 =
            parse_google_maps_url("http://google.com/maps?q=loc%3A25.1642%2C121.4220").unwrap();
        assert!((c2.lat - 25.1642).abs() < 1e-9);
        assert!((c2.lon - 121.4220).abs() < 1e-9);
    }

    #[test]
    fn rejects_deferred_and_out_of_bounds_inputs() {
        assert!(matches!(
            parse_google_maps_url("https://maps.app.goo.gl/abc123"),
            Err(RenderError::DeferredInputFormat { .. })
        ));
        assert!(matches!(
            parse_google_maps_url("https://www.google.com/maps/@25.0,121.5,15z"),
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
        assert!(matches!(
            parse_google_maps_url("https://www.google.com/maps?q=loc:NaN,121.5"),
            Err(RenderError::InvalidInput { .. })
        ));
    }

    #[test]
    fn validates_stem_safely() {
        assert_eq!(validate_stem("bali-2026").unwrap(), "bali-2026");
        assert!(validate_stem("").is_err());
        assert!(validate_stem("../escape").is_err());
        assert!(validate_stem("a/b").is_err());
        assert!(validate_stem("a\\b").is_err());
        assert!(validate_stem(".hidden").is_err());
        assert!(validate_stem("bad\nname").is_err());
        assert_eq!(
            default_stem(
                Coord {
                    lat: 25.1676167,
                    lon: 121.4200611
                },
                15
            ),
            "map-25.167617-121.420061-z15"
        );
    }
}
