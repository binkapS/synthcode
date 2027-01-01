//! Thin CLI frontend for synthcode (Apache-2.0).

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use synthcode_channels::HarnessEvent;
use synthcode_config::{Config, PermissionMode};
use synthcode_core::{Harness, session};
use synthcode_voice::{cache::VoicePaths, catalog, download, filter::normalize_for_speech};

const HELP: &str = "\
synthcode — minimal Rust code-editing harness (Apache-2.0)

USAGE:
  synthcode [OPTIONS] [PROMPT...]
  synthcode sessions
  synthcode resume <SESSION_ID>
  synthcode undo
  synthcode tui
  synthcode gui
  synthcode serve [--bind 127.0.0.1:7878]
  synthcode config
  synthcode voice list [--group us|uk|character|custom] [--query <TEXT>]
  synthcode voice info
  synthcode voice download [--voice <NAME>]
  synthcode voice download-stt [--model <base|tiny>]
  synthcode voice test [--voice <NAME>] [--out <PATH>] <TEXT...>
  synthcode voice listen
  synthcode voice normalize <TEXT...>

OPTIONS:
  --provider <ID>     openai | anthropic | ollama | llamacpp | vllm | custom.<name>
  --model <MODEL>     Override model name
  --read-only         Force read-only mode
  --auto-edit         Allow workspace edits without prompting
  --trusted           Allow workspace edits and shell commands without prompting
  --format <FMT>      text (default) | json
  --allow-remote      Allow 'serve --bind' on non-loopback addresses (requires SYNTHCODE_WEBUI_TOKEN)
  --max-steps <N>     Maximum tool loop iterations (default: 16)
  -h, --help          Show this help
";

pub fn run_from_env() -> i32 {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("synthcode error: {e}");
            1
        }
    }
}

