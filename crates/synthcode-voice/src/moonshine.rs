//! Local Moonshine ONNX Runtime STT adapter backed by `moonshine-rs`.
//! Default preset: `ModelArch::Base` (`moonshine-base`).

use crate::{MOONSHINE_SAMPLE_RATE, SttEngine, VoiceError};
use moonshine_rs::{ModelArch, Transcriber, TranscriberOptions};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct MoonshineSttEngine {
    transcriber: Transcriber,
}

impl MoonshineSttEngine {
    pub fn load(model_dir: &Path, preset: &str) -> Result<Self, VoiceError> {
        let arch = match preset {
            "tiny" | "moonshine-tiny" => ModelArch::Tiny,
            _ => ModelArch::Base,
        };
        let opts = TranscriberOptions::new();
        let transcriber = Transcriber::from_files(model_dir, arch, Some(&opts))
            .map_err(|e| VoiceError::Runtime(format!("Moonshine load failed: {e}")))?;
        Ok(Self { transcriber })
    }
}

impl SttEngine for MoonshineSttEngine {
    fn transcribe_pcm16k(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<String, VoiceError> {
        if cancel.load(Ordering::Acquire) {
            return Err(VoiceError::Cancelled);
        }
        let transcript = self
            .transcriber
            .transcribe(samples, MOONSHINE_SAMPLE_RATE)
            .map_err(|e| VoiceError::Runtime(format!("Moonshine transcribe failed: {e}")))?;
        Ok(transcript.text())
    }
}
