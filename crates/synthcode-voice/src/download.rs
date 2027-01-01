//! Explicit Hugging Face downloader with offline guard, atomic writes, and optional SHA-256 check.

use crate::cache::{CacheError, VoicePaths, ensure_network_allowed, verify_file_sha256};
use crate::catalog::{PHONON_MODEL_REPO, PHONON_VOICES_REPO};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Builds a direct Hugging Face `resolve/main` URL for a repository file.
pub fn hf_resolve_url(repo: &str, filename: &str) -> String {
    format!("https://huggingface.co/{repo}/resolve/main/{filename}")
}

/// Downloads a URL atomically to `dest` with optional progress callback and SHA-256 verification.
pub fn download_file(
    url: &str,
    dest: &Path,
    offline: bool,
    expected_sha256: Option<&str>,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf, CacheError> {
    ensure_network_allowed(offline, url)?;

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = dest.with_extension("download.tmp");
    let resp = ureq::get(url)
        .call()
        .map_err(|e| std::io::Error::other(format!("download failed for {url}: {e}")))?;

    let total: Option<u64> = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.into_reader();
    let mut out = File::create(&tmp_path)?;
    let mut buf = [0u8; 32 * 1024];
    let mut downloaded: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        downloaded += n as u64;
        on_progress(downloaded, total);
    }
    out.sync_all()?;
    drop(out);

    if let Some(sha) = expected_sha256 {
        if let Err(err) = verify_file_sha256(&tmp_path, sha) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }

    fs::rename(&tmp_path, dest)?;
    Ok(dest.to_path_buf())
}

/// Downloads a cataloged voice embedding (`.safetensors`) from `gradium/phonon-voices`.
pub fn download_phonon_voice(
    paths: &VoicePaths,
    voice_id: &str,
    offline: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf, CacheError> {
    let filename = format!("{voice_id}.safetensors");
    let url = hf_resolve_url(PHONON_VOICES_REPO, &filename);
    let dest = paths.voices_dir.join(filename);
    download_file(&url, &dest, offline, None, on_progress)
}

/// Downloads the core `gradium/phonon-31m-en` files (`config.json`, `tokenizer.json`, `model.safetensors`).
pub fn download_phonon_model(
    paths: &VoicePaths,
    offline: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<PathBuf>, CacheError> {
    let mut downloaded = Vec::new();
    for fname in ["config.json", "tokenizer.json", "model.safetensors"] {
        let url = hf_resolve_url(PHONON_MODEL_REPO, fname);
        let dest = paths.phonon_model_dir.join(fname);
        if dest.exists() {
            downloaded.push(dest);
            continue;
        }
        downloaded.push(download_file(&url, &dest, offline, None, on_progress)?);
    }
    Ok(downloaded)
}
