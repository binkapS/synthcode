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
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(120))
        .build();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| std::io::Error::other(format!("download failed for {url}: {e}")))?;

    let total: Option<u64> = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.into_reader();
    let mut out = File::create(&tmp_path)?;
    let mut buf = [0u8; 32 * 1024];
    let mut downloaded: u64 = 0;

    let copy_res = (|| -> std::io::Result<()> {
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
        Ok(())
    })();
    drop(out);
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if let Some(sha) = expected_sha256 {
        if let Err(err) = verify_file_sha256(&tmp_path, sha) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    }

    fs::rename(&tmp_path, dest)?;
    Ok(dest.to_path_buf())
}

/// Entry in `gradium/phonon-voices/voices.jsonl`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct CatalogManifestEntry {
    pub name: String,
    pub filename: String,
    #[serde(default)]
    pub voice_id: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Parses `voices.jsonl` content and resolves a voice by case-insensitive `name` or exact `voice_id`.
pub fn resolve_voice_in_manifest(jsonl: &str, query: &str) -> Option<CatalogManifestEntry> {
    let q_lower = query.trim().to_ascii_lowercase();
    for line in jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<CatalogManifestEntry>(trimmed) else {
            continue;
        };
        if entry.name.to_ascii_lowercase() == q_lower || entry.voice_id.as_deref() == Some(query) {
            return Some(entry);
        }
    }
    None
}

/// Downloads a cataloged voice embedding (`.safetensors`) from `gradium/phonon-voices`
/// by first fetching/reading `voices.jsonl` to resolve the exact relative path.
pub fn download_phonon_voice(
    paths: &VoicePaths,
    voice_id: &str,
    offline: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf, CacheError> {
    fs::create_dir_all(&paths.voices_dir)?;
    let manifest_path = paths.voices_dir.join("voices.jsonl");
    if !manifest_path.exists() {
        let manifest_url = hf_resolve_url(PHONON_VOICES_REPO, "voices.jsonl");
        download_file(&manifest_url, &manifest_path, offline, None, on_progress)?;
    }

    let jsonl = fs::read_to_string(&manifest_path)?;
    let entry = resolve_voice_in_manifest(&jsonl, voice_id).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("voice '{voice_id}' not found in voices.jsonl"),
        )
    })?;

    // Reject path traversal inside manifest filename.
    let rel = &entry.filename;
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid voice filename '{rel}' in voices.jsonl"),
        )
        .into());
    }

    let url = hf_resolve_url(PHONON_VOICES_REPO, rel);
    let local_name = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("voice.safetensors");
    let dest = paths.voices_dir.join(local_name);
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

/// Downloads Moonshine ONNX STT model files (`base` default or `tiny`) from Hugging Face.
pub fn download_moonshine_model(
    paths: &VoicePaths,
    preset: &str,
    offline: bool,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Vec<PathBuf>, CacheError> {
    let normalized = preset.strip_prefix("moonshine-").unwrap_or(preset);
    let repo = match normalized {
        "tiny" => "onnx-community/moonshine-tiny-ONNX",
        _ => "onnx-community/moonshine-base-ONNX",
    };
    let dest_dir = paths.moonshine_preset_dir(normalized);
    fs::create_dir_all(&dest_dir)?;

    let mut downloaded = Vec::new();
    for (remote, local) in [
        ("onnx/encoder_model.onnx", "encoder_model.onnx"),
        (
            "onnx/decoder_model_merged.onnx",
            "decoder_model_merged.onnx",
        ),
        ("tokenizer.json", "tokenizer.json"),
    ] {
        let dest = dest_dir.join(local);
        if dest.exists() {
            downloaded.push(dest);
            continue;
        }
        let url = hf_resolve_url(repo, remote);
        downloaded.push(download_file(&url, &dest, offline, None, on_progress)?);
    }
    Ok(downloaded)
}
