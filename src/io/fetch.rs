//! Concurrent HTTP fetching with retries, cache probing, and font verification.
//!
//! [`Fetcher`] enforces separate concurrency limits for OpenFreeMap and OSM
//! tile servers, retries transient failures with exponential backoff, and
//! validates cached tiles before reuse. [`load_cached_font`] verifies the
//! cached CJK font's SHA-256 digest without constructing an HTTP client.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use flate2::read::GzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::error::RenderError;
use crate::io::cache::{CacheStore, StagedTempFile};
use crate::map::projection::TileCoord;
use crate::render::verify::decode_png_to_rgb;
use crate::style::{
    FONT_SHA256, FONT_URL, OPENFREEMAP_TILEJSON_URL, OSM_MAP_API_URL, OSM_TILE_URL_TEMPLATE,
    USER_AGENT,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RETRIES: usize = 3;
const OPENFREEMAP_CONCURRENCY: usize = 4;
const OSMF_CONCURRENCY: usize = 2;

#[derive(Debug, Clone, Copy, Default)]
pub struct CacheStats {
    pub hits: usize,
    pub misses: usize,
}

#[derive(Debug, Deserialize)]
struct TileJsonDoc {
    tiles: Vec<String>,
}

enum HttpOutcome {
    Ok(Vec<u8>),
    NotFound(u16),
}

#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
    openfreemap_sem: Arc<Semaphore>,
    osmf_sem: Arc<Semaphore>,
    tilejson_url: String,
    osm_tile_template: String,
    font_url: String,
    font_sha256: String,
    retry_base_delay_ms: u64,
}

/// Load and SHA-256 verify the cached CJK font without constructing an HTTP client.
/// Returns `Ok(None)` on cache miss (and removes any corrupt cached file).
pub async fn load_cached_font(
    cache: &CacheStore,
    expected_sha: &str,
) -> Result<Option<Arc<Vec<u8>>>, RenderError> {
    let font_path = cache.font_path();
    if !font_path.exists() {
        return Ok(None);
    }
    let p_clone = font_path.clone();
    let exp_clone = expected_sha.to_string();
    let check = tokio::task::spawn_blocking(move || -> Result<Option<Vec<u8>>, RenderError> {
        let bytes = fs::read(&p_clone)?;
        let actual = sha256_hex(&bytes);
        if actual == exp_clone {
            Ok(Some(bytes))
        } else {
            tracing::warn!(
                path = %p_clone.display(),
                expected = %exp_clone,
                actual = %actual,
                "cached font SHA-256 mismatch; deleting and re-downloading once"
            );
            Ok(None)
        }
    })
    .await??;

    if let Some(valid_bytes) = check {
        tracing::debug!(path = %font_path.display(), bytes = valid_bytes.len(), "font cache hit");
        return Ok(Some(Arc::new(valid_bytes)));
    }
    cache.remove_corrupt(&font_path);
    Ok(None)
}

async fn probe_cached_tiles(
    cache: CacheStore,
    tiles: Vec<TileCoord>,
    bypass_cache: bool,
    path_for: impl Fn(&CacheStore, TileCoord) -> std::path::PathBuf + Send + 'static,
    validate: fn(&[u8]) -> bool,
    kind_label: &'static str,
) -> Result<(BTreeMap<TileCoord, Vec<u8>>, Vec<TileCoord>, CacheStats), RenderError> {
    if bypass_cache {
        let stats = CacheStats {
            hits: 0,
            misses: tiles.len(),
        };
        return Ok((BTreeMap::new(), tiles, stats));
    }
    Ok(tokio::task::spawn_blocking(move || {
        let mut results: BTreeMap<TileCoord, Vec<u8>> = BTreeMap::new();
        let mut stats = CacheStats::default();
        let mut to_fetch: Vec<TileCoord> = Vec::new();
        for tile in tiles {
            let path = path_for(&cache, tile);
            if path.exists() {
                match fs::read(&path) {
                    Ok(bytes) if validate(&bytes) => {
                        stats.hits += 1;
                        results.insert(tile, bytes);
                        continue;
                    }
                    Ok(_) | Err(_) => {
                        tracing::warn!(
                            path = %path.display(),
                            kind = kind_label,
                            "corrupt cached tile; removing and re-fetching"
                        );
                        cache.remove_corrupt(&path);
                    }
                }
            }
            stats.misses += 1;
            to_fetch.push(tile);
        }
        (results, to_fetch, stats)
    })
    .await?)
}

