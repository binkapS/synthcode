//! Live cross-platform audio device discovery, speaker playback, and mic capture via `cpal`.

use crate::VoiceError;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

/// Plays mono `i16` PCM samples through the default output device, respecting `cancel`.
pub fn play_pcm_i16(
    samples: &[i16],
    sample_rate: u32,
    cancel: &AtomicBool,
) -> Result<(), VoiceError> {
    if samples.is_empty() || cancel.load(Ordering::Acquire) {
        return Ok(());
    }

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| VoiceError::Runtime("no default audio output device found".into()))?;
    let config = cpal::StreamConfig {
        channels: 1,
        sample_rate,
        buffer_size: cpal::BufferSize::Default,
    };

    let buf = Arc::new(Mutex::new(samples.to_vec()));
    let pos = Arc::new(Mutex::new(0usize));
    let buf_c = Arc::clone(&buf);
    let pos_c = Arc::clone(&pos);

    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [f32], _| {
                let b = buf_c.lock().expect("audio playback buf");
                let mut p = pos_c.lock().expect("audio playback pos");
                for out in data.iter_mut() {
                    if *p < b.len() {
                        *out = b[*p] as f32 / i16::MAX as f32;
                        *p += 1;
                    } else {
                        *out = 0.0;
                    }
                }
            },
            |err| eprintln!("audio output error: {err}"),
            None,
        )
        .map_err(|e| VoiceError::Runtime(format!("failed to build output stream: {e}")))?;

    stream
        .play()
        .map_err(|e| VoiceError::Runtime(format!("failed to start output stream: {e}")))?;

    let total = samples.len();
    while !cancel.load(Ordering::Acquire) {
        let cur = *pos.lock().expect("audio playback pos");
        if cur >= total {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Records mono `f32` audio from the default input device up to `max_duration` (or until `cancel`).
/// Returns `(samples_mono_f32, hardware_sample_rate)`.
pub fn record_mono_f32(
    max_duration: Duration,
    cancel: &AtomicBool,
) -> Result<(Vec<f32>, u32), VoiceError> {
    if cancel.load(Ordering::Acquire) {
        return Ok((Vec::new(), 0));
    }

    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| VoiceError::Runtime("no default audio input device found".into()))?;
    let supported = device
        .default_input_config()
        .map_err(|e| VoiceError::Runtime(format!("failed to query input config: {e}")))?;
    let sample_rate = supported.sample_rate();
    let channels = supported.channels() as usize;
    let config: cpal::StreamConfig = supported.into();

    let captured = Arc::new(Mutex::new(Vec::<f32>::new()));
    let cap_c = Arc::clone(&captured);

    let stream = device
        .build_input_stream(
            config,
            move |data: &[f32], _| {
                let mut out = cap_c.lock().expect("mic capture buf");
                for frame in data.chunks(channels.max(1)) {
                    let mono: f32 = frame.iter().copied().sum::<f32>() / frame.len().max(1) as f32;
                    out.push(mono);
                }
            },
            |err| eprintln!("audio input error: {err}"),
            None,
        )
        .map_err(|e| VoiceError::Runtime(format!("failed to build input stream: {e}")))?;

    stream
        .play()
        .map_err(|e| VoiceError::Runtime(format!("failed to start input stream: {e}")))?;

    let started = Instant::now();
    while started.elapsed() < max_duration && !cancel.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(25));
    }
    drop(stream);

    let samples = captured.lock().expect("mic capture buf").clone();
    Ok((samples, sample_rate))
}