fn run() -> Result<i32, Box<dyn std::error::Error>> {
    let mut pargs = pico_args::Arguments::from_env();

    if pargs.contains(["-h", "--help"]) {
        print!("{HELP}");
        return Ok(0);
    }

    let provider: Option<String> = pargs.opt_value_from_str("--provider")?;
    let model: Option<String> = pargs.opt_value_from_str("--model")?;
    let read_only = pargs.contains("--read-only");
    let auto_edit = pargs.contains("--auto-edit");
    let trusted = pargs.contains("--trusted");
    let allow_remote = pargs.contains("--allow-remote");
    let format: String = pargs
        .opt_value_from_str("--format")?
        .unwrap_or_else(|| "text".to_string());
    if !matches!(format.as_str(), "text" | "json") {
        eprintln!("invalid --format '{format}' (allowed: text, json)");
        return Ok(1);
    }
    let group: Option<String> = pargs.opt_value_from_str("--group")?;
    let query: Option<String> = pargs.opt_value_from_str("--query")?;
    let voice_name: Option<String> = pargs.opt_value_from_str("--voice")?;
    let out_path: Option<PathBuf> = pargs.opt_value_from_str("--out")?;
    let bind_addr: String = pargs
        .opt_value_from_str("--bind")?
        .unwrap_or_else(|| "127.0.0.1:7878".to_string());
    let max_steps: usize = pargs.opt_value_from_str("--max-steps")?.unwrap_or(16);

    let rest = pargs.finish();
    if let Some(unknown) = rest
        .iter()
        .map(|s| s.to_string_lossy())
        .find(|s| s.starts_with("--"))
    {
        eprintln!("unknown flag '{unknown}' (run with --help for usage)");
        return Ok(1);
    }
    let workspace = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut cfg = Config::load(&workspace)?;
    if read_only {
        cfg.permission_mode = PermissionMode::ReadOnly;
    } else if trusted {
        cfg.permission_mode = PermissionMode::Trusted;
    } else if auto_edit {
        cfg.permission_mode = PermissionMode::AutoEdit;
    }

    if rest.is_empty() {
        print!("{HELP}");
        return Ok(0);
    }

    let first = rest[0].to_string_lossy();
    match first.as_ref() {
        "sessions" => {
            let ids = session::list_sessions();
            if ids.is_empty() {
                println!("No saved sessions.");
            } else {
                for id in ids {
                    println!("{id}");
                }
            }
            return Ok(0);
        }
        "tui" => {
            #[cfg(feature = "tui")]
            {
                let resolved = cfg.resolve_provider(provider.as_deref(), model.as_deref())?;
                let mut state = synthcode_tui::TuiState::new(
                    workspace.display().to_string(),
                    resolved.id,
                    resolved.model,
                );
                state.mode = cfg.permission_mode;
                state.active_voice = cfg.voice.default_voice.clone();
                let (fe, core) = synthcode_channels::in_proc_channel();
                spawn_harness_worker(cfg, workspace, provider, model, max_steps, core)?;
                synthcode_tui::terminal_ui::run_interactive(&mut state, &fe)?;
                return Ok(0);
            }
            #[cfg(not(feature = "tui"))]
            {
                eprintln!(
                    "tui requires Cargo feature 'tui' (run with: cargo run --features tui -- tui)"
                );
                return Ok(1);
            }
        }
        "gui" => {
            #[cfg(feature = "gui")]
            {
                let resolved = cfg.resolve_provider(provider.as_deref(), model.as_deref())?;
                let mut state = synthcode_gui::GuiWorkbenchState::new(
                    workspace.display().to_string(),
                    resolved.id,
                    resolved.model,
                );
                state.mode = cfg.permission_mode;
                state.active_voice = cfg.voice.default_voice.clone();
                state.stt_model = cfg.voice.stt_model.clone();
                let (fe, core) = synthcode_channels::in_proc_channel();
                spawn_harness_worker(cfg, workspace, provider, model, max_steps, core)?;
                synthcode_gui::gpui_app::launch_workbench(state, Some(fe));
                return Ok(0);
            }
            #[cfg(not(feature = "gui"))]
            {
                eprintln!(
                    "gui requires Cargo feature 'gui' (run with: cargo run --features gui -- gui)"
                );
                return Ok(1);
            }
        }
        "serve" => {
            #[cfg(feature = "webui")]
            {
                let is_loopback = bind_addr.starts_with("127.0.0.1:")
                    || bind_addr.starts_with("localhost:")
                    || bind_addr.starts_with("[::1]:");
                if !is_loopback && !allow_remote {
                    eprintln!("refusing non-loopback bind '{bind_addr}' without --allow-remote");
                    return Ok(1);
                }
                let hub = synthcode_webui::EventHub::new();
                let cmd_queue: std::sync::Arc<
                    std::sync::Mutex<Vec<synthcode_channels::HarnessCommand>>,
                > = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                let shared_cancel = std::sync::Arc::new(AtomicBool::new(false));
                let bearer_token = std::env::var("SYNTHCODE_WEBUI_TOKEN")
                    .ok()
                    .filter(|t| !t.trim().is_empty());
                if !is_loopback && bearer_token.is_none() {
                    eprintln!("refusing --allow-remote without SYNTHCODE_WEBUI_TOKEN set");
                    return Ok(1);
                }

                let worker_queue = std::sync::Arc::clone(&cmd_queue);
                let worker_hub = hub.clone();
                let worker_cancel = std::sync::Arc::clone(&shared_cancel);
                let worker_cfg = cfg.clone();
                let worker_ws = workspace.clone();
                let worker_provider = provider.clone();
                let worker_model = model.clone();

                std::thread::Builder::new()
                    .name("synthcode-serve-core".to_string())
                    .spawn(move || {
                        let mut harness = match Harness::new(
                            worker_cfg,
                            worker_ws,
                            worker_provider.as_deref(),
                            worker_model.as_deref(),
                        ) {
                            Ok(h) => h,
                            Err(e) => {
                                worker_hub.push_event(HarnessEvent::Error {
                                    code: "init_error".to_string(),
                                    message: e.to_string(),
                                    recoverable: false,
                                });
                                return;
                            }
                        };
                        let cancel = worker_cancel;
                        let mut allowed_session_tools: std::collections::HashSet<String> =
                            std::collections::HashSet::new();
                        loop {
                            let next = worker_queue.lock().expect("cmd queue").drain(..).collect::<Vec<_>>();
                            if next.is_empty() {
                                std::thread::sleep(std::time::Duration::from_millis(50));
                                continue;
                            }
                            for cmd in next {
                                match cmd {
                                    synthcode_channels::HarnessCommand::SubmitPrompt { text, attachments, mode } => {
                                        // Per-prompt mode override: scoped to this turn only.
                                        // `apply_mode_override` captures the prior mode and
                                        // applies the override (if any); `restore_mode` reverts
                                        // it after `run_turn` returns — its only exit points are
                                        // normal end, cancel, and provider error (none panic) —
                                        // so a one-off override (e.g. Trusted) cannot leak into
                                        // later turns.
                                        let (prev_mode, override_active) =
                                            apply_mode_override(&mut harness, mode);
                                        if !attachments.is_empty() {
                                            worker_hub.push_event(unsupported_command_event(
                                                "submit_prompt.attachments",
                                                "attachments are not supported by this worker; prompt will run without them",
                                            ));
                                        }
                                        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
                                        let q_ref = std::sync::Arc::clone(&worker_queue);
                                        let cancel_ref = std::sync::Arc::clone(&cancel);
                                        harness.run_turn(
                                            &text,
                                            &cancel_ref,
                                            max_steps,
                                            &mut |evt| worker_hub.push_event(evt),
                                            &mut |call_id, tool, _preview| {
                                                if allowed_session_tools.contains(tool) {
                                                    return true;
                                                }
                                                // Wait up to 60s for WebUI Allow/Deny command.
                                                for _ in 0..1200 {
                                                    if cancel_ref.load(std::sync::atomic::Ordering::Relaxed) {
                                                        return false;
                                                    }
                                                    let mut q = q_ref.lock().expect("cmd queue");
                                                    if let Some(pos) = q.iter().position(|c| matches!(c, synthcode_channels::HarnessCommand::CancelTurn)) {
                                                        q.remove(pos);
                                                        cancel_ref.store(true, std::sync::atomic::Ordering::Relaxed);
                                                        return false;
                                                    }
                                                    if let Some(pos) = q.iter().position(|c| matches!(c, synthcode_channels::HarnessCommand::ApproveToolCall { call_id: cid, .. } if cid == call_id)) {
                                                        if let synthcode_channels::HarnessCommand::ApproveToolCall { decision, .. } = q.remove(pos) {
                                                            return match decision {
                                                                synthcode_channels::ApprovalDecision::AllowOnce => true,
                                                                synthcode_channels::ApprovalDecision::AllowSession => {
                                                                    allowed_session_tools.insert(tool.to_string());
                                                                    true
                                                                }
                                                                synthcode_channels::ApprovalDecision::Deny { .. } => false,
                                                            };
                                                        }
                                                    }
                                                    drop(q);
                                                    std::thread::sleep(std::time::Duration::from_millis(50));
                                                }
                                                false
                                            },
                                        );
                                        restore_mode(&mut harness, prev_mode, override_active);
                                    }
                                    synthcode_channels::HarnessCommand::CancelTurn => {
                                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    synthcode_channels::HarnessCommand::Undo { .. } => {
                                        match harness.tool_ctx.snapshots.undo_last() {
                                            Ok(path) => worker_hub.push_event(HarnessEvent::DiffUpdated {
                                                path: path.display().to_string(),
                                                unified_diff: "(reverted to previous snapshot)".to_string(),
                                            }),
                                            Err(e) => worker_hub.push_event(HarnessEvent::Error {
                                                code: "undo_err".to_string(),
                                                message: e.to_string(),
                                                recoverable: true,
                                            }),
                                        }
                                    }
                                    synthcode_channels::HarnessCommand::SetMode { mode } => {
                                        harness.mode = match mode {
                                            synthcode_channels::Mode::ReadOnly => PermissionMode::ReadOnly,
                                            synthcode_channels::Mode::Ask => PermissionMode::Ask,
                                            synthcode_channels::Mode::AutoEdit => PermissionMode::AutoEdit,
                                            synthcode_channels::Mode::Trusted => PermissionMode::Trusted,
                                        };
                                    }
                                    synthcode_channels::HarnessCommand::SetProvider { provider_id, model } => {
                                        if let Err(e) = harness.set_provider(&provider_id, model.as_deref()) {
                                            worker_hub.push_event(HarnessEvent::Error {
                                                code: "provider_err".to_string(),
                                                message: e.to_string(),
                                                recoverable: true,
                                            });
                                        }
                                    }
                                    synthcode_channels::HarnessCommand::StopSubagent { subagent_id } => {
                                        if let Ok(rec) = harness.subagents.stop(&harness.workspace_root, &subagent_id) {
                                            worker_hub.push_event(HarnessEvent::SubagentEvent {
                                                subagent_id: rec.id,
                                                role: rec.role,
                                                status: "stopped".to_string(),
                                                summary: rec.summary,
                                                touched_files: rec.touched_files,
                                            });
                                        }
                                    }
                                    synthcode_channels::HarnessCommand::NewSession => {
                                        harness.session_id = session::new_session_id();
                                    }
                                    synthcode_channels::HarnessCommand::SelectVoice { voice_id } => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "select_voice",
                                            &format!(
                                                "voice engine not loaded in this worker; selection '{voice_id}' was not applied (no hot-swap backend)"
                                            ),
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::SetVoice { .. } => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "set_voice",
                                            "voice engine not loaded in this worker; set_voice not applied",
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::DownloadVoice { voice_id } => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "download_voice",
                                            &format!(
                                                "voice download is not wired in this worker; run `synthcode voice download --voice {voice_id}`"
                                            ),
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::SpeakText { .. } => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "speak_text",
                                            "TTS engine not loaded in this worker; speak_text unavailable",
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::StopSpeech => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "stop_speech",
                                            "no active TTS playback in this worker; stop_speech unavailable",
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::StartListening => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "start_listening",
                                            "STT/audio capture not wired in this worker; start_listening unavailable",
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::StopListening => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "stop_listening",
                                            "STT/audio capture not wired in this worker; stop_listening unavailable",
                                        ));
                                    }
                                    synthcode_channels::HarnessCommand::LoadSession { session_id } => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "load_session",
                                            &format!(
                                                "session resume is not wired into the running worker (requested '{session_id}'); use `synthcode resume {session_id}`"
                                            ),
                                        ));
                                    }
                                    _ => {
                                        worker_hub.push_event(unsupported_command_event(
                                            "command",
                                            "unhandled command in this worker",
                                        ));
                                    }
                                }
                            }
                        }
                    })?;

                eprintln!("synthcode WebUI starting on http://{bind_addr}");
                synthcode_webui::serve_blocking(
                    &bind_addr,
                    cfg,
                    hub,
                    cmd_queue,
                    shared_cancel,
                    bearer_token,
                )?;
                return Ok(0);
            }
            #[cfg(not(feature = "webui"))]
            {
                let _ = (bind_addr, allow_remote);
                eprintln!(
                    "serve requires Cargo feature 'webui' (run with: cargo run --features webui -- serve)"
                );
                return Ok(1);
            }
        }
        "voice" => {
            let sub = rest.get(1).map(|s| s.to_string_lossy()).unwrap_or_default();
            let paths = VoicePaths::default_locations();
            match sub.as_ref() {
                "list" => {
                    let g = group.as_deref().and_then(|s| match s {
                        "us" => Some(catalog::VoiceGroup::Us),
                        "uk" => Some(catalog::VoiceGroup::Uk),
                        "character" => Some(catalog::VoiceGroup::Character),
                        "custom" => Some(catalog::VoiceGroup::Custom),
                        _ => None,
                    });
                    let all = catalog::list_catalog(&paths.voices_dir);
                    let filtered = catalog::filter_catalog(&all, g, query.as_deref());
                    for v in filtered {
                        let mark = if v.id == cfg.voice.default_voice {
                            "*"
                        } else {
                            " "
                        };
                        let state = if v.cached { "cached" } else { "remote" };
                        println!(
                            "{mark} {:<28} {:<10} {:<10} {state}",
                            v.id,
                            format!("{:?}", v.group),
                            format!("{:?}", v.gender)
                        );
                    }
                }
                "download-stt" => {
                    let preset = model.as_deref().unwrap_or(&cfg.voice.stt_model);
                    let files = download::download_moonshine_model(
                        &paths,
                        preset,
                        cfg.voice.offline,
                        &mut |done, total| {
                            if let Some(t) = total {
                                eprint!("\r[moonshine:{preset}] {done}/{t} bytes");
                            } else {
                                eprint!("\r[moonshine:{preset}] {done} bytes");
                            }
                        },
                    )?;
                    eprintln!(
                        "\nDownloaded {} Moonshine file(s) to {}",
                        files.len(),
                        paths.moonshine_preset_dir(preset).display()
                    );
                }
                "download" => {
                    let target_voice = voice_name.as_deref().unwrap_or(&cfg.voice.default_voice);
                    download::download_phonon_model(
                        &paths,
                        cfg.voice.offline,
                        &mut |done, total| {
                            if let Some(t) = total {
                                eprint!("\r[model] {done}/{t} bytes");
                            } else {
                                eprint!("\r[model] {done} bytes");
                            }
                        },
                    )?;
                    let vpath = download::download_phonon_voice(
                        &paths,
                        target_voice,
                        cfg.voice.offline,
                        &mut |done, total| {
                            if let Some(t) = total {
                                eprint!("\r[voice:{target_voice}] {done}/{t} bytes");
                            } else {
                                eprint!("\r[voice:{target_voice}] {done} bytes");
                            }
                        },
                    )?;
                    eprintln!("\nDownloaded voice to {}", vpath.display());
                }
                "test" => {
                    let target_voice = voice_name.as_deref().unwrap_or(&cfg.voice.default_voice);
                    let raw = rest[2..]
                        .iter()
                        .map(|s| s.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let text = if raw.trim().is_empty() {
                        "Build succeeded, all tests pass.".to_string()
                    } else {
                        normalize_for_speech(&raw, cfg.voice.verbosity)
                    };
                    #[cfg(feature = "phonon-native")]
                    {
                        use synthcode_voice::{
                            TtsEngine, VoiceSpec, audio::write_wav_pcm16,
                            phonon::PhononNativeEngine,
                        };
                        let engine = PhononNativeEngine::load(&paths, target_voice)?;
                        let cancel = AtomicBool::new(false);
                        let mut samples = Vec::new();
                        let sr = engine.sample_rate();
                        engine.synthesize_stream(
                            &text,
                            &VoiceSpec {
                                voice_id: target_voice.to_string(),
                                rate: 1.0,
                            },
                            &cancel,
                            &mut |chunk| {
                                samples.extend(chunk.samples);
                                Ok(())
                            },
                        )?;
                        let dest = out_path.unwrap_or_else(|| {
                            std::env::temp_dir()
                                .join(format!("synthcode_voice_test_{}.wav", std::process::id()))
                        });
                        write_wav_pcm16(&dest, sr, &samples)?;
                        println!(
                            "Wrote {} samples ({sr} Hz) to {}",
                            samples.len(),
                            dest.display()
                        );
                    }
                    #[cfg(not(feature = "phonon-native"))]
                    {
                        let _ = (target_voice, text, out_path);
                        eprintln!(
                            "voice test requires feature 'phonon-native' (cargo run -p synthcode-cli --features phonon-native ... or cargo run --features voice -- voice test ...)"
                        );
                        return Ok(1);
                    }
                }
                "listen" => {
                    #[cfg(all(feature = "cpal", feature = "moonshine-rs"))]
                    {
                        use synthcode_voice::{
                            MOONSHINE_SAMPLE_RATE, SttEngine, audio::resample_mono_f32,
                        };
                        let (out_dev, in_dev) =
                            synthcode_voice::audio_io::describe_default_devices()?;
                        println!("output_device: {out_dev}");
                        println!("input_device: {}", in_dev.as_deref().unwrap_or("(none)"));
                        let model_dir = paths.moonshine_preset_dir(&cfg.voice.stt_model);
                        let engine = synthcode_voice::moonshine::MoonshineSttEngine::load(
                            &model_dir,
                            &cfg.voice.stt_model,
                        )?;
                        let cancel = AtomicBool::new(false);
                        eprintln!("Recording 5 seconds of audio...");
                        let (raw_pcm, hw_rate) = synthcode_voice::audio_io::record_mono_f32(
                            std::time::Duration::from_secs(5),
                            &cancel,
                        )?;
                        let pcm16k = resample_mono_f32(&raw_pcm, hw_rate, MOONSHINE_SAMPLE_RATE);
                        let text = engine.transcribe_pcm16k(&pcm16k, &cancel)?;
                        println!("{text}");
                        return Ok(0);
                    }
                    #[cfg(not(all(feature = "cpal", feature = "moonshine-rs")))]
                    {
                        #[cfg(feature = "cpal")]
                        {
                            let (out_dev, in_dev) =
                                synthcode_voice::audio_io::describe_default_devices()?;
                            println!("output_device: {out_dev}");
                            println!("input_device: {}", in_dev.as_deref().unwrap_or("(none)"));
                        }
                        #[cfg(feature = "moonshine-rs")]
                        {
                            let model_dir = paths.moonshine_preset_dir(&cfg.voice.stt_model);
                            let _engine = synthcode_voice::moonshine::MoonshineSttEngine::load(
                                &model_dir,
                                &cfg.voice.stt_model,
                            )?;
                            println!(
                                "Loaded Moonshine ({}) from {}",
                                cfg.voice.stt_model,
                                model_dir.display()
                            );
                        }
                        #[cfg(not(any(feature = "cpal", feature = "moonshine-rs")))]
                        {
                            eprintln!(
                                "voice listen requires features 'voice-stt' and 'audio-io' (Linux needs libasound2-dev for cpal)."
                            );
                            return Ok(1);
                        }
                    }
                }
                "normalize" => {
                    let raw = rest[2..]
                        .iter()
                        .map(|s| s.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" ");
                    println!("{}", normalize_for_speech(&raw, cfg.voice.verbosity));
                }
                _ => {
                    println!(
                        "tts_model: {}\ndefault_voice: {}\nstt_model: {}\nverbosity: {:?}\noffline: {}\nphonon_dir: {}\nvoices_dir: {}\nmoonshine_dir: {}",
                        catalog::PHONON_MODEL_REPO,
                        cfg.voice.default_voice,
                        cfg.voice.stt_model,
                        cfg.voice.verbosity,
                        cfg.voice.offline,
                        paths.phonon_model_dir.display(),
                        paths.voices_dir.display(),
                        paths.moonshine_preset_dir(&cfg.voice.stt_model).display(),
                    );
                }
            }
            return Ok(0);
        }
        "undo" => {
            match synthcode_tools::snapshot::SnapshotStore::restore_persisted_last() {
                Ok(path) => println!("Reverted {}", path.display()),
                Err(e) => {
                    eprintln!("undo failed: {e}");
                    return Ok(1);
                }
            }
            return Ok(0);
        }
        "resume" => {
            let Some(id) = rest.get(1).map(|s| s.to_string_lossy()) else {
                eprintln!("usage: synthcode resume <SESSION_ID>");
                return Ok(1);
            };
            let entries = session::load_session(&id)?;
            for entry in entries {
                println!("[{}] {}", entry.kind, entry.text);
            }
            return Ok(0);
        }
        "config" => {
            let resolved = cfg.resolve_provider(provider.as_deref(), model.as_deref())?;
            println!(
                "provider: {} ({:?})\nbase_url: {}\nmodel: {}\nvoice: {} (stt: {})\nworktree_isolation_default: {}",
                resolved.id,
                resolved.kind,
                resolved.base_url,
                resolved.model,
                cfg.voice.default_voice,
                cfg.voice.stt_model,
                cfg.subagents.default_worktree_isolation,
            );
            return Ok(0);
        }
        _ => {}
    }

    let mut prompt = rest
        .iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");

    // Support piped stdin (e.g., `git diff | synthcode --read-only "review"`).
    if !io::IsTerminal::is_terminal(&io::stdin()) {
        use std::io::Read;
        let mut piped = String::new();
        let _ = io::stdin().read_to_string(&mut piped);
        let trimmed = piped.trim();
        if !trimmed.is_empty() {
            if prompt.is_empty() {
                prompt = trimmed.to_string();
            } else {
                prompt = format!("{prompt}\n\n{trimmed}");
            }
        }
    }

    let mut harness = Harness::new(cfg, workspace, provider.as_deref(), model.as_deref())?;
    let cancel = AtomicBool::new(false);
    let json_mode = format == "json";
    let mut had_error = false;

    harness.run_turn(
        &prompt,
        &cancel,
        max_steps,
        &mut |evt| {
            if matches!(evt, HarnessEvent::Error { .. }) {
                had_error = true;
            }
            if json_mode {
                if let Ok(line) = serde_json::to_string(&evt) {
                    println!("{line}");
                }
                return;
            }
            match evt {
                HarnessEvent::TokenDelta { text, .. } => {
                    print!("{text}");
                    let _ = io::stdout().flush();
                }
                HarnessEvent::ToolRequested { tool, summary, .. } => {
                    eprintln!("[tool] {tool}: {summary}");
                }
                HarnessEvent::ToolCompleted {
                    ok, output_summary, ..
                } => {
                    let tag = if ok { "ok" } else { "err" };
                    eprintln!("[{tag}] {output_summary}");
                }
                HarnessEvent::SubagentEvent {
                    subagent_id,
                    role,
                    status,
                    summary,
                    ..
                } => {
                    eprintln!("[subagent:{subagent_id}:{role}] {status} — {summary}");
                }
                HarnessEvent::DiffUpdated { path, .. } => {
                    eprintln!("[diff] updated {path}");
                }
                HarnessEvent::TurnFinished { stats, .. } => {
                    eprintln!(
                        "\n[done] {} tool call(s), {} ms",
                        stats.tool_calls, stats.duration_ms
                    );
                }
                HarnessEvent::Error { message, .. } => {
                    eprintln!("[error] {message}");
                }
                _ => {}
            }
        },
        &mut |_call_id, tool, preview| {
            eprint!("Allow '{tool}' with args {preview}? [y/N]: ");
            let _ = io::stderr().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).is_err() {
                return false;
            }
            matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
        },
    );

    if had_error { Ok(1) } else { Ok(0) }
}

