use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use synthcode_channels::{
    HarnessCommand, HarnessEvent, Mode, SessionEntryPayload, SttStatus, VoiceStatus,
};
use synthcode_config::{Config, PermissionMode};
use synthcode_core::Harness;
use synthcode_voice::cache::VoicePaths;
use synthcode_voice::{catalog, download, filter::normalize_for_speech};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // variants are constructed depending on enabled frontend features
pub enum VoiceRuntimeMode {
    LocalPlayback,
    WebUiStream,
}

#[derive(Clone)]
pub struct EventEmitter(Arc<dyn Fn(HarnessEvent) + Send + Sync>);

impl EventEmitter {
    #[cfg(any(test, feature = "tui", feature = "gui"))]
    pub fn from_sender(tx: std::sync::mpsc::Sender<HarnessEvent>) -> Self {
        Self(Arc::new(move |e| {
            let _ = tx.send(e);
        }))
    }

    #[cfg(feature = "webui")]
    pub fn from_hub(hub: synthcode_webui::EventHub) -> Self {
        Self(Arc::new(move |e| hub.push_event(e)))
    }

    pub fn emit(&self, evt: HarnessEvent) {
        (self.0)(evt)
    }
}

type TtsLoader = Arc<
    dyn Fn(&VoicePaths, &str) -> Result<Arc<dyn synthcode_voice::TtsEngine>, synthcode_voice::VoiceError>
        + Send
        + Sync,
>;
type PlaybackFn =
    Arc<dyn Fn(&[i16], u32, &AtomicBool) -> Result<(), synthcode_voice::VoiceError> + Send + Sync>;
type RecordFn = Arc<
    dyn Fn(std::time::Duration, &AtomicBool) -> Result<(Vec<f32>, u32), synthcode_voice::VoiceError>
        + Send
        + Sync,
>;
type SttLoader = Arc<
    dyn Fn(&Path, &str) -> Result<Arc<dyn synthcode_voice::SttEngine>, synthcode_voice::VoiceError>
        + Send
        + Sync,
>;
type DownloadModelFn = Arc<
    dyn Fn(&VoicePaths, bool, &mut dyn FnMut(u64, Option<u64>)) -> Result<Vec<PathBuf>, synthcode_voice::cache::CacheError>
        + Send
        + Sync,
>;
type DownloadVoiceFn = Arc<
    dyn Fn(&VoicePaths, &str, bool, &mut dyn FnMut(u64, Option<u64>)) -> Result<PathBuf, synthcode_voice::cache::CacheError>
        + Send
        + Sync,
>;

pub struct VoiceRuntime {
    mode: VoiceRuntimeMode,
    paths: VoicePaths,
    offline: bool,
    verbosity: synthcode_config::VoiceVerbosity,
    stt_model: String,
    event_tx: EventEmitter,

    enabled: bool,
    muted: bool,
    rate: f32,
    selected_voice: String,

    speak_cancel: Arc<AtomicBool>,
    speak_generation: u64,
    tts_engine: Option<Arc<dyn synthcode_voice::TtsEngine>>,
    tts_engine_voice: Option<String>,

    listen_cancel: Arc<AtomicBool>,
    listening: Arc<AtomicBool>,
    stt_engine: Option<Arc<dyn synthcode_voice::SttEngine>>,
    stt_engine_key: Option<String>,

    download_inflight: Arc<Mutex<Option<String>>>,

    // injectable backends (real by default, fakes in tests)
    tts_loader: Option<TtsLoader>,
    playback: Option<PlaybackFn>,
    record: Option<RecordFn>,
    stt_loader: Option<SttLoader>,
    download_model: DownloadModelFn,
    download_voice: DownloadVoiceFn,
}

impl VoiceRuntime {
    pub fn new(
        mode: VoiceRuntimeMode,
        cfg: &Config,
        paths: VoicePaths,
        event_tx: EventEmitter,
    ) -> Self {
        Self {
            mode,
            paths,
            offline: cfg.voice.offline,
            verbosity: cfg.voice.verbosity,
            stt_model: cfg.voice.stt_model.clone(),
            event_tx,
            enabled: true,
            muted: false,
            rate: 1.0,
            selected_voice: cfg.voice.default_voice.clone(),
            speak_cancel: Arc::new(AtomicBool::new(false)),
            speak_generation: 0,
            tts_engine: None,
            tts_engine_voice: None,
            listen_cancel: Arc::new(AtomicBool::new(false)),
            listening: Arc::new(AtomicBool::new(false)),
            stt_engine: None,
            stt_engine_key: None,
            download_inflight: Arc::new(Mutex::new(None)),
            tts_loader: default_tts_loader(),
            playback: default_playback(),
            record: default_record(),
            stt_loader: default_stt_loader(),
            download_model: Arc::new(|paths, offline, cb| download::download_phonon_model(paths, offline, cb)),
            download_voice: Arc::new(|paths, voice, offline, cb| {
                download::download_phonon_voice(paths, voice, offline, cb)
            }),
        }
    }

    #[cfg(test)]
    pub fn new_for_test(
        mode: VoiceRuntimeMode,
        cfg: &Config,
        paths: VoicePaths,
        event_tx: EventEmitter,
    ) -> Self {
        let mut rt = Self::new(mode, cfg, paths, event_tx);
        rt.tts_loader = None;
        rt.playback = None;
        rt.record = None;
        rt.stt_loader = None;
        rt
    }

    #[cfg(test)]
    pub fn set_tts_loader(&mut self, f: TtsLoader) {
        self.tts_loader = Some(f);
    }
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn set_playback(&mut self, f: PlaybackFn) {
        self.playback = Some(f);
    }
    #[cfg(test)]
    pub fn set_record(&mut self, f: RecordFn) {
        self.record = Some(f);
    }
    #[cfg(test)]
    pub fn set_stt_loader(&mut self, f: SttLoader) {
        self.stt_loader = Some(f);
    }
    #[cfg(test)]
    pub fn set_download_fns(&mut self, model: DownloadModelFn, voice: DownloadVoiceFn) {
        self.download_model = model;
        self.download_voice = voice;
    }

