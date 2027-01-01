//! Native pure-Rust Phonon 31M EN TTS backend backed by `ptts` (`gradium-ai/xn-ptts`).

use crate::cache::VoicePaths;
use crate::download::resolve_voice_in_manifest;
use crate::{PcmChunk, TtsEngine, VoiceError, VoiceSpec};
use ptts::checkpoint::read_config;
use ptts::preprocess::Lang;
use ptts::synth::Synth;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct PhononNativeEngine {
    synth: Synth,
}

impl PhononNativeEngine {
    /// Loads `gradium/phonon-31m-en` from `paths.phonon_model_dir` and registers the
    /// requested catalog voice (e.g., `Zoey`) from `paths.voices_dir` when cached.
    pub fn load(paths: &VoicePaths, voice_name: &str) -> Result<Self, VoiceError> {
        let cfg_path = paths.phonon_model_dir.join("config.json");
        let weights_path = paths.phonon_model_dir.join("model.safetensors");
        let tok_path = paths.phonon_model_dir.join("tokenizer.json");

        let cfg = read_config(&cfg_path)
            .map_err(|e| VoiceError::Runtime(format!("failed to read Phonon config: {e}")))?;

        let mut builder = Synth::builder(cfg, weights_path, Lang::En).tokenizer_file(tok_path);

        // If voices.jsonl is present and resolves this voice to a cached file, register it.
        let manifest_path = paths.voices_dir.join("voices.jsonl");
        if let Ok(jsonl) = fs::read_to_string(&manifest_path)
            && let Some(entry) = resolve_voice_in_manifest(&jsonl, voice_name)
            && let Some(local_name) = Path::new(&entry.filename).file_name()
        {
            let voice_file = paths.voices_dir.join(local_name);
            if voice_file.exists() {
                builder = builder
                    .add_voice(&entry.name, voice_file)
                    .voice(&entry.name);
            }
        }

        let synth = builder
            .build()
            .map_err(|e| VoiceError::Runtime(format!("failed to build Phonon Synth: {e}")))?;
        Ok(Self { synth })
    }

    pub fn sample_rate(&self) -> u32 {
        self.synth.sample_rate()
    }
}

impl TtsEngine for PhononNativeEngine {
    fn synthesize_stream(
        &self,
        text: &str,
        _voice: &VoiceSpec,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(PcmChunk) -> Result<(), VoiceError>,
    ) -> Result<(), VoiceError> {
        if cancel.load(Ordering::Acquire) {
            return Err(VoiceError::Cancelled);
        }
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