#[cfg(any(test, feature = "tui", feature = "gui", feature = "webui"))]
fn unsupported_command_event(name: &str, detail: &str) -> HarnessEvent {
    HarnessEvent::Error {
        code: "unsupported".to_string(),
        message: format!("{name}: {detail}"),
        recoverable: false,
    }
}

#[cfg(any(feature = "tui", feature = "gui"))]
fn spawn_harness_worker(
    cfg: Config,
    workspace: PathBuf,
    provider: Option<String>,
    model: Option<String>,
    max_steps: usize,
    core: synthcode_channels::CoreHandle,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("synthcode-core-worker".to_string())
        .spawn(move || {
            let mut harness = match Harness::new(
                cfg,
                workspace,
                provider.as_deref(),
                model.as_deref(),
            ) {
                Ok(h) => h,
                Err(e) => {
                    let _ = core.event_tx.send(HarnessEvent::Error {
                        code: "init_error".to_string(),
                        message: e.to_string(),
                        recoverable: false,
                    });
                    return;
                }
            };

            let cancel = std::sync::Arc::new(AtomicBool::new(false));
            let (q_tx, q_rx) = std::sync::mpsc::channel::<synthcode_channels::HarnessCommand>();
            let cancel_reader = std::sync::Arc::clone(&cancel);
            let q_tx_reader = q_tx.clone();
            std::thread::Builder::new()
                .name("synthcode-cmd-reader".to_string())
                .spawn(move || {
                    while let Ok(cmd) = core.cmd_rx.recv() {
                        if matches!(cmd, synthcode_channels::HarnessCommand::CancelTurn) {
                            cancel_reader.store(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        if q_tx_reader.send(cmd).is_err() {
                            break;
                        }
                    }
                })
                .ok();

            let mut allowed_session_tools: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            while let Ok(cmd) = q_rx.recv() {
                match cmd {
                    synthcode_channels::HarnessCommand::SubmitPrompt { text, attachments, mode } => {
                        // Per-prompt mode override: scoped to this turn only.
                        // `apply_mode_override` captures the prior mode and applies the
                        // override (if any); `restore_mode` reverts it after `run_turn`
                        // returns (its only exits are normal end, cancel, and provider
                        // error — none panic), so a one-off override (e.g. Trusted)
                        // cannot leak into later turns.
                        let (prev_mode, override_active) =
                            apply_mode_override(&mut harness, mode);
                        if !attachments.is_empty() {
                            let _ = core.event_tx.send(unsupported_command_event(
                                "submit_prompt.attachments",
                                "attachments are not supported by this worker; prompt will run without them",
                            ));
                        }
                        cancel.store(false, std::sync::atomic::Ordering::Relaxed);
                        let tx = core.event_tx.clone();
                        let q_rx_ref = &q_rx;
                        let cancel_ref = std::sync::Arc::clone(&cancel);
                        // Commands that arrive while an approval is pending are drained
                        // here; they are re-queued after the turn returns so the outer
                        // command loop still applies them (mode/provider/voice/session).
                        let mut deferred: Vec<synthcode_channels::HarnessCommand> = Vec::new();
                        harness.run_turn(
                            &text,
                            &cancel_ref,
                            max_steps,
                            &mut |evt| {
                                let _ = tx.send(evt);
                            },
                            &mut |call_id, tool, _preview| {
                                if allowed_session_tools.contains(tool) {
                                    return true;
                                }
                                // Wait for Allow/Deny response from frontend.
                                while let Ok(reply) = q_rx_ref.recv() {
                                    match reply {
                                        synthcode_channels::HarnessCommand::ApproveToolCall {
                                            call_id: cid,
                                            decision,
                                        } if cid == call_id => {
                                            return match decision {
                                                synthcode_channels::ApprovalDecision::AllowOnce => true,
                                                synthcode_channels::ApprovalDecision::AllowSession => {
                                                    allowed_session_tools.insert(tool.to_string());
                                                    true
                                                }
                                                synthcode_channels::ApprovalDecision::Deny { .. } => false,
                                            };
                                        }
                                        synthcode_channels::HarnessCommand::CancelTurn => {
                                            cancel_ref.store(true, std::sync::atomic::Ordering::Relaxed);
                                            return false;
                                        }
                                        // Unrelated commands are drained here (not dropped)
                                        // and re-queued after the turn returns.
                                        other => {
                                            deferred.push(other);
                                        }
                                    }
                                }
                                false
                            },
                        );
                        for cmd in deferred {
                            if q_tx.send(cmd).is_err() {
                                break;
                            }
                        }
                        restore_mode(&mut harness, prev_mode, override_active);
                    }
                    synthcode_channels::HarnessCommand::CancelTurn => {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    synthcode_channels::HarnessCommand::Undo { .. } => {
                        match harness.tool_ctx.snapshots.undo_last() {
                            Ok(p) => {
                                let _ = core.event_tx.send(HarnessEvent::DiffUpdated {
                                    path: p.display().to_string(),
                                    unified_diff: "(reverted to previous snapshot)".to_string(),
                                });
                            }
                            Err(e) => {
                                let _ = core.event_tx.send(HarnessEvent::Error {
                                    code: "undo".to_string(),
                                    message: format!("undo failed: {e}"),
                                    recoverable: true,
                                });
                            }
                        }
                    }
                    synthcode_channels::HarnessCommand::SetMode { mode } => {
                        harness.mode = match mode {
                            synthcode_channels::Mode::ReadOnly => PermissionMode::ReadOnly,
                            synthcode_channels::Mode::Ask => PermissionMode::Ask,
                            synthcode_channels::Mode::AutoEdit => PermissionMode::AutoEdit,
                            synthcode_channels::Mode::Trusted => PermissionMode::Trusted,
                        };
                    }
                    synthcode_channels::HarnessCommand::SetProvider { provider_id, model } => {
                        if let Err(e) = harness.set_provider(&provider_id, model.as_deref()) {
                            let _ = core.event_tx.send(HarnessEvent::Error {
                                code: "provider_err".to_string(),
                                message: e.to_string(),
                                recoverable: true,
                            });
                        }
                    }
                    synthcode_channels::HarnessCommand::StopSubagent { subagent_id } => {
                        if let Ok(rec) = harness.subagents.stop(&harness.workspace_root, &subagent_id) {
                            let _ = core.event_tx.send(HarnessEvent::SubagentEvent {
                                subagent_id: rec.id,
                                role: rec.role,
                                status: "stopped".to_string(),
                                summary: rec.summary,
                                touched_files: rec.touched_files,
                            });
                        }
                    }
                    synthcode_channels::HarnessCommand::NewSession => {
                        harness.session_id = session::new_session_id();
                    }
                    synthcode_channels::HarnessCommand::SelectVoice { voice_id } => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "select_voice",
                            &format!(
                                "voice engine not loaded in this worker; selection '{voice_id}' was not applied (no hot-swap backend)"
                            ),
                        ));
                    }
                    synthcode_channels::HarnessCommand::SetVoice { .. } => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "set_voice",
                            "voice engine not loaded in this worker; set_voice not applied",
                        ));
                    }
                    synthcode_channels::HarnessCommand::DownloadVoice { voice_id } => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "download_voice",
                            &format!(
                                "voice download is not wired in this worker; run `synthcode voice download --voice {voice_id}`"
                            ),
                        ));
                    }
                    synthcode_channels::HarnessCommand::SpeakText { .. } => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "speak_text",
                            "TTS engine not loaded in this worker; speak_text unavailable",
                        ));
                    }
                    synthcode_channels::HarnessCommand::StopSpeech => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "stop_speech",
                            "no active TTS playback in this worker; stop_speech unavailable",
                        ));
                    }
                    synthcode_channels::HarnessCommand::StartListening => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "start_listening",
                            "STT/audio capture not wired in this worker; start_listening unavailable",
                        ));
                    }
                    synthcode_channels::HarnessCommand::StopListening => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "stop_listening",
                            "STT/audio capture not wired in this worker; stop_listening unavailable",
                        ));
                    }
                    synthcode_channels::HarnessCommand::LoadSession { session_id } => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "load_session",
                            &format!(
                                "session resume is not wired into the running worker (requested '{session_id}'); use `synthcode resume {session_id}`"
                            ),
                        ));
                    }
                    _ => {
                        let _ = core.event_tx.send(unsupported_command_event(
                            "command",
                            "unhandled command in this worker",
                        ));
                    }
                }
            }
        })?;
    Ok(())
}

