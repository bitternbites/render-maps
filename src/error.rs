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

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to persist temporary file: {0}")]
    Persist(#[from] tempfile::PersistError),

    #[error("HTTP client error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("concurrency semaphore closed: {0}")]
    Semaphore(#[from] tokio::sync::AcquireError),

    #[error("background task join failed: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),

    #[error("SVG parse error: {0}")]
    SvgParse(#[from] resvg::usvg::Error),

    #[error("PNG encode error: {0}")]
    PngEncode(#[from] png::EncodingError),

    #[error("PNG decode error: {0}")]
    PngDecode(#[from] png::DecodingError),
}

impl RenderError {
    pub fn stage(&self) -> &'static str {
        match self {
            Self::InvalidInput { .. } | Self::DeferredInputFormat { .. } => "input",
            Self::Network { .. } | Self::Http(_) | Self::Semaphore(_) => "fetch",
            Self::FontIntegrity { .. } => "font",
            Self::CacheIo { .. } | Self::OutputExists { .. } | Self::Io(_) | Self::Persist(_) => {
                "io"
            }
            Self::MvtDecode { .. } => "mvt_geometry",
            Self::SvgRasterize { .. }
            | Self::SvgParse(_)
            | Self::PngEncode(_)
            | Self::PngDecode(_) => "rasterize",
            Self::TaskJoin(_) => "runtime",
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
            Self::Io(_) | Self::Persist(_) => "<io>".to_string(),
            Self::Http(_) | Self::Semaphore(_) => "<http>".to_string(),
            Self::TaskJoin(_) => "<task>".to_string(),
            Self::SvgParse(_) => "<svg>".to_string(),
            Self::PngEncode(_) | Self::PngDecode(_) => "<png>".to_string(),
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
            Self::Network { .. } | Self::Http(_) | Self::Semaphore(_) => {
                "Check internet connectivity, retry later, or pass --no-verify if tile.openstreetmap.org is rate-limiting.".to_string()
            }
            Self::FontIntegrity { .. } => {
                "Verify network access to GitHub raw font asset or remove any corrupted file under $XDG_CACHE_HOME/render-maps/v1/fonts/.".to_string()
            }
            Self::CacheIo { .. } | Self::Io(_) | Self::Persist(_) => {
                "Check directory permissions and free disk space for $XDG_CACHE_HOME/render-maps/v1/ and --out-dir.".to_string()
            }
            Self::OutputExists { .. } => {
                "Pass --force to overwrite existing outputs or choose a different --out-dir / --name.".to_string()
            }
            Self::MvtDecode { .. } => {
                "Run with --refresh to re-fetch MVT tiles, or re-run with -v to inspect failing tile coordinates.".to_string()
            }
            Self::SvgRasterize { .. }
            | Self::SvgParse(_)
            | Self::PngEncode(_)
            | Self::PngDecode(_) => {
                "Ensure the SVG is well-formed XML, <= 10 MB, and contains no blocked external image references.".to_string()
            }
            Self::TaskJoin(_) => {
                "An internal worker task panicked; re-run with -v to inspect the logs.".to_string()
            }
        }
    }
}

// `mvt_reader::error::ParserError` is `!Send`, so convert it to `String` to keep `RenderError: Send`.
impl From<mvt_reader::error::ParserError> for RenderError {
    fn from(e: mvt_reader::error::ParserError) -> Self {
        Self::MvtDecode {
            target: "<mvt>".to_string(),
            message: e.to_string(),
        }
    }
}