    pub fn handle(&mut self, cmd: &HarnessCommand, harness: &mut Harness) -> bool {
        match cmd {
            HarnessCommand::SetMode { mode } => {
                harness.mode = mode_to_permission(*mode);
                self.event_tx.emit(HarnessEvent::ModeChanged { mode: *mode });
                true
            }
            HarnessCommand::SetProvider {
                provider_id,
                model,
                api_key,
            } => {
                let key = api_key.as_deref().filter(|v| !v.trim().is_empty());
                if let Err(e) = harness.set_provider(provider_id, model.as_deref(), key) {
                    self.event_tx.emit(HarnessEvent::Error {
                        code: "provider_err".to_string(),
                        message: e.to_string(),
                        recoverable: true,
                    });
                }
                let (pid, pmodel) = harness.provider_info();
                let has_key = key.is_some();
                self.event_tx.emit(HarnessEvent::ProviderChanged {
                    provider_id: pid.to_string(),
                    model: pmodel.to_string(),
                    has_api_key: if has_key { Some(true) } else { None },
                });
                true
            }
            HarnessCommand::NewSession => {
                harness.reset_session();
                self.event_tx.emit(HarnessEvent::SessionLoaded {
                    session_id: harness.session_id.clone(),
                    entries: Vec::new(),
                });
                true
            }
            HarnessCommand::LoadSession { session_id } => {
                match harness.load_session(session_id) {
                    Ok(entries) => {
                        let mapped = entries
                            .into_iter()
                            .map(|e| SessionEntryPayload {
                                timestamp_secs: e.timestamp_secs,
                                kind: e.kind,
                                text: e.text,
                            })
                            .collect();
                        self.event_tx.emit(HarnessEvent::SessionLoaded {
                            session_id: harness.session_id.clone(),
                            entries: mapped,
                        });
                    }
                    Err(e) => {
                        self.event_tx.emit(HarnessEvent::Error {
                            code: "load_session_failed".to_string(),
                            message: e.to_string(),
                            recoverable: true,
                        });
                    }
                }
                true
            }
            HarnessCommand::SelectVoice { voice_id } => {
                self.handle_select_voice(voice_id.clone());
                true
            }
            HarnessCommand::SetVoice {
                enabled,
                voice_id,
                muted,
                rate,
            } => {
                self.handle_set_voice(*enabled, voice_id.clone(), *muted, *rate);
                true
            }
            HarnessCommand::DownloadVoice { voice_id } => {
                self.handle_download_voice(voice_id.clone());
                true
            }
            HarnessCommand::SpeakText { text } => {
                self.handle_speak_text(text.clone());
                true
            }
            HarnessCommand::StopSpeech => {
                self.handle_stop_speech();
                true
            }
            HarnessCommand::StartListening => {
                self.handle_start_listening();
                true
            }
            HarnessCommand::StopListening => {
                self.handle_stop_listening();
                true
            }
            _ => false,
        }
    }

    fn handle_select_voice(&mut self, voice_id: String) {
        match catalog::find_voice(&self.paths.voices_dir, &voice_id) {
            Some(v) => {
                self.selected_voice = v.id.clone();
                self.invalidate_tts_engine();
                self.interrupt_speech();
                self.event_tx.emit(HarnessEvent::VoiceState {
                    status: VoiceStatus::Idle,
                    voice_id: Some(v.id),
                    progress: None,
                });
            }
            None => {
                self.event_tx.emit(HarnessEvent::Error {
                    code: "voice_not_found".to_string(),
                    message: format!("voice '{voice_id}' was not found in the catalog"),
                    recoverable: true,
                });
            }
        }
    }

    fn handle_set_voice(
        &mut self,
        enabled: bool,
        voice_id: Option<String>,
        muted: bool,
        rate: Option<f32>,
    ) {
        if let Some(r) = rate {
            if !(0.5..=2.0).contains(&r) {
                self.event_tx.emit(HarnessEvent::Error {
                    code: "voice_invalid_rate".to_string(),
                    message: format!("voice rate {r} is out of range (expected 0.5..=2.0)"),
                    recoverable: true,
                });
                return;
            }
        }
        if let Some(ref vid) = voice_id {
            match catalog::find_voice(&self.paths.voices_dir, vid) {
                Some(v) => {
                    self.selected_voice = v.id;
                    self.invalidate_tts_engine();
                }
                None => {
                    self.event_tx.emit(HarnessEvent::Error {
                        code: "voice_not_found".to_string(),
                        message: format!("voice '{vid}' was not found in the catalog"),
                        recoverable: true,
                    });
                    return;
                }
            }
        }

        self.enabled = enabled;
        self.muted = muted;
        if let Some(r) = rate {
            self.rate = r;
        }

        if !self.enabled || self.muted {
            self.interrupt_speech();
            self.event_tx.emit(HarnessEvent::VoiceState {
                status: VoiceStatus::Idle,
                voice_id: Some(self.selected_voice.clone()),
                progress: None,
            });
        }
    }