impl Fetcher {
    pub fn new() -> Result<Self, RenderError> {
        Self::with_endpoints(
            OPENFREEMAP_TILEJSON_URL.to_string(),
            OSM_TILE_URL_TEMPLATE.to_string(),
            FONT_URL.to_string(),
            FONT_SHA256.to_string(),
            500,
        )
    }

    /// Constructor allowing custom endpoints and retry backoff (used by offline HTTP mock tests).
    pub fn with_endpoints(
        tilejson_url: String,
        osm_tile_template: String,
        font_url: String,
        font_sha256: String,
        retry_base_delay_ms: u64,
    ) -> Result<Self, RenderError> {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .build()?;

        Ok(Self {
            client,
            openfreemap_sem: Arc::new(Semaphore::new(OPENFREEMAP_CONCURRENCY)),
            osmf_sem: Arc::new(Semaphore::new(OSMF_CONCURRENCY)),
            tilejson_url,
            osm_tile_template,
            font_url,
            font_sha256,
            retry_base_delay_ms,
        })
    }

    async fn fetch_with_retry(
        &self,
        url: &str,
        sem: &Arc<Semaphore>,
    ) -> Result<HttpOutcome, RenderError> {
        let mut last_err = String::new();

        for attempt in 0..=MAX_RETRIES {
            let resp_res: Result<(), (String, Option<Duration>, bool)> = {
                let _permit = sem.acquire().await?;

                match self.client.get(url).send().await {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            match resp.bytes().await {
                                Ok(b) => return Ok(HttpOutcome::Ok(b.to_vec())),
                                Err(e) => Err((format!("body read failed: {e}"), None, true)),
                            }
                        } else if status.as_u16() == 404 || status.as_u16() == 410 {
                            return Ok(HttpOutcome::NotFound(status.as_u16()));
                        } else if status.as_u16() == 429 || status.is_server_error() {
                            let retry_after = resp
                                .headers()
                                .get(reqwest::header::RETRY_AFTER)
                                .and_then(|v| v.to_str().ok())
                                .and_then(|s| s.trim().parse::<u64>().ok())
                                .map(|secs| Duration::from_secs(secs.min(30)));
                            Err((format!("HTTP {status}"), retry_after, true))
                        } else {
                            Err((format!("HTTP {status}"), None, false))
                        }
                    }
                    Err(e) => Err((format!("request error: {e}"), None, true)),
                }
            };

