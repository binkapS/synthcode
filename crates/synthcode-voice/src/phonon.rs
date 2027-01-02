//! Native pure-Rust Phonon 31M EN TTS backend backed by `ptts` (`gradium-ai/xn-ptts`).

use crate::cache::VoicePaths;
use crate::download::resolve_voice_in_manifest;
use crate::{PcmChunk, TtsEngine, VoiceError, VoiceSpec};
use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::Synth;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct PhononNativeEngine {
    synth: Synth,
    voice_name: String,
}

/// Resolves a requested voice name to a cached local `.safetensors` file.
///
/// Resolution is authoritative (no silent fallback):
/// - If `voices_dir/voices.jsonl` is readable and contains the voice, the referenced
///   local file must exist or an actionable error is returned.
/// - If the manifest is missing/unreadable, a direct custom file
///   `voices_dir/{voice_name}.safetensors` is accepted when present.
/// - Otherwise returns an actionable error telling the user how to download the voice.
pub fn resolve_voice_file(
    paths: &VoicePaths,
    voice_name: &str,
) -> Result<(String, PathBuf), VoiceError> {
    let manifest_path = paths.voices_dir.join("voices.jsonl");
    match fs::read_to_string(&manifest_path) {
        Ok(jsonl) => {
            if let Some(entry) = resolve_voice_in_manifest(&jsonl, voice_name) {
                let local_name = Path::new(&entry.filename).file_name().ok_or_else(|| {
                    VoiceError::Runtime(format!(
                        "invalid voice filename '{}' in voices.jsonl",
                        entry.filename
                    ))
                })?;
                let voice_file = paths.voices_dir.join(local_name);
                if !voice_file.exists() {
                    return Err(VoiceError::Runtime(format!(
                        "voice '{}' is not cached at '{}'. Download it with: synthcode voice download --voice {}",
                        entry.name,
                        voice_file.display(),
                        entry.name
                    )));
                }
                return Ok((entry.name, voice_file));
            }

            Err(VoiceError::Runtime(format!(
                "voice '{}' was not found in '{}'. Download it with: synthcode voice download --voice {}",
                voice_name,
                manifest_path.display(),
                voice_name
            )))
        }
        Err(_) => {
            if let Some((name, path)) = resolve_custom_voice_file(paths, voice_name) {
                return Ok((name, path));
            }
            Err(VoiceError::Runtime(format!(
                "voice '{}' was not found (manifest '{}' is missing/unreadable and no custom '{}' exists). Download it with: synthcode voice download --voice {}",
                voice_name,
                manifest_path.display(),
                paths
                    .voices_dir
                    .join(format!("{}.safetensors", voice_name.trim()))
                    .display(),
                voice_name
            )))
        }
    }
}

fn resolve_custom_voice_file(paths: &VoicePaths, voice_name: &str) -> Option<(String, PathBuf)> {
    let name = voice_name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    let custom = paths.voices_dir.join(format!("{name}.safetensors"));
    if custom.exists() {
        Some((name.to_string(), custom))
    } else {
        None
    }
}