    fn handle_download_voice(&mut self, voice_id: String) {
        let canonical = match catalog::find_voice(&self.paths.voices_dir, &voice_id) {
            Some(v) => v.id,
            None => {
                self.event_tx.emit(HarnessEvent::Error {
                    code: "voice_not_found".to_string(),
                    message: format!("voice '{voice_id}' was not found in the catalog"),
                    recoverable: true,
                });
                return;
            }
        };

        if self.offline {
            self.event_tx.emit(HarnessEvent::Error {
                code: "voice_download_failed".to_string(),
                message: "voice download is disabled because voice.offline=true".to_string(),
                recoverable: true,
            });
            return;
        }

        {
            let mut guard = self.download_inflight.lock().expect("download guard");
            if let Some(current) = guard.as_ref() {
                self.event_tx.emit(HarnessEvent::Error {
                    code: "voice_download_in_progress".to_string(),
                    message: format!("voice download already in progress for '{current}'"),
                    recoverable: true,
                });
                return;
            }
            *guard = Some(canonical.clone());
        }

        let tx = self.event_tx.clone();
        let paths = self.paths.clone();
        let offline = self.offline;
        let inflight = Arc::clone(&self.download_inflight);
        let download_model = Arc::clone(&self.download_model);
        let download_voice = Arc::clone(&self.download_voice);
        let voice_for_thread = canonical.clone();

        thread::Builder::new()
            .name("synthcode-voice-download".to_string())
            .spawn(move || {
                tx.emit(HarnessEvent::VoiceState {
                    status: VoiceStatus::Downloading,
                    voice_id: Some(voice_for_thread.clone()),
                    progress: Some(0.0),
                });

                let mut progress_cb = |done: u64, total: Option<u64>| {
                    let frac = total
                        .filter(|t| *t > 0)
                        .map(|t| (done as f32 / t as f32).clamp(0.0, 1.0))
                        .unwrap_or(0.0);
                    tx.emit(HarnessEvent::VoiceState {
                        status: VoiceStatus::Downloading,
                        voice_id: Some(voice_for_thread.clone()),
                        progress: Some(frac),
                    });
                };

                let model_res = download_model(&paths, offline, &mut progress_cb);
                let voice_res = match model_res {
                    Ok(_) => download_voice(&paths, &voice_for_thread, offline, &mut progress_cb),
                    Err(e) => Err(e),
                };

                {
                    let mut guard = inflight.lock().expect("download guard");
                    *guard = None;
                }

                match voice_res {
                    Ok(_) => {
                        tx.emit(HarnessEvent::VoiceState {
                            status: VoiceStatus::Idle,
                            voice_id: Some(voice_for_thread),
                            progress: None,
                        });
                    }
                    Err(e) => {
                        tx.emit(HarnessEvent::Error {
                            code: "voice_download_failed".to_string(),
                            message: format!("voice download failed: {e}"),
                            recoverable: true,
                        });
                        tx.emit(HarnessEvent::VoiceState {
                            status: VoiceStatus::Error,
                            voice_id: Some(voice_for_thread),
                            progress: None,
                        });
                    }
                }
            })
            .ok();
    }
    fn handle_speak_text(&mut self, text: String) {
        if !self.enabled {
            self.event_tx.emit(HarnessEvent::Error {
                code: "voice_disabled".to_string(),
                message: "voice is disabled; enable voice before SpeakText".to_string(),
                recoverable: true,
            });
            return;
        }
        if self.muted {
            self.event_tx.emit(HarnessEvent::Error {
                code: "voice_muted".to_string(),
                message: "voice is muted; unmute before SpeakText".to_string(),
                recoverable: true,
            });
            return;
        }

        let tts_available = self.tts_loader.is_some();
        if !tts_available {
            self.event_tx.emit(HarnessEvent::Error {
                code: "voice_unavailable".to_string(),
                message: "TTS backend not built into this binary; rebuild with `--features voice` (or `phonon-native`)".to_string(),
                recoverable: true,
            });
            return;
        }

        if self.mode == VoiceRuntimeMode::LocalPlayback && self.playback.is_none() {
            self.event_tx.emit(HarnessEvent::Error {
                code: "voice_unavailable".to_string(),
                message: "local playback requires `--features audio-io` (or `cpal`)".to_string(),
                recoverable: true,
            });
            return;
        }

        let normalized = normalize_for_speech(&text, self.verbosity);
        if normalized.trim().is_empty() {
            self.event_tx.emit(HarnessEvent::Error {
                code: "empty_speech".to_string(),
                message: "no speakable text after normalization".to_string(),
                recoverable: true,
            });
            return;
        }

        // If STT listening is active, stop it first.
        if self.listening.load(Ordering::Acquire) {
            self.listen_cancel.store(true, Ordering::Release);
            self.listening.store(false, Ordering::Release);
            self.event_tx.emit(HarnessEvent::SttState {
                status: SttStatus::Idle,
                partial_text: None,
                final_text: None,
            });
        }

        let selected = self.selected_voice.clone();
        match catalog::find_voice(&self.paths.voices_dir, &selected) {
            Some(v) if v.cached => {}
            _ => {
                self.event_tx.emit(HarnessEvent::Error {
                    code: "voice_not_cached".to_string(),
                    message: format!(
                        "voice '{selected}' is not cached locally. Download it with: synthcode voice download --voice {selected}"
                    ),
                    recoverable: true,
                });
                return;
            }
        }

        let model_dir = &self.paths.phonon_model_dir;
        let missing: Vec<&str> = ["config.json", "tokenizer.json", "model.safetensors"]
            .into_iter()
            .filter(|name| !model_dir.join(name).exists())
            .collect();
        if !missing.is_empty() {
            self.event_tx.emit(HarnessEvent::Error {
                code: "voice_model_not_cached".to_string(),
                message: format!(
                    "Phonon model files missing in '{}': {}. Download with: synthcode voice download",
                    model_dir.display(),
                    missing.join(", ")
                ),
                recoverable: true,
            });
            return;
        }

        // Lazy-load or reload TTS engine.
        let engine = match self.ensure_tts_engine(&selected) {
            Ok(e) => e,
            Err(e) => {
                self.event_tx.emit(HarnessEvent::Error {
                    code: "tts_error".to_string(),
                    message: format!("failed to load TTS engine: {e}"),
                    recoverable: true,
                });
                return;
            }
        };

        // Cancel any active speak task.
        self.interrupt_speech();
        let cancel = Arc::new(AtomicBool::new(false));
        self.speak_cancel = Arc::clone(&cancel);
        self.speak_generation = self.speak_generation.wrapping_add(1);

        let tx = self.event_tx.clone();
        let mode = self.mode;
        let playback = self.playback.clone();
        let rate = self.rate;
        let selected_for_thread = selected.clone();

        // Emit synthesizing before spawning work? The spec says "emit VoiceState { status: Speaking... } (initially `Synthesizing` before first chunk)".
        tx.emit(HarnessEvent::VoiceState {
            status: VoiceStatus::Synthesizing,
            voice_id: Some(selected_for_thread.clone()),
            progress: None,
        });

        let _ = thread::Builder::new()
            .name("synthcode-voice-speak".to_string())
            .spawn(move || {
                let mut seq: u64 = 0;
                let mut first = true;
                let mut collected: Vec<i16> = Vec::new();
                let mut sample_rate: u32 = synthcode_voice::PHONON_SAMPLE_RATE;
                let spec = synthcode_voice::VoiceSpec {
                    voice_id: selected_for_thread.clone(),
                    rate,
                };

                let synth_res = engine.synthesize_stream(&normalized, &spec, &cancel, &mut |chunk| {
                    if cancel.load(Ordering::Acquire) {
                        return Err(synthcode_voice::VoiceError::Cancelled);
                    }
                    if first {
                        tx.emit(HarnessEvent::VoiceState {
                            status: VoiceStatus::Speaking,
                            voice_id: Some(selected_for_thread.clone()),
                            progress: None,
                        });
                        first = false;
                    }
                    sample_rate = chunk.sample_rate;
                    if mode == VoiceRuntimeMode::LocalPlayback {
                        collected.extend_from_slice(&chunk.samples);
                    }
                    tx.emit(HarnessEvent::AudioChunk {
                        seq,
                        sample_rate: chunk.sample_rate,
                        pcm_i16: chunk.samples,
                    });
                    seq += 1;
                    Ok(())
                });

                match synth_res {
                    Ok(()) => {
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        if first {
                            tx.emit(HarnessEvent::Error {
                                code: "tts_no_audio".to_string(),
                                message: "TTS synthesis produced no audio chunks".to_string(),
                                recoverable: true,
                            });
                            tx.emit(HarnessEvent::VoiceState {
                                status: VoiceStatus::Error,
                                voice_id: Some(selected_for_thread),
                                progress: None,
                            });
                            return;
                        }
                        if mode == VoiceRuntimeMode::LocalPlayback {
                            if let Some(play) = playback {
                                if !collected.is_empty() {
                                    if let Err(e) = play(&collected, sample_rate, &cancel) {
                                        if matches!(e, synthcode_voice::VoiceError::Cancelled)
                                            || cancel.load(Ordering::Acquire)
                                        {
                                            return;
                                        }
                                        tx.emit(HarnessEvent::Error {
                                            code: "tts_error".to_string(),
                                            message: format!("audio playback failed: {e}"),
                                            recoverable: true,
                                        });
                                        tx.emit(HarnessEvent::VoiceState {
                                            status: VoiceStatus::Error,
                                            voice_id: Some(selected_for_thread),
                                            progress: None,
                                        });
                                        return;
                                    }
                                }
                            }
                        }
                        if !cancel.load(Ordering::Acquire) {
                            tx.emit(HarnessEvent::VoiceState {
                                status: VoiceStatus::Idle,
                                voice_id: Some(selected_for_thread),
                                progress: None,
                            });
                        }
                    }
                    Err(synthcode_voice::VoiceError::Cancelled) => {
                        // no event
                    }
                    Err(e) => {
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        tx.emit(HarnessEvent::Error {
                            code: "tts_error".to_string(),
                            message: format!("TTS synthesis failed: {e}"),
                            recoverable: true,
                        });
                        tx.emit(HarnessEvent::VoiceState {
                            status: VoiceStatus::Error,
                            voice_id: Some(selected_for_thread),
                            progress: None,
                        });
                    }
                }
            });
    }

