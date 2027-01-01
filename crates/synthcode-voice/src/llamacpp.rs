//! Optional `llama-tts` GGUF sidecar backend for `gradium/phonon-31m-en-llamacpp`.

use crate::{PcmChunk, PHONON_SAMPLE_RATE, TtsEngine, VoiceError, VoiceSpec};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct LlamaTtsSidecar {
    pub binary: String,
    pub model_gguf: PathBuf,
    pub mmproj_gguf: PathBuf,
}

impl LlamaTtsSidecar {
    pub fn new(model_gguf: PathBuf, mmproj_gguf: PathBuf) -> Self {
        Self {
            binary: "llama-tts".to_string(),
            model_gguf,
            mmproj_gguf,
        }
    }
}

impl TtsEngine for LlamaTtsSidecar {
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
        let out_wav = std::env::temp_dir().join(format!(
            "synthcode_phonon_{}.wav",
            std::process::id()
        ));
        let status = Command::new(&self.binary)
            .arg("-m")
            .arg(&self.model_gguf)
            .arg("-mm")
            .arg(&self.mmproj_gguf)
            .arg("-p")
            .arg(text)
            .arg("-o")
            .arg(&out_wav)
            .status()
            .map_err(|e| VoiceError::Runtime(format!("failed to invoke {}: {e}", self.binary)))?;

        if !status.success() {
            let _ = std::fs::remove_file(&out_wav);
            return Err(VoiceError::Runtime(format!(
                "{} exited with status {status}",
                self.binary
            )));
        }
        let bytes = std::fs::read(&out_wav).map_err(|e| VoiceError::Runtime(e.to_string()))?;
        let _ = std::fs::remove_file(&out_wav);

        // Skip standard 44-byte RIFF header if present and emit PCM i16 samples.
        let pcm_bytes = if bytes.len() > 44 && &bytes[0..4] == b"RIFF" {
            &bytes[44..]
        } else {
            &bytes[..]
        };
        let samples: Vec<i16> = pcm_bytes
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();

        if cancel.load(Ordering::Acquire) {
            return Err(VoiceError::Cancelled);
        }
        on_chunk(PcmChunk {
            seq: 0,
            sample_rate: PHONON_SAMPLE_RATE,
            samples,
        })
    }
}