            match resp_res {
                Ok(_) => unreachable!(),
                Err((msg, retry_after, retryable)) => {
                    last_err = msg;
                    if !retryable || attempt == MAX_RETRIES {
                        break;
                    }
                    let delay = retry_after.unwrap_or_else(|| {
                        let mult = 1u64 << attempt.min(6);
                        Duration::from_millis(self.retry_base_delay_ms.saturating_mul(mult))
                    });
                    tracing::warn!(
                        url = url,
                        attempt = attempt + 1,
                        delay_ms = delay.as_millis() as u64,
                        error = %last_err,
                        "retrying transient HTTP error"
                    );
                    tokio::time::sleep(delay).await;
                }
            }
        }

        Err(RenderError::Network {
            target: url.to_string(),
            message: format!("exhausted retries ({MAX_RETRIES}): {last_err}"),
        })
    }

    /// Ensure the locked Traditional Chinese font exists in XDG cache and matches `FONT_SHA256`.
    /// Never falls back to system fonts; corrupt cache is deleted and re-fetched once.
    pub async fn ensure_font(&self, cache: &CacheStore) -> Result<Arc<Vec<u8>>, RenderError> {
        if let Some(cached) = load_cached_font(cache, &self.font_sha256).await? {
            return Ok(cached);
        }
        let font_path = cache.font_path();
        let expected_sha = self.font_sha256.clone();

        tracing::info!(url = %self.font_url, "downloading locked CJK font asset");
        let bytes = match self
            .fetch_with_retry(&self.font_url, &self.openfreemap_sem)
            .await?
        {
            HttpOutcome::Ok(b) => b,
            HttpOutcome::NotFound(code) => {
                return Err(RenderError::FontIntegrity {
                    target: self.font_url.clone(),
                    message: format!("font download returned HTTP {code}"),
                });
            }
        };

        let p_clone = font_path.clone();
        let url_clone = self.font_url.clone();
        let verified = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, RenderError> {
            let actual = sha256_hex(&bytes);
            if actual != expected_sha {
                return Err(RenderError::FontIntegrity {
                    target: url_clone,
                    message: format!(
                        "downloaded font SHA-256 mismatch (expected {expected_sha}, got {actual}); refusing to cache at {}",
                        p_clone.display()
                    ),
                });
            }
            StagedTempFile::write(&p_clone, &bytes)?.commit_replace(true)?;
            Ok(bytes)
        })
        .await??;

        tracing::info!(path = %font_path.display(), bytes = verified.len(), "font verified and cached");
        Ok(Arc::new(verified))
    }

    async fn load_or_fetch_tilejson(
        &self,
        cache: &CacheStore,
        force_fetch: bool,
    ) -> Result<(String, String), RenderError> {
        let tj_path = cache.tilejson_path();
        if !force_fetch && tj_path.exists() {
            match fs::read(&tj_path)
                .ok()
                .and_then(|b| parse_tilejson_bytes(&b).ok())
            {
                Some(parsed) => {
                    tracing::debug!(version = %parsed.0, "TileJSON cache hit");
                    return Ok(parsed);
                }
                None => {
                    tracing::warn!(
                        path = %tj_path.display(),
                        "cached tilejson.json is corrupt; deleting and re-fetching"
                    );
                    cache.remove_corrupt(&tj_path);
                }
            }
        }

        let bytes = match self
            .fetch_with_retry(&self.tilejson_url, &self.openfreemap_sem)
            .await?
        {
            HttpOutcome::Ok(b) => b,
            HttpOutcome::NotFound(code) => {
                return Err(RenderError::Network {
                    target: self.tilejson_url.clone(),
                    message: format!("TileJSON endpoint returned HTTP {code}"),
                });
            }
        };
        let parsed = parse_tilejson_bytes(&bytes).map_err(|msg| RenderError::Network {
            target: self.tilejson_url.clone(),
            message: msg,
        })?;
        StagedTempFile::write(&tj_path, &bytes)?.commit_replace(false)?;
        tracing::debug!(version = %parsed.0, template = %parsed.1, "fetched fresh TileJSON");
        Ok(parsed)
    }

    /// Fetch or load from cache all MVT `.pbf` tiles for `tiles` under a single consistent
    /// OpenFreeMap snapshot `<version>`. Automatically self-heals once on HTTP 404/410.
    pub async fn fetch_mvt_tiles(
        &self,
        cache: &CacheStore,
        tiles: &[TileCoord],
        refresh: bool,
    ) -> Result<(BTreeMap<TileCoord, Vec<u8>>, CacheStats), RenderError> {
        let unique_tiles: Vec<TileCoord> = tiles
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let (mut version, mut template) = self.load_or_fetch_tilejson(cache, refresh).await?;

        match self
            .fetch_mvt_batch(cache, &unique_tiles, &version, &template, refresh)
            .await?
        {
            BatchResult::Complete(map, stats) => {
                if refresh {
                    cache.prune_stale_mvt_versions(&version)?;
                }
                Ok((map, stats))
            }
            BatchResult::StaleSnapshot(status, tile) => {
                tracing::warn!(
                    old_version = %version,
                    tile = %format!("{}/{}/{}", tile.z, tile.x, tile.y),
                    status = status,
                    "OpenFreeMap snapshot rotated (404/410); refreshing TileJSON and re-fetching full render batch"
                );
                let (new_ver, new_tpl) = self.load_or_fetch_tilejson(cache, true).await?;
                version = new_ver;
                template = new_tpl;

                // Force re-fetch of the entire batch under the new version so no cross-version mixing occurs.
                match self
                    .fetch_mvt_batch(cache, &unique_tiles, &version, &template, true)
                    .await?
                {
                    BatchResult::Complete(map, stats) => {
                        if refresh {
                            cache.prune_stale_mvt_versions(&version)?;
                        }
                        Ok((map, stats))
                    }
                    BatchResult::StaleSnapshot(code2, tile2) => Err(RenderError::Network {
                        target: format_tile_url(&template, tile2),
                        message: format!(
                            "MVT tile still returned HTTP {code2} after TileJSON refresh (version {version})"
                        ),
                    }),
                }
            }
        }
    }

    async fn fetch_mvt_batch(
        &self,
        cache: &CacheStore,
        tiles: &[TileCoord],
        version: &str,
        template: &str,
        bypass_cache: bool,
    ) -> Result<BatchResult, RenderError> {
        let ver_for_probe = version.to_string();
        let (mut results, to_fetch, stats) = probe_cached_tiles(
            cache.clone(),
            tiles.to_vec(),
            bypass_cache,
            move |c, t| c.mvt_tile_path(&ver_for_probe, t),
            is_valid_pbf_blob,
            "mvt",
        )
        .await?;

        if to_fetch.is_empty() {
            return Ok(BatchResult::Complete(results, stats));
        }

        let mut set: JoinSet<Result<_, RenderError>> = JoinSet::new();
        for tile in to_fetch {
            let fetcher = self.clone();
            let cache_clone = cache.clone();
            let ver = version.to_string();
            let url = format_tile_url(template, tile);
            set.spawn(async move {
                let outcome = fetcher
                    .fetch_with_retry(&url, &fetcher.openfreemap_sem)
                    .await?;
                match outcome {
                    HttpOutcome::NotFound(code) => Ok((tile, None, Some(code))),
                    HttpOutcome::Ok(bytes) => {
                        let path = cache_clone.mvt_tile_path(&ver, tile);
                        let validated = tokio::task::spawn_blocking(move || {
                            if !is_valid_pbf_blob(&bytes) {
                                return Err(RenderError::MvtDecode {
                                    target: url,
                                    message: "downloaded MVT payload is empty or invalid protobuf"
                                        .to_string(),
                                });
                            }
                            StagedTempFile::write(&path, &bytes)?.commit_replace(false)?;
                            Ok(bytes)
                        })
                        .await??;
                        Ok((tile, Some(validated), None))
                    }
                }
            });
        }

        while let Some(joined) = set.join_next().await {
            let item = joined??;
            match item {
                (tile, Some(bytes), None) => {
                    results.insert(tile, bytes);
                }
                (tile, None, Some(code)) => {
                    set.abort_all();
                    return Ok(BatchResult::StaleSnapshot(code, tile));
                }
                _ => unreachable!(),
            }
        }

        Ok(BatchResult::Complete(results, stats))
    }

    /// Fetch or load from cache all 256x256 OSM raster PNG tiles for verification overlay,
    /// strictly bounded by OSMF `Semaphore(2)`.
    pub async fn fetch_osm_tiles(
        &self,
        cache: &CacheStore,
        tiles: &[TileCoord],
        refresh: bool,
    ) -> Result<(BTreeMap<TileCoord, Vec<u8>>, CacheStats), RenderError> {
        let unique_tiles: Vec<TileCoord> = tiles
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let (mut results, to_fetch, stats) = probe_cached_tiles(
            cache.clone(),
            unique_tiles,
            refresh,
            |c, t| c.osm_tile_path(t),
            is_valid_osm_png,
            "osm",
        )
        .await?;

        if to_fetch.is_empty() {
            return Ok((results, stats));
        }

        let mut set = JoinSet::new();
        for tile in to_fetch {
            let fetcher = self.clone();
            let cache_clone = cache.clone();
            let url = format_tile_url(&self.osm_tile_template, tile);
            set.spawn(async move {
                let outcome = fetcher.fetch_with_retry(&url, &fetcher.osmf_sem).await?;
                match outcome {
                    HttpOutcome::NotFound(code) => Err(RenderError::Network {
                        target: url,
                        message: format!("OSM raster tile returned HTTP {code}"),
                    }),
                    HttpOutcome::Ok(bytes) => {
                        let path = cache_clone.osm_tile_path(tile);
                        let validated = tokio::task::spawn_blocking(move || {
                            if !is_valid_osm_png(&bytes) {
                                return Err(RenderError::Network {
                                    target: url,
                                    message: "downloaded OSM tile is not a valid 256x256 PNG"
                                        .to_string(),
                                });
                            }
                            StagedTempFile::write(&path, &bytes)?.commit_replace(false)?;
                            Ok(bytes)
                        })
                        .await??;
                        Ok((tile, validated))
                    }
                }
            });
        }

        while let Some(joined) = set.join_next().await {
            let (tile, bytes) = joined??;
            results.insert(tile, bytes);
        }

        Ok((results, stats))
    }
}