    fn handle_stop_speech(&mut self) {
        self.interrupt_speech();
        self.event_tx.emit(HarnessEvent::VoiceState {
            status: VoiceStatus::Idle,
            voice_id: Some(self.selected_voice.clone()),
            progress: None,
        });
    }

    fn handle_start_listening(&mut self) {
        if self.listening.load(Ordering::Acquire) {
            return;
        }

        if self.record.is_none() || self.stt_loader.is_none() {
            let mut missing = Vec::new();
            if self.record.is_none() {
                missing.push("audio-io/cpal");
            }
            if self.stt_loader.is_none() {
                missing.push("voice-stt/moonshine-rs");
            }
            self.event_tx.emit(HarnessEvent::Error {
                code: "stt_unavailable".to_string(),
                message: format!(
                    "STT is not available in this build (missing features: {}). Rebuild with `--features voice-stt,audio-io`.",
                    missing.join(", ")
                ),
                recoverable: true,
            });
            return;
        }

        let model_dir = self.paths.moonshine_preset_dir(&self.stt_model);
        let required = ["encoder_model.onnx", "decoder_model_merged.onnx", "tokenizer.json"];
        let missing: Vec<&str> = required
            .into_iter()
            .filter(|name| !model_dir.join(name).exists())
            .collect();
        if !missing.is_empty() {
            self.event_tx.emit(HarnessEvent::Error {
                code: "stt_model_not_cached".to_string(),
                message: format!(
                    "Moonshine STT model '{}' is missing required file(s) in '{}': {}. Download it with: synthcode voice download-stt --preset {}",
                    self.stt_model,
                    model_dir.display(),
                    missing.join(", "),
                    self.stt_model
                ),
                recoverable: true,
            });
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.listen_cancel = Arc::clone(&cancel);
        self.listening.store(true, Ordering::Release);
        self.event_tx.emit(HarnessEvent::SttState {
            status: SttStatus::Listening,
            partial_text: None,
            final_text: None,
        });

        let tx = self.event_tx.clone();
        let record = self.record.clone().expect("checked above");
        let stt_loader = self.stt_loader.clone().expect("checked above");
        let listening = Arc::clone(&self.listening);
        let stt_model = self.stt_model.clone();
        let model_dir = model_dir.clone();
        // Use existing loaded engine if same key, else load in thread.
        let existing_engine = self.stt_engine.clone();
        let existing_key = self.stt_engine_key.clone();
        let engine_key = format!("{}::{}", model_dir.display(), stt_model);

        let _ = thread::Builder::new()
            .name("synthcode-stt-listen".to_string())
            .spawn(move || {
                let finish_idle = |tx: &EventEmitter, listening: &AtomicBool| {
                    listening.store(false, Ordering::Release);
                    tx.emit(HarnessEvent::SttState {
                        status: SttStatus::Idle,
                        partial_text: None,
                        final_text: None,
                    });
                };

                let record_res = record(std::time::Duration::from_secs(30), &cancel);
                let (samples, hw_rate) = match record_res {
                    Ok(v) => v,
                    Err(e) => {
                        if cancel.load(Ordering::Acquire) {
                            finish_idle(&tx, &listening);
                            return;
                        }
                        listening.store(false, Ordering::Release);
                        tx.emit(HarnessEvent::Error {
                            code: "stt_error".to_string(),
                            message: format!("audio capture failed: {e}"),
                            recoverable: true,
                        });
                        tx.emit(HarnessEvent::SttState {
                            status: SttStatus::Error,
                            partial_text: None,
                            final_text: None,
                        });
                        return;
                    }
                };

                if cancel.load(Ordering::Acquire) {
                    finish_idle(&tx, &listening);
                    return;
                }

                if samples.is_empty() {
                    finish_idle(&tx, &listening);
                    return;
                }

                let pcm16k = if hw_rate == synthcode_voice::MOONSHINE_SAMPLE_RATE {
                    samples
                } else {
                    synthcode_voice::audio::resample_mono_f32(
                        &samples,
                        hw_rate,
                        synthcode_voice::MOONSHINE_SAMPLE_RATE,
                    )
                };

                if cancel.load(Ordering::Acquire) {
                    finish_idle(&tx, &listening);
                    return;
                }

                tx.emit(HarnessEvent::SttState {
                    status: SttStatus::Transcribing,
                    partial_text: None,
                    final_text: None,
                });

                let engine_res = if existing_key.as_deref() == Some(&engine_key) {
                    if let Some(e) = existing_engine {
                        Ok(e)
                    } else {
                        stt_loader(&model_dir, &stt_model)
                    }
                } else {
                    stt_loader(&model_dir, &stt_model)
                };

                let engine = match engine_res {
                    Ok(e) => e,
                    Err(e) => {
                        listening.store(false, Ordering::Release);
                        tx.emit(HarnessEvent::Error {
                            code: "stt_error".to_string(),
                            message: format!("failed to load STT engine: {e}"),
                            recoverable: true,
                        });
                        tx.emit(HarnessEvent::SttState {
                            status: SttStatus::Error,
                            partial_text: None,
                            final_text: None,
                        });
                        return;
                    }
                };

                let text_res = engine.transcribe_pcm16k(&pcm16k, &cancel);
                match text_res {
                    Ok(text) => {
                        listening.store(false, Ordering::Release);
                        tx.emit(HarnessEvent::SttState {
                            status: SttStatus::Idle,
                            partial_text: None,
                            final_text: Some(text),
                        });
                    }
                    Err(synthcode_voice::VoiceError::Cancelled) => {
                        finish_idle(&tx, &listening);
                    }
                    Err(e) => {
                        listening.store(false, Ordering::Release);
                        tx.emit(HarnessEvent::Error {
                            code: "stt_error".to_string(),
                            message: format!("STT transcription failed: {e}"),
                            recoverable: true,
                        });
                        tx.emit(HarnessEvent::SttState {
                            status: SttStatus::Error,
                            partial_text: None,
                            final_text: None,
                        });
                    }
                }
            });
    }

    fn handle_stop_listening(&mut self) {
        if self.listening.load(Ordering::Acquire) {
            self.listen_cancel.store(true, Ordering::Release);
            // The capture thread will emit Idle when it observes cancellation.
        } else {
            self.event_tx.emit(HarnessEvent::SttState {
                status: SttStatus::Idle,
                partial_text: None,
                final_text: None,
            });
        }
    }

    fn ensure_tts_engine(
        &mut self,
        voice_id: &str,
    ) -> Result<Arc<dyn synthcode_voice::TtsEngine>, synthcode_voice::VoiceError> {
        if let (Some(engine), Some(loaded)) = (&self.tts_engine, &self.tts_engine_voice) {
            if loaded.eq_ignore_ascii_case(voice_id) {
                return Ok(Arc::clone(engine));
            }
        }
        let loader = self.tts_loader.as_ref().ok_or_else(|| {
            synthcode_voice::VoiceError::Runtime("TTS backend not available".to_string())
        })?;
        let engine = loader(&self.paths, voice_id)?;
        self.tts_engine = Some(Arc::clone(&engine));
        self.tts_engine_voice = Some(voice_id.to_string());
        Ok(engine)
    }

    fn invalidate_tts_engine(&mut self) {
        self.tts_engine = None;
        self.tts_engine_voice = None;
    }

    fn interrupt_speech(&mut self) {
        self.speak_cancel.store(true, Ordering::Release);
        self.speak_generation = self.speak_generation.wrapping_add(1);
    }
}

fn mode_to_permission(mode: Mode) -> PermissionMode {
    match mode {
        Mode::ReadOnly => PermissionMode::ReadOnly,
        Mode::Ask => PermissionMode::Ask,
        Mode::AutoEdit => PermissionMode::AutoEdit,
        Mode::Trusted => PermissionMode::Trusted,
    }
}

fn default_tts_loader() -> Option<TtsLoader> {
    #[cfg(feature = "phonon-native")]
    {
        Some(Arc::new(|paths, voice_id| {
            let engine = synthcode_voice::phonon::PhononNativeEngine::load(paths, voice_id)?;
            Ok(Arc::new(engine) as Arc<dyn synthcode_voice::TtsEngine>)
        }))
    }
    #[cfg(not(feature = "phonon-native"))]
    {
        None
    }
}

fn default_playback() -> Option<PlaybackFn> {
    #[cfg(feature = "cpal")]
    {
        Some(Arc::new(|samples, sample_rate, cancel| {
            synthcode_voice::audio_io::play_pcm_i16(samples, sample_rate, cancel)
        }))
    }
    #[cfg(not(feature = "cpal"))]
    {
        None
    }
}

fn default_record() -> Option<RecordFn> {
    #[cfg(feature = "cpal")]
    {
        Some(Arc::new(|max_duration, cancel| {
            synthcode_voice::audio_io::record_mono_f32(max_duration, cancel)
        }))
    }
    #[cfg(not(feature = "cpal"))]
    {
        None
    }
}

fn default_stt_loader() -> Option<SttLoader> {
    #[cfg(feature = "moonshine-rs")]
    {
        Some(Arc::new(|model_dir, preset| {
            let engine = synthcode_voice::moonshine::MoonshineSttEngine::load(model_dir, preset)?;
            Ok(Arc::new(engine) as Arc<dyn synthcode_voice::SttEngine>)
        }))
    }
    #[cfg(not(feature = "moonshine-rs"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    struct FakeTts {
        chunks: Vec<Vec<i16>>,
        fail: Option<String>,
    }

