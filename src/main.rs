//! CLI entrypoint for rendering Google Maps links and re-rasterizing SVGs.
//!
//! Exposes two subcommands: `render` (end-to-end fetch, geometry, SVG, PNG,
//! and optional OSM verification overlay) and `rasterize` (re-render a locally
//! edited SVG to a 1200x1200 435-DPI PNG). Diagnostic logs go to `stderr`.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use render_maps::style::{DEFAULT_ZOOM, MAX_ZOOM, MIN_ZOOM};
use render_maps::{run_rasterize, run_render, RasterizeArgs, RenderArgs};

#[derive(Debug, Parser)]
#[command(
    name = "render-maps",
    version,
    about = "Deterministic pure-Rust muted-color ecology map generator for 7cm x 7cm journal prints"
)]
struct Cli {
    /// Increase diagnostic verbosity (DEBUG logs to stderr)
    #[arg(short, long, global = true, conflicts_with = "quiet")]
    verbose: bool,

    /// Suppress non-error logs (ERROR only to stderr)
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Render a Google Maps '?q=loc:<lat>,<lon>' link into muted-color SVG + PNG (+ optional OSM overlay)
    Render {
        /// Google Maps URL (e.g. 'https://www.google.com/maps?q=loc:25.1676167,121.4200611')
        url: String,

        /// Output directory
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,

        /// Output filename stem (defaults to map-<lat6>-<lon6>-z<zoom>)
        #[arg(long)]
        name: Option<String>,

        /// Web Mercator zoom level (14..=16)
        #[arg(long, default_value_t = DEFAULT_ZOOM, value_parser = parse_zoom)]
        zoom: u8,

        /// Skip OSM raster basemap and 50/50 overlay verification outputs
        #[arg(long)]
        no_verify: bool,

        /// Bypass cached MVT and OSM tiles and prune stale MVT snapshot versions
        #[arg(long)]
        refresh: bool,

        /// Overwrite existing output files
        #[arg(long)]
        force: bool,
    },

    /// Re-rasterize an edited SVG into a 1200x1200 435-DPI PNG (and optional 50/50 OSM overlay)
    Rasterize {
        /// Path to the SVG file (max 10 MB)
        svg: PathBuf,

        /// Destination PNG path (defaults to <svg_stem>.png alongside the input SVG)
        #[arg(long)]
        out: Option<PathBuf>,

        /// Existing 1200x1200 OSM verification PNG (must be paired with --overlay)
        #[arg(long, requires = "overlay")]
        osm: Option<PathBuf>,

        /// Destination 50/50 overlay PNG path (must be paired with --osm)
        #[arg(long, requires = "osm")]
        overlay: Option<PathBuf>,

        /// Overwrite existing output PNG file(s)
        #[arg(long)]
        force: bool,
    },
}

fn parse_zoom(s: &str) -> Result<u8, String> {
    let z: u8 = s
        .parse()
        .map_err(|_| format!("invalid zoom '{s}': expected integer {MIN_ZOOM}..={MAX_ZOOM}"))?;
    if (MIN_ZOOM..=MAX_ZOOM).contains(&z) {
        Ok(z)
    } else {
        Err(format!(
            "zoom {z} out of supported v1 range ({MIN_ZOOM}..={MAX_ZOOM})"
        ))
    }
}

fn init_tracing(verbose: bool, quiet: bool) {
    let level = if quiet {
        "error"
    } else if verbose {
        "render_maps=debug,info"
    } else {
        "render_maps=info,warn"
    };
    let filter = EnvFilter::new(level);
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(cli.verbose, cli.quiet);

    let result = match cli.command {
        Commands::Render {
            url,
            out_dir,
            name,
            zoom,
            no_verify,
            refresh,
            force,
        } => {
            run_render(RenderArgs {
                url,
                out_dir,
                name,
                zoom,
                no_verify,
                refresh,
                force,
            })
            .await
        }
        Commands::Rasterize {
            svg,
            out,
            osm,
            overlay,
            force,
        } => {
            run_rasterize(RasterizeArgs {
                svg_path: svg,
                out_png: out,
                osm_png: osm,
                overlay_png: overlay,
                force,
            })
            .await
        }
    };

    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(
                stage = err.stage(),
                target = %err.target(),
                hint = %err.hint(),
                error = %err,
                "render-maps failed"
            );
            ExitCode::FAILURE
        }
    }
}
