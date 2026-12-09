//! Structured pipeline errors with stage names and user-facing recovery hints.
//!
//! Every [`RenderError`] variant records the failing target (URL, tile coord,
//! or file path) and maps to a pipeline stage via [`RenderError::stage`] plus
//! an actionable CLI hint via [`RenderError::hint`].

use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid input ({target}): {message}")]
    InvalidInput { target: String, message: String },

    #[error("unsupported v1 input format ({target}): {message}")]
    DeferredInputFormat { target: String, message: String },

    #[error("network request failed ({target}): {message}")]
    Network { target: String, message: String },

    #[error("font integrity or provisioning failed ({target}): {message}")]
    FontIntegrity { target: String, message: String },

    #[error("cache or filesystem I/O failed ({target}): {message}")]
    CacheIo { target: String, message: String },

    #[error("refusing to overwrite existing output file: {}", path.display())]
    OutputExists { path: PathBuf },

    #[error("MVT decode or geometry error ({target}): {message}")]
    MvtDecode { target: String, message: String },

    #[error("SVG parse or rasterization error ({target}): {message}")]
    SvgRasterize { target: String, message: String },
}

impl RenderError {
    pub fn stage(&self) -> &'static str {
        match self {
            Self::InvalidInput { .. } | Self::DeferredInputFormat { .. } => "input",
            Self::Network { .. } => "fetch",
            Self::FontIntegrity { .. } => "font",
            Self::CacheIo { .. } | Self::OutputExists { .. } => "io",
            Self::MvtDecode { .. } => "mvt_geometry",
            Self::SvgRasterize { .. } => "rasterize",
        }
    }

    pub fn target(&self) -> String {
        match self {
            Self::InvalidInput { target, .. }
            | Self::DeferredInputFormat { target, .. }
            | Self::Network { target, .. }
            | Self::FontIntegrity { target, .. }
            | Self::CacheIo { target, .. }
            | Self::MvtDecode { target, .. }
            | Self::SvgRasterize { target, .. } => target.clone(),
            Self::OutputExists { path } => path.display().to_string(),
        }
    }

    pub fn hint(&self) -> String {
        match self {
            Self::InvalidInput { .. } => {
                "Check CLI arguments and pass a quoted URL like 'https://www.google.com/maps?q=loc:25.1676167,121.4200611'.".to_string()
            }
            Self::DeferredInputFormat { .. } => {
                "v1 supports only '?q=loc:<lat>,<lon>'. Convert the link to '?q=loc:<lat>,<lon>' or fall back to render-map-2nd.".to_string()
            }
            Self::Network { .. } => {
                "Check internet connectivity, retry later, or pass --no-verify if tile.openstreetmap.org is rate-limiting.".to_string()
            }
            Self::FontIntegrity { .. } => {
                "Verify network access to GitHub raw font asset or remove any corrupted file under $XDG_CACHE_HOME/render-maps/v1/fonts/.".to_string()
            }
            Self::CacheIo { .. } => {
                "Check directory permissions and free disk space for $XDG_CACHE_HOME/render-maps/v1/ and --out-dir.".to_string()
            }
            Self::OutputExists { .. } => {
                "Pass --force to overwrite existing outputs or choose a different --out-dir / --name.".to_string()
            }
            Self::MvtDecode { .. } => {
                "Run with --refresh to re-fetch MVT tiles, or re-run with -v to inspect failing tile coordinates.".to_string()
            }
            Self::SvgRasterize { .. } => {
                "Ensure the SVG is well-formed XML, <= 10 MB, and contains no blocked external image references.".to_string()
            }
        }
    }
}
