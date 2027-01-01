//! Local model & voice embedding cache paths, SHA-256 verification, and offline guard.

use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("offline mode is enabled; refusing network download for '{0}'")]
    OfflineBlocked(String),
    #[error("checksum mismatch for '{path}': expected {expected}, got {actual}")]
    ChecksumMismatch {
        path: String,
        expected: String,
        actual: String,
    },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct VoicePaths {
    pub root: PathBuf,
    pub phonon_model_dir: PathBuf,
    pub voices_dir: PathBuf,
    pub moonshine_dir: PathBuf,
}

impl VoicePaths {
    pub fn default_locations() -> Self {
        let base = if let Ok(custom) = env::var("SYNTHCODE_MODEL_DIR")
            && !custom.trim().is_empty()
        {
            PathBuf::from(custom)
        } else if let Ok(xdg) = env::var("XDG_CACHE_HOME")
            && !xdg.trim().is_empty()
        {
            PathBuf::from(xdg).join("synthcode")
        } else {
            let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".cache/synthcode")
        };

        Self::from_root(base)
    }

    pub fn from_root(root: PathBuf) -> Self {
        Self {
            phonon_model_dir: root.join("models/phonon-31m-en"),
            voices_dir: root.join("voices"),
            moonshine_dir: root.join("models/moonshine"),
            root,
        }
    }

    pub fn moonshine_preset_dir(&self, preset: &str) -> PathBuf {
        let normalized = preset.strip_prefix("moonshine-").unwrap_or(preset);
        self.moonshine_dir.join(normalized)
    }

    pub fn ensure_dirs(&self) -> Result<(), CacheError> {
        fs::create_dir_all(&self.phonon_model_dir)?;
        fs::create_dir_all(&self.voices_dir)?;
        fs::create_dir_all(&self.moonshine_dir)?;
        Ok(())
    }
}

pub fn ensure_network_allowed(offline: bool, resource: &str) -> Result<(), CacheError> {
    if offline {
        return Err(CacheError::OfflineBlocked(resource.to_string()));
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<(), CacheError> {
    let bytes = fs::read(path)?;
    let actual = sha256_hex(&bytes);
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(CacheError::ChecksumMismatch {
            path: path.display().to_string(),
            expected,
            actual,
        });
    }
    Ok(())
}
