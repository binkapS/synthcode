//! Pure-Rust audio helpers: WAV PCM16 writer, 16 kHz resampler (for Moonshine STT),
//! lightweight energy-based VAD, and RMS amplitude meter for UI waveforms.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// Writes mono 16-bit PCM samples to a standard RIFF WAV file without external deps.
pub fn write_wav_pcm16(path: &Path, sample_rate: u32, samples: &[i16]) -> io::Result<()> {
    let data_bytes = (samples.len() * 2) as u32;
    let file_size_minus_8 = 36 + data_bytes;
    let byte_rate = sample_rate * 2;

    let mut f = File::create(path)?;
    f.write_all(b"RIFF")?;
    f.write_all(&file_size_minus_8.to_le_bytes())?;
    f.write_all(b"WAVE")?;
    f.write_all(b"fmt ")?;
    f.write_all(&16u32.to_le_bytes())?; // PCM chunk size
    f.write_all(&1u16.to_le_bytes())?; // PCM format
    f.write_all(&1u16.to_le_bytes())?; // mono
    f.write_all(&sample_rate.to_le_bytes())?;
    f.write_all(&byte_rate.to_le_bytes())?;
    f.write_all(&2u16.to_le_bytes())?; // block align
    f.write_all(&16u16.to_le_bytes())?; // bits per sample
    f.write_all(b"data")?;
    f.write_all(&data_bytes.to_le_bytes())?;
    for s in samples {
        f.write_all(&s.to_le_bytes())?;
    }
    Ok(())
}

/// Linear mono resampler (e.g., 48 kHz mic capture -> 16 kHz Moonshine input).
pub fn resample_mono_f32(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return input.to_vec();
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((input.len() as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = input[idx.min(input.len() - 1)];
        let b = input[(idx + 1).min(input.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Computes normalized RMS amplitude in `[0.0, 1.0]` for live GUI/TUI waveform bars.
pub fn rms_amplitude(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt().clamp(0.0, 1.0)
}

/// Lightweight zero-dependency energy-based Voice Activity Detector (for optional hands-free STT).
#[derive(Debug, Clone)]
pub struct EnergyVad {
    pub threshold: f32,
    pub hangover_frames: usize,
    active: bool,
    silent_frames: usize,
}

impl EnergyVad {
    pub fn new(threshold: f32, hangover_frames: usize) -> Self {
        Self {
            threshold,
            hangover_frames,
            active: false,
            silent_frames: 0,
        }
    }

    /// Returns `true` while speech is considered active.
    pub fn feed(&mut self, frame: &[f32]) -> bool {
        let energy = rms_amplitude(frame);
        if energy >= self.threshold {
            self.active = true;
            self.silent_frames = 0;
        } else if self.active {
            self.silent_frames += 1;
            if self.silent_frames >= self.hangover_frames {
                self.active = false;
                self.silent_frames = 0;
            }
        }
        self.active
    }
}