enum BatchResult {
    Complete(BTreeMap<TileCoord, Vec<u8>>, CacheStats),
    StaleSnapshot(u16, TileCoord),
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn format_tile_url(template: &str, tile: TileCoord) -> String {
    template
        .replace("{z}", &tile.z.to_string())
        .replace("{x}", &tile.x.to_string())
        .replace("{y}", &tile.y.to_string())
}

/// Extract `(version, tiles[0])` from OpenFreeMap TileJSON bytes.
pub fn parse_tilejson_bytes(bytes: &[u8]) -> Result<(String, String), String> {
    let doc: TileJsonDoc =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid TileJSON: {e}"))?;
    let template = doc
        .tiles
        .into_iter()
        .next()
        .ok_or_else(|| "TileJSON contains empty tiles array".to_string())?;
    let version = extract_version_from_template(&template);
    Ok((version, template))
}

pub fn extract_version_from_template(template: &str) -> String {
    // Look for segment right before `/{z}/`, e.g. `.../planet/20261122_124456_pt/{z}/{x}/{y}.pbf`
    if let Some(prefix) = template.split("/{z}/").next() {
        if let Some(seg) = prefix.rsplit('/').next() {
            let valid = !seg.is_empty()
                && seg != "planet"
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
            if valid {
                return seg.to_string();
            }
        }
    }
    sha256_hex(template.as_bytes())[..12].to_string()
}

fn is_valid_pbf_blob(raw: &[u8]) -> bool {
    if raw.is_empty() {
        return false;
    }
    let uncompressed = if raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b {
        let mut dec = GzDecoder::new(raw);
        let mut buf = Vec::new();
        if dec.read_to_end(&mut buf).is_err() {
            return false;
        }
        buf
    } else {
        raw.to_vec()
    };
    mvt_reader::Reader::new(uncompressed).is_ok()
}

fn is_valid_osm_png(raw: &[u8]) -> bool {
    matches!(decode_png_to_rgb(raw, "<osm-tile>"), Ok((256, 256, _)))
}

#[derive(Debug, Deserialize)]
struct OsmMapResp {
    #[serde(default)]
    elements: Vec<OsmMapElement>,
}

#[derive(Debug, Deserialize)]
struct OsmMapElement {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    id: i64,
    #[serde(default)]
    lat: f64,
    #[serde(default)]
    lon: f64,
    #[serde(default)]
    nodes: Vec<i64>,
    #[serde(default)]
    members: Vec<OsmMapMember>,
    #[serde(default)]
    tags: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct OsmMapMember {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(rename = "ref", default)]
    ref_id: i64,
}

fn parse_osm_transit_color(
    raw: &[u8],
    target_lat: f64,
    target_lon: f64,
    target_dir_xy: (f64, f64),
) -> Option<String> {
    let doc: OsmMapResp = serde_json::from_slice(raw).ok()?;
    let mut node_coords: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    let mut way_nodes: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut way_colors: BTreeMap<i64, String> = BTreeMap::new();
    let mut fallback_color: Option<String> = None;

    for el in &doc.elements {
        match el.kind.as_str() {
            "node" => {
                node_coords.insert(el.id, (el.lat, el.lon));
            }
            "way" => {
                way_nodes.insert(el.id, el.nodes.clone());
            }
            "relation" => {
                let route = el.tags.get("route").map(|s| s.as_str()).unwrap_or("");
                if !matches!(route, "subway" | "light_rail") {
                    continue;
                }
                if let Some(color) = el
                    .tags
                    .get("colour")
                    .or_else(|| el.tags.get("color"))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    if fallback_color.is_none() {
                        fallback_color = Some(color.to_string());
                    }
                    for m in &el.members {
                        if m.kind == "way" {
                            way_colors.entry(m.ref_id).or_insert_with(|| color.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Score each candidate subway/light_rail way by distance to `(target_lat, target_lon)`
    // and directional alignment with `target_dir_xy` (screen x = +lon, screen y = -lat).
    let cos_lat = target_lat.to_radians().cos().max(0.1);
    let mut best: Option<(f64, String)> = None;
    for (way_id, color) in way_colors {
        let Some(nodes) = way_nodes.get(&way_id) else {
            continue;
        };
        for w in nodes.windows(2) {
            let (Some(&(lat1, lon1)), Some(&(lat2, lon2))) =
                (node_coords.get(&w[0]), node_coords.get(&w[1]))
            else {
                continue;
            };
            let ax = (lon1 - target_lon) * cos_lat;
            let ay = -(lat1 - target_lat);
            let bx = (lon2 - target_lon) * cos_lat;
            let by = -(lat2 - target_lat);
            let dx = bx - ax;
            let dy = by - ay;
            let len2 = dx * dx + dy * dy;
            if len2 < 1e-16 {
                continue;
            }
            let t = ((-ax * dx - ay * dy) / len2).clamp(0.0, 1.0);
            let px = ax + t * dx;
            let py = ay + t * dy;
            let dist = px.hypot(py);
            let len = len2.sqrt();
            let align = ((dx / len) * target_dir_xy.0 + (dy / len) * target_dir_xy.1).abs();
            // Prefer aligned ways; penalize perpendicular crossing lines at interchanges.
            let score = dist * (2.0 - align);
            if best.as_ref().map_or(true, |cur| score < cur.0) {
                best = Some((score, color.clone()));
            }
        }
    }
    best.map(|(_, c)| c).or(fallback_color)
}

impl Fetcher {
    /// Probe the official OSM 0.6 `map.json` API with a tiny ~85 m bbox around `(lat, lon)`
    /// to find the `colour` tag of the `subway` or `light_rail` route relation best matching
    /// `(lat, lon)` and screen-space tangent `dir_xy`.
    /// Cached on disk; returns `None` on any error so rendering never fails.
    pub async fn fetch_transit_color_at(
        &self,
        cache: &CacheStore,
        lat: f64,
        lon: f64,
        dir_xy: (f64, f64),
        refresh: bool,
    ) -> Option<String> {
        let key_str = format!("osm06v6:{lat:.4},{lon:.4},{:.1},{:.1}", dir_xy.0, dir_xy.1);
        let key = &sha256_hex(key_str.as_bytes())[..16];
        let cache_path = cache.overpass_transit_path(key);

        if !refresh && cache_path.exists() {
            if let Ok(text) = fs::read_to_string(&cache_path) {
                let trimmed = text.trim();
                return (trimmed != "none" && !trimmed.is_empty()).then(|| trimmed.to_string());
            }
            cache.remove_corrupt(&cache_path);
        }

        // Start tight (~85 m) to stay well under OSM's 50k node limit; widen once (~190 m)
        // if a long straight tunnel has no OSM nodes inside the inner box.
        let mut color: Option<String> = None;
        for half_deg in [0.0008_f64, 0.0018_f64] {
            let url = format!(
                "{OSM_MAP_API_URL}?bbox={:.5},{:.5},{:.5},{:.5}",
                lon - half_deg,
                lat - half_deg,
                lon + half_deg,
                lat + half_deg
            );
            let resp = match self
                .client
                .get(&url)
                .timeout(Duration::from_secs(12))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    tracing::warn!(status = %r.status(), half_deg, "OSM 0.6 transit color HTTP error");
                    break;
                }
                Err(err) => {
                    tracing::warn!(error = %err, half_deg, "OSM 0.6 transit color fetch failed");
                    break;
                }
            };
            let bytes = match resp.bytes().await {
                Ok(b) => b,
                Err(err) => {
                    tracing::warn!(error = %err, half_deg, "OSM 0.6 transit color read failed");
                    break;
                }
            };
            color = parse_osm_transit_color(&bytes, lat, lon, dir_xy);
            if color.is_some() {
                break;
            }
        }
        let cached_val = color.as_deref().unwrap_or("none");
        if let Ok(staged) = StagedTempFile::write(&cache_path, cached_val.as_bytes()) {
            let _ = staged.commit_replace(false);
        }
        tracing::debug!(lat, lon, color = ?color, "OSM 0.6 transit color resolved");
        color
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_openfreemap_version_or_hashes_fallback() {
        assert_eq!(
            extract_version_from_template(
                "https://tiles.openfreemap.org/planet/20261122_124456_pt/{z}/{x}/{y}.pbf"
            ),
            "20261122_124456_pt"
        );
        let fallback =
            extract_version_from_template("https://tiles.openfreemap.org/planet/{z}/{x}/{y}.pbf");
        assert_eq!(fallback.len(), 12);
        assert!(fallback.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
