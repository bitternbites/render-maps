//! XDG cache layout and atomic temporary file staging for tiles and fonts.
//!
//! [`CacheStore`] resolves `$XDG_CACHE_HOME/render-maps/v1` (falling back to
//! `$HOME/.cache/render-maps/v1`) and organizes OpenFreeMap MVT snapshots by
//! version, OSM raster tiles by `z/x/y`, and the verified CJK font.
//! [`StagedTempFile`] writes to a sibling temporary file and cleans up on drop
//! unless explicitly committed, preventing partial writes on failure.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::RenderError;
use crate::map::projection::TileCoord;
use crate::style::FONT_FILENAME;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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
        let entries = fs::read_dir(&dir).map_err(|e| RenderError::CacheIo {
            target: dir.display().to_string(),
            message: format!("failed to read MVT cache directory: {e}"),
        })?;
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

/// RAII staged temporary file that auto-removes itself on drop unless committed.
pub struct StagedTempFile {
    target: PathBuf,
    temp_path: PathBuf,
    committed: bool,
}

impl StagedTempFile {
    pub fn write(target: impl Into<PathBuf>, bytes: &[u8]) -> Result<Self, RenderError> {
        let target = target.into();
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| RenderError::CacheIo {
                    target: parent.display().to_string(),
                    message: format!("failed to create parent directory: {e}"),
                })?;
            }
        }
        let pid = std::process::id();
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("output");
        let temp_path = target.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"));

        let mut file = File::create(&temp_path).map_err(|e| RenderError::CacheIo {
            target: temp_path.display().to_string(),
            message: format!("failed to create temp file: {e}"),
        })?;
        file.write_all(bytes).map_err(|e| RenderError::CacheIo {
            target: temp_path.display().to_string(),
            message: format!("failed to write temp file: {e}"),
        })?;
        drop(file);

        Ok(Self {
            target,
            temp_path,
            committed: false,
        })
    }

    pub fn target(&self) -> &Path {
        &self.target
    }

    fn sync_temp(&self) -> Result<(), RenderError> {
        let file = File::open(&self.temp_path).map_err(|e| RenderError::CacheIo {
            target: self.temp_path.display().to_string(),
            message: format!("failed to open temp file for fsync: {e}"),
        })?;
        file.sync_all().map_err(|e| RenderError::CacheIo {
            target: self.temp_path.display().to_string(),
            message: format!("failed to fsync temp file: {e}"),
        })
    }

    /// Atomically replace target via `rename`.
    pub fn commit_replace(mut self, fsync: bool) -> Result<(), RenderError> {
        if fsync {
            self.sync_temp()?;
        }
        fs::rename(&self.temp_path, &self.target).map_err(|e| RenderError::CacheIo {
            target: self.target.display().to_string(),
            message: format!("failed to atomically rename into target: {e}"),
        })?;
        self.committed = true;
        Ok(())
    }

    /// Atomically commit without overwriting an existing target (`hard_link` + `unlink`).
    /// Falls back gracefully to existence check + `rename` on filesystems that disallow hard links.
    pub fn commit_no_clobber(mut self, fsync: bool) -> Result<(), RenderError> {
        if fsync {
            self.sync_temp()?;
        }
        match fs::hard_link(&self.temp_path, &self.target) {
            Ok(()) => {
                let _ = fs::remove_file(&self.temp_path);
                self.committed = true;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(RenderError::OutputExists {
                    path: self.target.clone(),
                })
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::Unsupported
                    || e.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                tracing::debug!(
                    target = %self.target.display(),
                    error = %e,
                    "hard_link unsupported on filesystem; falling back to existence check + rename"
                );
                if self.target.exists() {
                    return Err(RenderError::OutputExists {
                        path: self.target.clone(),
                    });
                }
                fs::rename(&self.temp_path, &self.target).map_err(|re| RenderError::CacheIo {
                    target: self.target.display().to_string(),
                    message: format!("failed to rename into target: {re}"),
                })?;
                self.committed = true;
                Ok(())
            }
            Err(e) => Err(RenderError::CacheIo {
                target: self.target.display().to_string(),
                message: format!("failed to commit output file: {e}"),
            }),
        }
    }
}

impl Drop for StagedTempFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.temp_path);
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
            let p = staged.temp_path.clone();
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
