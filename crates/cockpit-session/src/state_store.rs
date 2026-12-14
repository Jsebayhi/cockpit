//! Atomic XDG state persistence for `CockpitState`.
//!
//! Writes strictly via same-directory temp file -> `fsync` -> atomic `rename(2)` so
//! `cockpitd` crashes or hot-redeploys never leave half-written or truncated state.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use cockpit_core::CockpitState;
use thiserror::Error;
use uuid::Uuid;

/// Errors returned while loading or persisting `CockpitState`.
#[derive(Debug, Error)]
pub enum StateStoreError {
    #[error("unable to resolve XDG state directory (neither XDG_STATE_HOME nor HOME is set)")]
    MissingXdgStateHome,

    #[error("state store I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("state store JSON error at '{path}': {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Atomic JSON persistence store for `CockpitState`.
#[derive(Debug, Clone)]
pub struct AtomicStateStore {
    path: PathBuf,
}

impl AtomicStateStore {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Resolves `$XDG_STATE_HOME/cockpit/state.json` (fallback `$HOME/.local/state/cockpit/state.json`).
    pub fn from_xdg_state_home() -> Result<Self, StateStoreError> {
        let base = if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
            PathBuf::from(xdg)
        } else if let Some(home) = std::env::var_os("HOME") {
            PathBuf::from(home).join(".local").join("state")
        } else {
            return Err(StateStoreError::MissingXdgStateHome);
        };
        Ok(Self::new(base.join("cockpit").join("state.json")))
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads persisted state, returning a clean empty `CockpitState` if the file does not exist.
    /// Never silently overwrites corrupt JSON.
    pub fn load(&self) -> Result<CockpitState, StateStoreError> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(CockpitState::new());
            }
            Err(source) => {
                return Err(StateStoreError::Io {
                    path: self.path.clone(),
                    source,
                });
            }
        };
        serde_json::from_slice(&bytes).map_err(|source| StateStoreError::Json {
            path: self.path.clone(),
            source,
        })
    }

    /// Atomically persists `state` via same-directory temp file -> `fsync` -> `rename(2)`.
    pub fn save(&self, state: &CockpitState) -> Result<(), StateStoreError> {
        let parent = self
            .path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);

        fs::create_dir_all(&parent).map_err(|source| StateStoreError::Io {
            path: parent.clone(),
            source,
        })?;

        let serialized =
            serde_json::to_vec_pretty(state).map_err(|source| StateStoreError::Json {
                path: self.path.clone(),
                source,
            })?;

        let tmp_path = parent.join(format!(".cockpit-state-{}.tmp", Uuid::new_v4().simple()));
        let write_result = (|| -> Result<(), std::io::Error> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&serialized)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(source) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(StateStoreError::Io {
                path: tmp_path,
                source,
            });
        }

        if let Err(source) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(StateStoreError::Io {
                path: self.path.clone(),
                source,
            });
        }

        Ok(())
    }
}