    impl synthcode_voice::TtsEngine for FakeTts {
        fn synthesize_stream(
            &self,
            _text: &str,
            _voice: &synthcode_voice::VoiceSpec,
            cancel: &AtomicBool,
            on_chunk: &mut dyn FnMut(synthcode_voice::PcmChunk) -> Result<(), synthcode_voice::VoiceError>,
        ) -> Result<(), synthcode_voice::VoiceError> {
            if let Some(msg) = &self.fail {
                return Err(synthcode_voice::VoiceError::Runtime(msg.clone()));
            }
            for (i, samples) in self.chunks.iter().enumerate() {
                if cancel.load(Ordering::Acquire) {
                    return Err(synthcode_voice::VoiceError::Cancelled);
                }
                on_chunk(synthcode_voice::PcmChunk {
                    seq: i as u64,
                    sample_rate: 24_000,
                    samples: samples.clone(),
                })?;
            }
            Ok(())
        }
    }

    struct FakeStt {
        text: String,
    }
    impl synthcode_voice::SttEngine for FakeStt {
        fn transcribe_pcm16k(
            &self,
            _samples: &[f32],
            cancel: &AtomicBool,
        ) -> Result<String, synthcode_voice::VoiceError> {
            if cancel.load(Ordering::Acquire) {
                return Err(synthcode_voice::VoiceError::Cancelled);
            }
            Ok(self.text.clone())
        }
    }