/// Maps a per-prompt `SubmitPrompt` mode override onto the harness permission mode.
fn mode_override_to_permission(m: synthcode_channels::Mode) -> PermissionMode {
    match m {
        synthcode_channels::Mode::ReadOnly => PermissionMode::ReadOnly,
        synthcode_channels::Mode::Ask => PermissionMode::Ask,
        synthcode_channels::Mode::AutoEdit => PermissionMode::AutoEdit,
        synthcode_channels::Mode::Trusted => PermissionMode::Trusted,
    }
}

/// Per-prompt mode override: applies the frontend's `SubmitPrompt.mode` to the
/// harness for the duration of ONE turn only (spec §2.3: optional per-prompt
/// override, not a persistent SetMode).
///
/// Captures the current `harness.mode`, applies the override when `mode` is
/// `Some`, and returns whether an override was applied. The caller MUST
/// call `restore_mode` with the returned `prev_mode` + `active` after the
/// turn — on every exit path — so the override (e.g. a one-off `Trusted`)
/// cannot leak into subsequent turns.
fn apply_mode_override(
    harness: &mut Harness,
    mode: Option<synthcode_channels::Mode>,
) -> (PermissionMode, bool) {
    let prev = harness.mode;
    let active = matches!(mode, Some(_));
    if let Some(m) = mode {
        harness.mode = mode_override_to_permission(m);
    }
    (prev, active)
}

