//! XDG cache layout and atomic temporary file staging for tiles and fonts.
//!
//! [`CacheStore`] resolves `$XDG_CACHE_HOME/render-maps/v1` (falling back to
//! `$HOME/.cache/render-maps/v1`) and organizes OpenFreeMap MVT snapshots by
//! version, OSM raster tiles by `z/x/y`, and the verified CJK font.
//! [`StagedTempFile`] writes to a sibling temporary file and cleans up on drop
//! unless explicitly committed, preventing partial writes on failure.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

use crate::error::RenderError;
use crate::map::projection::TileCoord;
use crate::style::FONT_FILENAME;

#[derive(Debug, Clone)]
pub struct CacheStore {
    root: PathBuf,
}

impl CacheStore {
    pub fn from_env() -> Result<Self, RenderError> {
        let base = match std::env::var_os("XDG_CACHE_HOME") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => {
                let home = std::env::var_os("HOME").ok_or_else(|| RenderError::CacheIo {
                    target: "$HOME".to_string(),
                    message: "neither XDG_CACHE_HOME nor HOME is set".to_string(),
                })?;
                PathBuf::from(home).join(".cache")
            }
        };
        Ok(Self {
            root: base.join("render-maps").join("v1"),
        })
    }

    pub fn with_root(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tilejson_path(&self) -> PathBuf {
        self.root
            .join("mvt")
            .join("openfreemap")
            .join("tilejson.json")
    }

    pub fn mvt_tile_path(&self, version: &str, tile: TileCoord) -> PathBuf {
        self.root
            .join("mvt")
            .join("openfreemap")
            .join(version)
            .join(tile.z.to_string())
            .join(tile.x.to_string())
            .join(format!("{}.pbf", tile.y))
    }

    pub fn osm_tile_path(&self, tile: TileCoord) -> PathBuf {
        self.root
            .join("osm-tiles")
            .join(tile.z.to_string())
            .join(tile.x.to_string())
            .join(format!("{}.png", tile.y))
    }

    pub fn font_path(&self) -> PathBuf {
        self.root.join("fonts").join(FONT_FILENAME)
    }

    pub fn overpass_transit_path(&self, bbox_key: &str) -> PathBuf {
        self.root
            .join("overpass")
            .join(format!("transit-{bbox_key}.json"))
    }

    pub fn remove_corrupt(&self, path: &Path) {
        if let Err(e) = fs::remove_file(path) {
            tracing::debug!(path = %path.display(), error = %e, "failed to remove corrupt cache entry");
        }
    }

    /// Remove stale `<version>/` subdirectories under `mvt/openfreemap/` (called only on `--refresh`).
    pub fn prune_stale_mvt_versions(&self, active_version: &str) -> Result<(), RenderError> {
        let dir = self.root.join("mvt").join("openfreemap");
        if !dir.exists() {
            return Ok(());
        }
        let entries = fs::read_dir(&dir)?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let name = entry.file_name();
                if name.to_string_lossy() != active_version {
                    if let Err(e) = fs::remove_dir_all(&p) {
                        tracing::warn!(path = %p.display(), error = %e, "failed to prune stale MVT version dir");
                    } else {
                        tracing::debug!(path = %p.display(), "pruned stale MVT version dir");
                    }
                }
            }
        }
        Ok(())
    }
}

/// RAII staged temporary file backed by `tempfile::NamedTempFile`.
pub struct StagedTempFile {
    target: PathBuf,
    temp: NamedTempFile,
}

impl StagedTempFile {
    pub fn write(target: impl Into<PathBuf>, bytes: &[u8]) -> Result<Self, RenderError> {
        let target = target.into();
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;

        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;

        Ok(Self { target, temp })
    }

    pub fn target(&self) -> &Path {
        &self.target
    }

    fn sync_temp(&self) -> Result<(), RenderError> {
        self.temp.as_file().sync_all()?;
        Ok(())
    }

    /// Atomically replace target via `rename`.
    pub fn commit_replace(self, fsync: bool) -> Result<(), RenderError> {
        if fsync {
            self.sync_temp()?;
        }
        self.temp.persist(&self.target)?;
        Ok(())
    }

    /// Atomically commit without overwriting an existing target.
    /// Falls back to existence check + `rename` if the filesystem disallows hard links.
    pub fn commit_no_clobber(self, fsync: bool) -> Result<(), RenderError> {
        if fsync {
            self.sync_temp()?;
        }
        match self.temp.persist_noclobber(&self.target) {
            Ok(_) => Ok(()),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(RenderError::OutputExists { path: self.target })
            }
            Err(e)
                if e.error.kind() == std::io::ErrorKind::Unsupported
                    || e.error.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                tracing::debug!(
                    target = %self.target.display(),
                    error = %e.error,
                    "hard_link unsupported on filesystem; falling back to existence check + rename"
                );
                if self.target.exists() {
                    return Err(RenderError::OutputExists { path: self.target });
                }
                e.file.persist(&self.target)?;
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn staged_temp_file_cleans_up_on_drop_and_respects_no_clobber() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("map.svg");

        let tmp_path = {
            let staged = StagedTempFile::write(&target, b"uncommitted").unwrap();
            let p = staged.temp.path().to_path_buf();
            assert!(p.exists());
            p
        };
        assert!(!tmp_path.exists());
        assert!(!target.exists());

        StagedTempFile::write(&target, b"v1")
            .unwrap()
            .commit_no_clobber(false)
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v1");

        let err = StagedTempFile::write(&target, b"v2")
            .unwrap()
            .commit_no_clobber(false)
            .unwrap_err();
        assert!(matches!(err, RenderError::OutputExists { .. }));
        assert_eq!(fs::read(&target).unwrap(), b"v1");

        StagedTempFile::write(&target, b"v2")
            .unwrap()
            .commit_replace(false)
            .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v2");
    }

    #[test]
    fn prunes_only_stale_mvt_versions() {
        let dir = TempDir::new().unwrap();
        let store = CacheStore::with_root(dir.path().to_path_buf());
        let old = store.mvt_tile_path("old_v", TileCoord { z: 14, x: 1, y: 2 });
        let cur = store.mvt_tile_path("new_v", TileCoord { z: 14, x: 1, y: 2 });
        StagedTempFile::write(&old, b"old")
            .unwrap()
            .commit_replace(false)
            .unwrap();
        StagedTempFile::write(&cur, b"new")
            .unwrap()
            .commit_replace(false)
            .unwrap();

        store.prune_stale_mvt_versions("new_v").unwrap();
        assert!(!old.exists());
        assert!(cur.exists());
    }
}