    fn test_harness() -> Harness {
        Harness::new(Config::default(), PathBuf::from("."), None, None).expect("harness")
    }

    fn temp_paths(name: &str) -> VoicePaths {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "synthcode_cli_voice_rt_{name}_{}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        VoicePaths::from_root(root)
    }

    fn write_model_files(paths: &VoicePaths) {
        std::fs::create_dir_all(&paths.phonon_model_dir).unwrap();
        std::fs::create_dir_all(&paths.voices_dir).unwrap();
        std::fs::write(paths.phonon_model_dir.join("config.json"), b"{}").unwrap();
        std::fs::write(paths.phonon_model_dir.join("tokenizer.json"), b"{}").unwrap();
        std::fs::write(paths.phonon_model_dir.join("model.safetensors"), b"dummy").unwrap();
    }

    fn write_voice_cached(paths: &VoicePaths, name: &str) {
        std::fs::create_dir_all(&paths.voices_dir).unwrap();
        // make catalog see it as cached by creating the expected file name from builtin
        let fname = format!("{name}.safetensors");
        std::fs::write(paths.voices_dir.join(fname), b"voice").unwrap();
    }

    fn runtime_with_channel(mode: VoiceRuntimeMode, cfg: &Config, paths: VoicePaths) -> (VoiceRuntime, mpsc::Receiver<HarnessEvent>) {
        let (tx, rx) = mpsc::channel();
        let rt = VoiceRuntime::new_for_test(mode, cfg, paths, EventEmitter::from_sender(tx));
        (rt, rx)
    }