/// Restores the pre-override mode captured by `apply_mode_override`. No-op
/// when no override was active.
fn restore_mode(harness: &mut Harness, prev: PermissionMode, active: bool) {
    if active {
        harness.mode = prev;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_command_event_is_honest_error() {
        let evt = unsupported_command_event("stop_speech", "not wired");
        match evt {
            HarnessEvent::Error {
                code,
                message,
                recoverable,
            } => {
                assert_eq!(code, "unsupported");
                assert!(!recoverable);
                assert!(message.contains("stop_speech"));
                assert!(message.contains("not wired"));
            }
            other => panic!("expected Error event, got {other:?}"),
        }
    }

    #[test]
    fn unsupported_command_event_covers_dead_ui_commands() {
        // These are the UI-emitted commands that previously fell through to `_ => {}`.
        let names = [
            "select_voice",
            "set_voice",
            "download_voice",
            "speak_text",
            "stop_speech",
            "start_listening",
            "stop_listening",
            "load_session",
            "submit_prompt.attachments",
        ];
        for name in names {
            let evt = unsupported_command_event(name, "detail");
            match evt {
                HarnessEvent::Error {
                    code,
                    recoverable,
                    message,
                    ..
                } => {
                    assert_eq!(code, "unsupported", "{name}");
                    assert!(!recoverable, "{name}");
                    assert!(message.starts_with(name), "{name}: {message}");
                }
                other => panic!("{name}: expected Error event, got {other:?}"),
            }
        }
    }

    fn test_harness(mode: PermissionMode) -> Harness {
        // Harness::new only builds tooling/state; no provider or network needed.
        let mut h = Harness::new(Config::default(), PathBuf::from("."), None, None)
            .expect("harness");
        h.mode = mode;
        h
    }

    /// Simulates one SubmitPrompt turn: apply the override, "run" the turn
    /// (the body is elided — `run_turn` returns on normal/cancel/error paths,
    /// none of which panic), then restore. Returns the mode observed DURING
    /// the turn and the mode after the turn ends.
    fn run_one_turn_with_override(
        h: &mut Harness,
        mode: Option<synthcode_channels::Mode>,
    ) -> (PermissionMode, PermissionMode) {
        let (prev, active) = apply_mode_override(h, mode);
        let during = h.mode;
        restore_mode(h, prev, active);
        (during, h.mode)
    }

    // Regression: a per-prompt `mode: Trusted` override must not leak into a
    // subsequent prompt submitted with `mode: None` — that next prompt must
    // run in the harness's pre-override mode, not in Trusted.
    #[test]
    fn submit_prompt_mode_override_does_not_leak_into_next_turn() {
        let mut h = test_harness(PermissionMode::ReadOnly);
        assert_eq!(h.mode, PermissionMode::ReadOnly);

        // Turn 1: one-off Trusted override. During the turn the harness runs
        // in Trusted; after the turn it must be back to the pre-override mode.
        let (during1, after1) =
            run_one_turn_with_override(&mut h, Some(synthcode_channels::Mode::Trusted));
        assert_eq!(during1, PermissionMode::Trusted);
        assert_eq!(after1, PermissionMode::ReadOnly, "override leaked past the turn");

        // Turn 2: a prompt with no override must run in the pre-override
        // ReadOnly, NOT in the leaked Trusted.
        let (during2, after2) = run_one_turn_with_override(&mut h, None);
        assert_eq!(during2, PermissionMode::ReadOnly, "None-mode turn ran in the leaked Trusted");
        assert_eq!(after2, PermissionMode::ReadOnly);
    }

    // Regression: when no override is given, the harness mode is never
    // touched (capture/restore is a no-op) — a plain prompt cannot change
    // mode by accident.
    #[test]
    fn submit_prompt_without_override_never_changes_mode() {
        let mut h = test_harness(PermissionMode::AutoEdit);
        let (during, after) = run_one_turn_with_override(&mut h, None);
        assert_eq!(during, PermissionMode::AutoEdit);
        assert_eq!(after, PermissionMode::AutoEdit);
    }

    // Regression: a SetMode after a per-prompt override wins — the override
    // must not resurrect the pre-override mode on a later turn.
    #[test]
    fn submit_prompt_override_does_not_resurrect_after_set_mode() {
        let mut h = test_harness(PermissionMode::ReadOnly);
        // One-off Trusted override, then restore.
        let (_, after) =
            run_one_turn_with_override(&mut h, Some(synthcode_channels::Mode::Trusted));
        assert_eq!(after, PermissionMode::ReadOnly);
        // Operator explicitly switches to AutoEdit (SetMode arm).
        h.mode = PermissionMode::AutoEdit;
        // Next turn with no override: must stay in the explicit SetMode value.
        let (during, after2) = run_one_turn_with_override(&mut h, None);
        assert_eq!(during, PermissionMode::AutoEdit);
        assert_eq!(after2, PermissionMode::AutoEdit);
    }
}
