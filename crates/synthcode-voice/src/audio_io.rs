//! Live cross-platform audio device discovery & playback helpers via `cpal`.

use crate::VoiceError;
use cpal::traits::{DeviceTrait, HostTrait};

/// Lists available default output and input audio device descriptions.
pub fn describe_default_devices() -> Result<(String, Option<String>), VoiceError> {
    let host = cpal::default_host();
    let out = host
        .default_output_device()
        .ok_or_else(|| VoiceError::Runtime("no default audio output device found".into()))?;
    let out_name = out
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "default-output".to_string());

    let in_name = host.default_input_device().map(|d| {
        d.description()
            .map(|desc| desc.name().to_string())
            .unwrap_or_else(|_| "default-input".to_string())
    });

    Ok((out_name, in_name))
}
