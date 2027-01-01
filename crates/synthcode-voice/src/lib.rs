//! Local voice I/O for synthcode (Apache-2.0):
//! - TTS: `gradium/phonon-31m-en` via `ptts` (`gradium-ai/xn-ptts`) + `gradium/phonon-voices` catalog (default: `Zoey`).
//! - STT: Moonshine ONNX (`moonshine-base` default).

pub mod audio;
#[cfg(feature = "cpal")]
pub mod audio_io;
pub mod cache;
pub mod catalog;
pub mod download;
pub mod filter;
pub mod llamacpp;
#[cfg(feature = "moonshine-rs")]
pub mod moonshine;
#[cfg(feature = "phonon-native")]
pub mod phonon;
pub mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use thiserror::Error;

pub const PHONON_SAMPLE_RATE: u32 = 24_000;
pub const MOONSHINE_SAMPLE_RATE: u32 = 16_000;

#[derive(Debug, Error)]
pub enum VoiceError {
    #[error("voice engine not available (enable Cargo feature '{0}')")]
    FeatureDisabled(&'static str),
    #[error("synthesis cancelled")]
    Cancelled,
    #[error("cache error: {0}")]
    Cache(#[from] cache::CacheError),
    #[error("voice error: {0}")]
    Runtime(String),
}

#[derive(Debug, Clone)]
pub struct VoiceSpec {
    pub voice_id: String,
    pub rate: f32,
}

impl Default for VoiceSpec {
    fn default() -> Self {
        Self {
            voice_id: catalog::DEFAULT_VOICE_ID.to_string(),
            rate: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PcmChunk {
    pub seq: u64,
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

/// Pluggable Text-to-Speech backend trait.
pub trait TtsEngine: Send + Sync {
    fn synthesize_stream(
        &self,
        text: &str,
        voice: &VoiceSpec,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(PcmChunk) -> Result<(), VoiceError>,
    ) -> Result<(), VoiceError>;
}

/// Pluggable Speech-to-Text backend trait (Moonshine ONNX implementation in `voice-stt`).
pub trait SttEngine: Send + Sync {
    fn transcribe_pcm16k(&self, samples: &[f32], cancel: &AtomicBool)
    -> Result<String, VoiceError>;
}

/// Coordinates instant barge-in cancellation across TTS playback and STT listening.
#[derive(Debug, Clone, Default)]
pub struct BargeInController {
    cancel_flag: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl BargeInController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_utterance(&self) -> (u64, Arc<AtomicBool>) {
        self.cancel_flag.store(false, Ordering::Release);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        (generation, Arc::clone(&self.cancel_flag))
    }

    /// Cancels active TTS immediately (e.g., on Esc, Ctrl-C, or new Moonshine speech input).
    pub fn interrupt(&self) {
        self.cancel_flag.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire)
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audio::{EnergyVad, resample_mono_f32, rms_amplitude, write_wav_pcm16};
    use cache::{ensure_network_allowed, sha256_hex};
    use catalog::{DEFAULT_VOICE_ID, VoiceGroup, builtin_voices, filter_catalog};
    use filter::{SentenceChunker, normalize_for_speech};
    use synthcode_config::VoiceVerbosity;

    #[test]
    fn catalog_contains_default_zoey_and_all_groups() {
        let voices = builtin_voices();
        assert!(voices.iter().any(|v| v.id == DEFAULT_VOICE_ID));
        assert!(!filter_catalog(&voices, Some(VoiceGroup::Us), None).is_empty());
        assert!(!filter_catalog(&voices, Some(VoiceGroup::Uk), None).is_empty());
        assert!(!filter_catalog(&voices, Some(VoiceGroup::Character), None).is_empty());
        assert_eq!(filter_catalog(&voices, None, Some("maeve")).len(), 1);
    }

    #[test]
    fn speech_filter_collapses_code_and_paths() {
        let raw = "Updated `/home/anubis/Projects/Cargo/synthcode/src/main.rs`:\n```rust\nfn main() {}\nline 2\n```\nDone with a3f92c1b4d5e6f70.";
        let spoken = normalize_for_speech(raw, VoiceVerbosity::Summary);
        assert!(spoken.contains("main.rs"));
        assert!(spoken.contains("Updated a rust snippet of 2 lines."));
        assert!(spoken.contains("hash a3f9"));
        assert!(!spoken.contains("fn main()"));

        let alerts = normalize_for_speech(
            "```rust\nlet secret = 1;\n```\nSee [docs](https://example.com) now.",
            VoiceVerbosity::Alerts,
        );
        assert_eq!(alerts, "See docs now.");
    }

    #[test]
    fn sentence_chunker_flushes_early() {
        let mut c = SentenceChunker::default();
        let out = c.push("Here is a quick status update. Next sentence follows. Trailing");
        assert_eq!(
            out,
            vec!["Here is a quick status update.", "Next sentence follows."]
        );
        assert_eq!(c.flush().as_deref(), Some("Trailing"));
    }

    #[test]
    fn offline_guard_and_sha256() {
        assert!(ensure_network_allowed(true, "phonon").is_err());
        assert!(ensure_network_allowed(false, "phonon").is_ok());
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn audio_resample_vad_and_wav() {
        let src = vec![0.0_f32; 4800];
        let resampled = resample_mono_f32(&src, 48_000, 16_000);
        assert_eq!(resampled.len(), 1600);

        let mut vad = EnergyVad::new(0.1, 2);
        assert!(!vad.feed(&[0.01; 16]));
        assert!(vad.feed(&[0.5; 16]));
        assert!(vad.feed(&[0.01; 16])); // hangover 1
        assert!(!vad.feed(&[0.01; 16])); // hangs over & drops
        assert!(rms_amplitude(&[0.5, -0.5]) > 0.4);

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let wav = std::env::temp_dir().join(format!(
            "synthcode_voice_test_{}_{nanos}.wav",
            std::process::id()
        ));
        write_wav_pcm16(&wav, PHONON_SAMPLE_RATE, &[0, 1000, -1000]).unwrap();
        let meta = std::fs::metadata(&wav).unwrap();
        assert_eq!(meta.len(), 44 + 6);
        let _ = std::fs::remove_file(&wav);
    }

    #[test]
    fn barge_in_cancels_active_utterance() {
        let ctrl = BargeInController::new();
        let (g1, flag) = ctrl.begin_utterance();
        assert!(!flag.load(Ordering::Acquire));
        ctrl.interrupt();
        assert!(ctrl.is_cancelled());
        assert!(ctrl.current_generation() > g1);
    }

    #[test]
    fn hf_url_and_tts_worker_streaming() {
        struct MockTts;
        impl TtsEngine for MockTts {
            fn synthesize_stream(
                &self,
                _text: &str,
                _voice: &VoiceSpec,
                cancel: &AtomicBool,
                on_chunk: &mut dyn FnMut(PcmChunk) -> Result<(), VoiceError>,
            ) -> Result<(), VoiceError> {
                if cancel.load(Ordering::Acquire) {
                    return Err(VoiceError::Cancelled);
                }
                on_chunk(PcmChunk {
                    seq: 0,
                    sample_rate: PHONON_SAMPLE_RATE,
                    samples: vec![120, -120],
                })
            }
        }

        let url = download::hf_resolve_url("gradium/phonon-voices", "voices.jsonl");
        assert_eq!(
            url,
            "https://huggingface.co/gradium/phonon-voices/resolve/main/voices.jsonl"
        );
        let manifest = r#"{"name":"Zoey","filename":"en/zoey.safetensors","voice_id":"zoey-en"}"#;
        let found = download::resolve_voice_in_manifest(manifest, "zoey").unwrap();
        assert_eq!(found.filename, "en/zoey.safetensors");

        let w = worker::TtsWorker::spawn(Box::new(MockTts), BargeInController::new());
        w.speak("build ok", VoiceSpec::default());
        assert!(matches!(
            w.events.recv().unwrap(),
            worker::WorkerEvent::Started { .. }
        ));
        assert!(matches!(
            w.events.recv().unwrap(),
            worker::WorkerEvent::Chunk { .. }
        ));
        assert!(matches!(
            w.events.recv().unwrap(),
            worker::WorkerEvent::Finished { .. }
        ));
        w.shutdown();
    }
}
