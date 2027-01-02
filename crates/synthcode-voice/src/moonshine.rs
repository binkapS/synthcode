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
        let normalized = preset.strip_prefix("moonshine-").unwrap_or(preset);
        let arch = match normalized {
            "tiny" => ModelArch::Tiny,
            _ => ModelArch::Base,
        };

        let required = [
            "encoder_model.onnx",
            "decoder_model_merged.onnx",
            "tokenizer.json",
        ];
        let missing: Vec<&str> = required
            .into_iter()
            .filter(|name| !model_dir.join(name).exists())
            .collect();
        if !missing.is_empty() {
            let preset_hint = match normalized {
                "tiny" => "tiny",
                _ => "base",
            };
            return Err(VoiceError::Runtime(format!(
                "Moonshine STT model is missing required file(s) in '{}': {}. Download it with: synthcode voice download-stt --preset {}",
                model_dir.display(),
                missing.join(", "),
                preset_hint
            )));
        }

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "synthcode_voice_moonshine_{name}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_reports_missing_files_with_download_hint() {
        let dir = temp_dir("missing");
        let err = match MoonshineSttEngine::load(&dir, "base") {
            Ok(_) => panic!("expected missing model error"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("encoder_model.onnx"), "{msg}");
        assert!(msg.contains("decoder_model_merged.onnx"), "{msg}");
        assert!(msg.contains("tokenizer.json"), "{msg}");
        assert!(msg.contains("synthcode voice download-stt --preset base"), "{msg}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_reports_tiny_preset_hint() {
        let dir = temp_dir("tiny_missing");
        let err = match MoonshineSttEngine::load(&dir, "moonshine-tiny") {
            Ok(_) => panic!("expected missing model error"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("synthcode voice download-stt --preset tiny"), "{msg}");
        let _ = fs::remove_dir_all(&dir);
    }
}