impl PhononNativeEngine {
    /// Loads `gradium/phonon-31m-en` from `paths.phonon_model_dir` and registers the
    /// requested voice from `paths.voices_dir`.
    ///
    /// The requested voice is resolved authoritatively; missing/uncached voices return an
    /// actionable error instead of silently falling back to an unconditioned synth.
    pub fn load(paths: &VoicePaths, voice_name: &str) -> Result<Self, VoiceError> {
        let (resolved_name, voice_file) = resolve_voice_file(paths, voice_name)?;

        let cfg_path = paths.phonon_model_dir.join("config.json");
        let weights_path = paths.phonon_model_dir.join("model.safetensors");
        let tok_path = paths.phonon_model_dir.join("tokenizer.json");

        let cfg = read_config(&cfg_path)
            .map_err(|e| VoiceError::Runtime(format!("failed to read Phonon config: {e}")))?;

        let synth = Synth::builder(cfg, weights_path, Lang::En)
            .tokenizer_file(tok_path)
            .add_voice(&resolved_name, voice_file)
            .voice(&resolved_name)
            .build()
            .map_err(|e| VoiceError::Runtime(format!("failed to build Phonon Synth: {e}")))?;
        Ok(Self {
            synth,
            voice_name: resolved_name,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.synth.sample_rate()
    }

    /// Returns the canonical loaded voice name.
    pub fn voice_name(&self) -> &str {
        &self.voice_name
    }
}

impl TtsEngine for PhononNativeEngine {
    fn synthesize_stream(
        &self,
        text: &str,
        voice: &VoiceSpec,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(PcmChunk) -> Result<(), VoiceError>,
    ) -> Result<(), VoiceError> {
        if cancel.load(Ordering::Acquire) {
            return Err(VoiceError::Cancelled);
        }
        if !voice.voice_id.is_empty() && !voice.voice_id.eq_ignore_ascii_case(&self.voice_name) {
            return Err(VoiceError::Runtime(format!(
                "requested voice '{}' does not match loaded Phonon voice '{}'",
                voice.voice_id, self.voice_name
            )));
        }
        // Rate/speed control is not exposed by ptts 0.4.2's streaming Synth API; callers
        // may validate the requested range but the engine currently ignores `voice.rate`.
        let sample_rate = self.synth.sample_rate();
        let stream = self
            .synth
            .stream(text)
            .map_err(|e| VoiceError::Runtime(format!("Phonon stream failed: {e}")))?;

        let mut seq = 0u64;
        for chunk_res in stream {
            if cancel.load(Ordering::Acquire) {
                return Err(VoiceError::Cancelled);
            }
            let pcm_f32: Vec<f32> =
                chunk_res.map_err(|e| VoiceError::Runtime(format!("Phonon chunk error: {e}")))?;
            let samples: Vec<i16> = pcm_f32
                .into_iter()
                .map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .collect();
            on_chunk(PcmChunk {
                seq,
                sample_rate,
                samples,
            })?;
            seq += 1;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::VoicePaths;
    use std::fs;

    fn temp_paths(name: &str) -> VoicePaths {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("synthcode_voice_phonon_{name}_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        VoicePaths::from_root(root)
    }

    fn write_min_model_files(paths: &VoicePaths) {
        fs::create_dir_all(&paths.phonon_model_dir).unwrap();
        fs::create_dir_all(&paths.voices_dir).unwrap();
        // Dummy files: load() reads config before voice resolution in our implementation,
        // but tests that call load() need a real config to pass that stage. We only exercise
        // resolve_voice_file() directly for deterministic unit tests.
        fs::write(paths.phonon_model_dir.join("config.json"), b"{}").unwrap();
        fs::write(paths.phonon_model_dir.join("tokenizer.json"), b"{}").unwrap();
        fs::write(paths.phonon_model_dir.join("model.safetensors"), b"dummy").unwrap();
    }

    #[test]
    fn resolve_voice_file_uses_manifest_cached_voice() {
        let paths = temp_paths("cached");
        write_min_model_files(&paths);
        fs::write(
            paths.voices_dir.join("voices.jsonl"),
            "{\"name\":\"Zoey\",\"filename\":\"en/zoey_hash.safetensors\",\"voice_id\":\"zoey-en\"}\n",
        )
        .unwrap();
        let voice_file = paths.voices_dir.join("zoey_hash.safetensors");
        fs::write(&voice_file, b"fake-voice").unwrap();

        let (name, resolved) = resolve_voice_file(&paths, "zoey").unwrap();
        assert_eq!(name, "Zoey");
        assert_eq!(resolved, voice_file);

        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn resolve_voice_file_errors_when_manifest_entry_missing_file() {
        let paths = temp_paths("missing_file");
        write_min_model_files(&paths);
        fs::write(
            paths.voices_dir.join("voices.jsonl"),
            "{\"name\":\"Zoey\",\"filename\":\"en/zoey_hash.safetensors\",\"voice_id\":\"zoey-en\"}\n",
        )
        .unwrap();

        let err = resolve_voice_file(&paths, "Zoey").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("not cached"), "{msg}");
        assert!(msg.contains("synthcode voice download --voice Zoey"), "{msg}");

        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn resolve_voice_file_errors_for_unknown_voice() {
        let paths = temp_paths("unknown");
        write_min_model_files(&paths);
        fs::write(
            paths.voices_dir.join("voices.jsonl"),
            "{\"name\":\"Zoey\",\"filename\":\"en/zoey_hash.safetensors\",\"voice_id\":\"zoey-en\"}\n",
        )
        .unwrap();

        let err = resolve_voice_file(&paths, "NoSuchVoice").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("NoSuchVoice"), "{msg}");
        assert!(msg.contains("synthcode voice download --voice NoSuchVoice"), "{msg}");

        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn resolve_voice_file_accepts_direct_custom_file_without_manifest() {
        let paths = temp_paths("custom");
        write_min_model_files(&paths);
        // no voices.jsonl
        let custom = paths.voices_dir.join("MyVoice.safetensors");
        fs::write(&custom, b"fake-voice").unwrap();

        let (name, resolved) = resolve_voice_file(&paths, "MyVoice").unwrap();
        assert_eq!(name, "MyVoice");
        assert_eq!(resolved, custom);

        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn load_errors_for_missing_cached_voice_file() {
        let paths = temp_paths("load_missing");
        write_min_model_files(&paths);
        fs::write(
            paths.voices_dir.join("voices.jsonl"),
            "{\"name\":\"Zoey\",\"filename\":\"en/zoey_hash.safetensors\",\"voice_id\":\"zoey-en\"}\n",
        )
        .unwrap();

        let err = match PhononNativeEngine::load(&paths, "zoey") {
            Ok(_) => panic!("expected missing voice error"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("not cached"), "{msg}");
        assert!(msg.contains("synthcode voice download --voice Zoey"), "{msg}");
        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn load_errors_for_unknown_voice() {
        let paths = temp_paths("load_unknown");
        write_min_model_files(&paths);
        fs::write(paths.voices_dir.join("voices.jsonl"), "").unwrap();
        let err = match PhononNativeEngine::load(&paths, "Nope") {
            Ok(_) => panic!("expected unknown voice error"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("Nope"), "{msg}");
        assert!(msg.contains("synthcode voice download --voice"), "{msg}");
        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn load_passes_voice_resolution_then_fails_on_model_config() {
        let paths = temp_paths("load_cfg");
        write_min_model_files(&paths);
        // Provide a valid cached voice so voice resolution succeeds.
        fs::write(
            paths.voices_dir.join("voices.jsonl"),
            "{\"name\":\"Zoey\",\"filename\":\"en/zoey_hash.safetensors\",\"voice_id\":\"zoey-en\"}\n",
        )
        .unwrap();
        fs::write(paths.voices_dir.join("zoey_hash.safetensors"), b"fake-voice").unwrap();

        let err = match PhononNativeEngine::load(&paths, "zoey") {
            Ok(_) => panic!("expected config/model error, not successful load"),
            Err(e) => e,
        };
        let msg = err.to_string();
        // Should fail reading/parsing phonon config, not on voice resolution.
        assert!(msg.contains("failed to read Phonon config") || msg.contains("Phonon"), "{msg}");
        assert!(!msg.contains("not cached"), "{msg}");
        let _ = fs::remove_dir_all(&paths.root);
    }
}