    fn recv_events(rx: &mpsc::Receiver<HarnessEvent>) -> Vec<HarnessEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = rx.recv_timeout(Duration::from_millis(500)) {
            out.push(evt);
        }
        out
    }

    #[test]
    fn set_mode_emits_mode_changed() {
        let cfg = Config::default();
        let paths = temp_paths("mode");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        let handled = rt.handle(&HarnessCommand::SetMode { mode: Mode::AutoEdit }, &mut h);
        assert!(handled);
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::ModeChanged { mode: Mode::AutoEdit }]));
        assert!(matches!(h.mode, PermissionMode::AutoEdit));
    }

    #[test]
    fn set_provider_failure_still_emits_effective_provider_changed() {
        let cfg = Config::default();
        let paths = temp_paths("provider");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        let before = h.provider_info();
        let before = (before.0.to_string(), before.1.to_string());
        let handled = rt.handle(&HarnessCommand::SetProvider { provider_id: "nope".into(), model: None, api_key: None }, &mut h);
        assert!(handled);
        let evts = recv_events(&rx);
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::Error { code, recoverable: true, .. } if code == "provider_err")));
        match evts.last().unwrap() {
            HarnessEvent::ProviderChanged { provider_id, model, has_api_key } => {
                assert_eq!(provider_id, &before.0);
                assert_eq!(model, &before.1);
                assert_eq!(*has_api_key, None);
            }
            other => panic!("expected ProviderChanged, got {other:?}"),
        }
    }

    #[test]
    fn new_session_resets_and_emits_session_loaded() {
        let cfg = Config::default();
        let paths = temp_paths("new_session");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        let old = h.session_id.clone();
        let handled = rt.handle(&HarnessCommand::NewSession, &mut h);
        assert!(handled);
        assert_ne!(h.session_id, old);
        let evts = recv_events(&rx);
        match evts.as_slice() {
            [HarnessEvent::SessionLoaded { session_id, entries }] => {
                assert_eq!(session_id, &h.session_id);
                assert!(entries.is_empty());
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn load_session_failure_emits_recoverable_error() {
        let cfg = Config::default();
        let paths = temp_paths("load_fail");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        let handled = rt.handle(&HarnessCommand::LoadSession { session_id: "missing-session-id-12345".into() }, &mut h);
        assert!(handled);
        let evts = recv_events(&rx);
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::Error { code, recoverable: true, .. } if code == "load_session_failed")));
    }

    #[test]
    fn select_voice_validates_and_emits_state() {
        let cfg = Config::default();
        let paths = temp_paths("select");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        assert!(rt.handle(&HarnessCommand::SelectVoice { voice_id: "nope".into() }, &mut h));
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, recoverable: true, .. }] if code == "voice_not_found"));

        assert!(rt.handle(&HarnessCommand::SelectVoice { voice_id: "zoey".into() }, &mut h));
        let evts = recv_events(&rx);
        match evts.as_slice() {
            [HarnessEvent::VoiceState { status: VoiceStatus::Idle, voice_id: Some(id), progress: None }] => {
                assert_eq!(id, "Zoey");
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn set_voice_validates_rate_and_voice() {
        let cfg = Config::default();
        let paths = temp_paths("set_voice");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();

        assert!(rt.handle(&HarnessCommand::SetVoice { enabled: true, voice_id: None, muted: false, rate: Some(9.0) }, &mut h));
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, .. }] if code == "voice_invalid_rate"));

        assert!(rt.handle(&HarnessCommand::SetVoice { enabled: true, voice_id: Some("nope".into()), muted: false, rate: None }, &mut h));
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, .. }] if code == "voice_not_found"));

        // disabling emits idle
        assert!(rt.handle(&HarnessCommand::SetVoice { enabled: false, voice_id: None, muted: false, rate: None }, &mut h));
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::VoiceState { status: VoiceStatus::Idle, .. }]));
    }

    #[test]
    fn download_voice_offline_and_not_found() {
        let mut cfg = Config::default();
        cfg.voice.offline = true;
        let paths = temp_paths("dl_offline");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        rt.handle(&HarnessCommand::DownloadVoice { voice_id: "Zoey".into() }, &mut h);
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, recoverable: true, .. }] if code == "voice_download_failed"));

        cfg.voice.offline = false;
        let paths2 = temp_paths("dl_missing");
        let (mut rt2, rx2) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths2);
        rt2.handle(&HarnessCommand::DownloadVoice { voice_id: "nope".into() }, &mut h);
        let evts = recv_events(&rx2);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, recoverable: true, .. }] if code == "voice_not_found"));
    }

    #[test]
    fn download_voice_success_emits_progress_then_idle() {
        let mut cfg = Config::default();
        cfg.voice.offline = false;
        let paths = temp_paths("dl_ok");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths.clone());
        let mut h = test_harness();
        rt.set_download_fns(
            Arc::new(|_, _, cb| { cb(1, Some(2)); Ok(Vec::new()) }),
            Arc::new(|p, _v, _off, cb| { cb(2, Some(2)); Ok(p.voices_dir.join("Zoey.safetensors")) }),
        );
        rt.handle(&HarnessCommand::DownloadVoice { voice_id: "Zoey".into() }, &mut h);
        // wait for background thread
        let mut evts = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            while let Ok(e) = rx.try_recv() { evts.push(e); }
            if evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Idle, voice_id: Some(id), .. } if id == "Zoey")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Downloading, .. })));
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Idle, voice_id: Some(id), .. } if id == "Zoey")));
    }

    #[test]
    fn speak_text_feature_unavailable_and_validation_errors() {
        let cfg = Config::default();
        let paths = temp_paths("speak_unavail");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        // no tts loader set by new_for_test
        rt.handle(&HarnessCommand::SpeakText { text: "hello".into() }, &mut h);
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, recoverable: true, .. }] if code == "voice_unavailable"));

        // disabled
        let (mut rt2, rx2) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, temp_paths("speak_disabled"));
        rt2.enabled = false;
        rt2.set_tts_loader(Arc::new(|_, _| Ok(Arc::new(FakeTts { chunks: vec![], fail: None }) as Arc<dyn synthcode_voice::TtsEngine>)));
        rt2.handle(&HarnessCommand::SpeakText { text: "hello".into() }, &mut h);
        let evts = recv_events(&rx2);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, .. }] if code == "voice_disabled"));

        // muted
        let (mut rt3, rx3) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, temp_paths("speak_muted"));
        rt3.muted = true;
        rt3.set_tts_loader(Arc::new(|_, _| Ok(Arc::new(FakeTts { chunks: vec![], fail: None }) as Arc<dyn synthcode_voice::TtsEngine>)));
        rt3.handle(&HarnessCommand::SpeakText { text: "hello".into() }, &mut h);
        let evts = recv_events(&rx3);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, .. }] if code == "voice_muted"));
    }

    #[test]
    fn speak_text_happy_path_emits_audio_chunks_and_idle() {
        let cfg = Config::default();
        let paths = temp_paths("speak_ok");
        write_model_files(&paths);
        // mark default voice cached (Zoey)
        write_voice_cached(&paths, "Zoey");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::WebUiStream, &cfg, paths.clone());
        let mut h = test_harness();
        rt.set_tts_loader(Arc::new(|_, _| {
            Ok(Arc::new(FakeTts { chunks: vec![vec![1, 2], vec![3, 4]], fail: None }) as Arc<dyn synthcode_voice::TtsEngine>)
        }));
        // WebUiStream does not require playback
        rt.handle(&HarnessCommand::SpeakText { text: "Build succeeded.".into() }, &mut h);

        let mut evts = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            while let Ok(e) = rx.try_recv() { evts.push(e); }
            if evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Idle, .. })) {
                // ensure we got the idle after speaking
                if evts.iter().any(|e| matches!(e, HarnessEvent::AudioChunk { .. })) { break; }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Synthesizing, .. })));
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Speaking, .. })));
        let chunks: Vec<_> = evts.iter().filter_map(|e| match e { HarnessEvent::AudioChunk { seq, pcm_i16, .. } => Some((*seq, pcm_i16.clone())), _ => None }).collect();
        assert_eq!(chunks, vec![(0, vec![1,2]), (1, vec![3,4])]);
        assert!(matches!(evts.last().unwrap(), HarnessEvent::VoiceState { status: VoiceStatus::Idle, .. }));
    }

    #[test]
    fn speak_text_with_zero_audio_chunks_reports_no_audio() {
        let cfg = Config::default();
        let paths = temp_paths("speak_no_audio");
        write_model_files(&paths);
        write_voice_cached(&paths, "Zoey");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::WebUiStream, &cfg, paths.clone());
        let mut h = test_harness();
        rt.set_tts_loader(Arc::new(|_, _| {
            Ok(Arc::new(FakeTts {
                chunks: vec![],
                fail: None,
            }) as Arc<dyn synthcode_voice::TtsEngine>)
        }));
        rt.handle(&HarnessCommand::SpeakText {
            text: "Build succeeded.".into(),
        }, &mut h);

        let mut evts = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            while let Ok(e) = rx.try_recv() {
                evts.push(e);
            }
            if evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Error, .. }))
                && evts.iter().any(|e| matches!(e, HarnessEvent::Error { code, .. } if code == "tts_no_audio"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Synthesizing, .. })));
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::Error { code, recoverable: true, .. } if code == "tts_no_audio")));
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::VoiceState { status: VoiceStatus::Error, .. })));
    }

    #[test]
    fn stop_speech_is_idempotent() {
        let cfg = Config::default();
        let paths = temp_paths("stop");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        rt.handle(&HarnessCommand::StopSpeech, &mut h);
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::VoiceState { status: VoiceStatus::Idle, .. }]));
    }

    #[test]
    fn start_listening_unavailable_and_success() {
        let cfg = Config::default();
        let paths = temp_paths("listen_unavail");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        rt.handle(&HarnessCommand::StartListening, &mut h);
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::Error { code, recoverable: true, .. }] if code == "stt_unavailable"));

        // success path with fake record/stt
        let paths2 = temp_paths("listen_ok");
        // create model files
        let model_dir = paths2.moonshine_preset_dir(&cfg.voice.stt_model);
        std::fs::create_dir_all(&model_dir).unwrap();
        for name in ["encoder_model.onnx", "decoder_model_merged.onnx", "tokenizer.json"] {
            std::fs::write(model_dir.join(name), b"x").unwrap();
        }
        let (mut rt2, rx2) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths2);
        rt2.set_record(Arc::new(|_dur, _cancel| Ok((vec![0.1_f32; 160], 16_000))));
        rt2.set_stt_loader(Arc::new(|_, _| Ok(Arc::new(FakeStt { text: "hello world".into() }) as Arc<dyn synthcode_voice::SttEngine>)));
        rt2.handle(&HarnessCommand::StartListening, &mut h);

        let mut evts = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            while let Ok(e) = rx2.try_recv() { evts.push(e); }
            if evts.iter().any(|e| matches!(e, HarnessEvent::SttState { status: SttStatus::Idle, final_text: Some(_), .. })) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::SttState { status: SttStatus::Listening, .. })));
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::SttState { status: SttStatus::Transcribing, .. })));
        assert!(evts.iter().any(|e| matches!(e, HarnessEvent::SttState { status: SttStatus::Idle, final_text: Some(t), .. } if t == "hello world")));
    }

    #[test]
    fn stop_listening_when_idle_emits_idle() {
        let cfg = Config::default();
        let paths = temp_paths("stop_listen");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        rt.handle(&HarnessCommand::StopListening, &mut h);
        let evts = recv_events(&rx);
        assert!(matches!(evts.as_slice(), [HarnessEvent::SttState { status: SttStatus::Idle, partial_text: None, final_text: None }]));
    }

    #[test]
    fn load_session_success_emits_session_loaded() {
        let sid = synthcode_core::session::new_session_id();
        synthcode_core::session::append_entry(&sid, "user", "hello").unwrap();
        synthcode_core::session::append_entry(&sid, "assistant", "world").unwrap();

        let cfg = Config::default();
        let paths = temp_paths("load_ok");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        let handled = rt.handle(&HarnessCommand::LoadSession { session_id: sid.clone() }, &mut h);
        assert!(handled);
        let evts = recv_events(&rx);
        match evts.as_slice() {
            [HarnessEvent::SessionLoaded { session_id, entries }] => {
                assert_eq!(session_id, &sid);
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].kind, "user");
                assert_eq!(entries[0].text, "hello");
                assert_eq!(entries[1].kind, "assistant");
                assert_eq!(entries[1].text, "world");
            }
            other => panic!("unexpected events: {other:?}"),
        }
    }

    #[test]
    fn set_provider_with_api_key_emits_has_api_key_true() {
        let cfg = Config::default();
        let paths = temp_paths("provider_key");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        let handled = rt.handle(
            &HarnessCommand::SetProvider {
                provider_id: "openai".into(),
                model: Some("gpt-5".into()),
                api_key: Some("sk-test".into()),
            },
            &mut h,
        );
        assert!(handled);
        let evts = recv_events(&rx);
        match evts.last().unwrap() {
            HarnessEvent::ProviderChanged {
                provider_id,
                model,
                has_api_key,
            } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model, "gpt-5");
                assert_eq!(*has_api_key, Some(true));
            }
            other => panic!("expected ProviderChanged, got {other:?}"),
        }
    }

    #[test]
    fn set_provider_success_emits_provider_changed() {
        let cfg = Config::default();
        let paths = temp_paths("provider_ok");
        let (mut rt, rx) = runtime_with_channel(VoiceRuntimeMode::LocalPlayback, &cfg, paths);
        let mut h = test_harness();
        // Use the already-resolved provider id/model to guarantee success.
        let (pid, model) = h.provider_info();
        let pid = pid.to_string();
        let model = model.to_string();
        let handled = rt.handle(
            &HarnessCommand::SetProvider {
                provider_id: pid.clone(),
                model: Some(model.clone()),
                api_key: None,
            },
            &mut h,
        );
        assert!(handled);
        let evts = recv_events(&rx);
        assert!(!evts.iter().any(|e| matches!(e, HarnessEvent::Error { code, .. } if code == "provider_err")));
        match evts.last().unwrap() {
            HarnessEvent::ProviderChanged {
                provider_id,
                model: m,
                has_api_key,
            } => {
                assert_eq!(provider_id, &pid);
                assert_eq!(m, &model);
                assert_eq!(*has_api_key, None);
            }
            other => panic!("expected ProviderChanged, got {other:?}"),
        }
    }
}
