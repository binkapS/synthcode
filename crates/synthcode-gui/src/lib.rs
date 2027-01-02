//! Native desktop GUI built on GPUI. Apache-2.0.
//!
//! `GuiWorkbenchState` holds the "Atelier" workbench state and applies `HarnessEvent`
//! updates identically to CLI/TUI/WebUI. Enable `--features gui` to link GPUI.

pub mod editor;
#[cfg(feature = "gpui-kit")]
pub mod gpui_app;

use std::collections::BTreeMap;
use std::time::Instant;
use synthcode_channels::{HarnessEvent, SttStatus, VoiceStatus};
use synthcode_config::PermissionMode;
use synthcode_voice::catalog::{self, VoiceEntry};

pub const TIMELINE_PREVIEW_MAX_LINES: usize = 12;
pub const TIMELINE_PREVIEW_MAX_CHARS: usize = 600;
pub const DIFF_PREVIEW_MAX_LINES: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiSection {
    Desk,
    Proofs,
    Makers,
    Voice,
}

impl GuiSection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Desk => "Desk",
            Self::Proofs => "Proofs",
            Self::Makers => "Makers",
            Self::Voice => "Voice",
        }
    }
    pub fn number(self) -> &'static str {
        match self {
            Self::Desk => "01",
            Self::Proofs => "02",
            Self::Makers => "03",
            Self::Voice => "04",
        }
    }
    pub fn all() -> [Self; 4] { [Self::Desk, Self::Proofs, Self::Makers, Self::Voice] }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLayout {
    Unified,
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineKind {
    User,
    Assistant,
    ToolRunning,
    ToolOk,
    ToolError,
    Approval,
    ApprovalAllowed,
    ApprovalDenied,
    Done,
    Error,
    System,
}

#[derive(Debug, Clone)]
pub struct GuiTimelineItem {
    pub kind: TimelineKind,
    pub text: String,
    pub call_id: Option<String>,
    pub tool: Option<String>,
    pub changed_files: Vec<String>,
    pub code: Option<String>,
    pub recoverable: bool,
}

impl GuiTimelineItem {
    pub fn new(kind: TimelineKind, text: impl Into<String>) -> Self {
        Self { kind, text: text.into(), call_id: None, tool: None, changed_files: Vec::new(), code: None, recoverable: false }
    }
    pub fn tag(&self) -> &'static str {
        match self.kind {
            TimelineKind::User => "YOU",
            TimelineKind::Assistant => "SYNTHCODE",
            TimelineKind::ToolRunning => "RUNNING",
            TimelineKind::ToolOk => "OK",
            TimelineKind::ToolError => "FAILED",
            TimelineKind::Approval => "APPROVAL",
            TimelineKind::ApprovalAllowed => "ALLOWED",
            TimelineKind::ApprovalDenied => "DENIED",
            TimelineKind::Done => "DONE",
            TimelineKind::Error => "ERROR",
            TimelineKind::System => "NOTE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct GuiSubagentNode {
    pub id: String,
    pub role: String,
    pub status: String,
    pub summary: String,
    pub touched_files: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct GuiPendingApproval {
    pub call_id: String,
    pub reason: String,
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitDiffRow {
    pub left: String,
    pub right: String,
    pub kind: SplitDiffKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDiffKind { Context, Add, Del, Change, Hunk, Meta }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffStats { pub additions: usize, pub deletions: usize }

pub fn diff_stats(unified: &str) -> DiffStats {
    let mut additions = 0usize;
    let mut deletions = 0usize;
    let mut in_hunk = false;
    for line in unified.lines() {
        if line.starts_with("@@") { in_hunk = true; continue; }
        if !in_hunk {
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with("index ") || line.starts_with("\\ No newline") { continue; }
            continue;
        }
        if line.starts_with("\\ No newline") { continue; }
        if line.starts_with('+') { additions += 1; }
        else if line.starts_with('-') { deletions += 1; }
    }
    DiffStats { additions, deletions }
}

pub fn split_diff_rows(unified: &str) -> Vec<SplitDiffRow> {
    let mut rows = Vec::new();
    let mut pending_del: Vec<String> = Vec::new();
    let mut pending_add: Vec<String> = Vec::new();
    let mut in_hunk = false;
    let flush = |rows: &mut Vec<SplitDiffRow>, pending_del: &mut Vec<String>, pending_add: &mut Vec<String>| {
        let n = pending_del.len().max(pending_add.len());
        for i in 0..n {
            let left = pending_del.get(i).cloned().unwrap_or_default();
            let right = pending_add.get(i).cloned().unwrap_or_default();
            let kind = match (i < pending_del.len(), i < pending_add.len()) {
                (true, true) => SplitDiffKind::Change,
                (true, false) => SplitDiffKind::Del,
                (false, true) => SplitDiffKind::Add,
                (false, false) => SplitDiffKind::Context,
            };
            rows.push(SplitDiffRow { left, right, kind });
        }
        pending_del.clear();
        pending_add.clear();
    };
    for line in unified.lines() {
        if line.starts_with("@@") {
            flush(&mut rows, &mut pending_del, &mut pending_add);
            in_hunk = true;
            rows.push(SplitDiffRow { left: line.to_string(), right: line.to_string(), kind: SplitDiffKind::Hunk });
        } else if !in_hunk && (line.starts_with("+++") || line.starts_with("---") || line.starts_with("diff ") || line.starts_with("index ")) {
            flush(&mut rows, &mut pending_del, &mut pending_add);
            rows.push(SplitDiffRow { left: line.to_string(), right: line.to_string(), kind: SplitDiffKind::Meta });
        } else if line.starts_with("\\ No newline") {
            flush(&mut rows, &mut pending_del, &mut pending_add);
            rows.push(SplitDiffRow { left: line.to_string(), right: line.to_string(), kind: SplitDiffKind::Meta });
        } else if in_hunk && let Some(rest) = line.strip_prefix('-') {
            pending_del.push(rest.to_string());
        } else if in_hunk && let Some(rest) = line.strip_prefix('+') {
            pending_add.push(rest.to_string());
        } else if in_hunk {
            flush(&mut rows, &mut pending_del, &mut pending_add);
            let text = line.strip_prefix(' ').unwrap_or(line).to_string();
            rows.push(SplitDiffRow { left: text.clone(), right: text, kind: SplitDiffKind::Context });
        } else {
            rows.push(SplitDiffRow { left: line.to_string(), right: line.to_string(), kind: SplitDiffKind::Meta });
        }
    }
    flush(&mut rows, &mut pending_del, &mut pending_add);
    rows
}

pub fn bounded_preview(text: &str, max_lines: usize, max_chars: usize) -> (String, usize) {
    let total_lines = text.lines().count().max(if text.is_empty() { 0 } else { 1 });
    let mut out = String::new();
    let mut lines_used = 0usize;
    let mut chars_used = 0usize;
    let mut truncated = false;
    for (i, line) in text.lines().enumerate() {
        if i >= max_lines { truncated = true; break; }
        let sep = if i == 0 { "" } else { "\n" };
        let sep_chars = sep.chars().count();
        let line_chars: Vec<char> = line.chars().collect();
        let remaining = max_chars.saturating_sub(chars_used + sep_chars);
        if remaining == 0 { truncated = true; break; }
        if line_chars.len() > remaining {
            if !out.is_empty() { out.push_str(sep); }
            let take = remaining.saturating_sub(1).max(1); // leave room for ellipsis
            out.extend(line_chars.iter().take(take));
            out.push('…');
            let _ = chars_used;
            lines_used += 1;
            let _ = truncated;
            // hidden includes rest of this line and remaining lines
            let hidden = total_lines.saturating_sub(lines_used);
            if hidden > 0 {
                out.push_str(&format!("\n… +{hidden} more lines"));
            }
            return (out, hidden);
        }
        if !out.is_empty() { out.push_str(sep); }
        out.push_str(line);
        chars_used += sep_chars + line_chars.len();
        lines_used += 1;
    }
    let hidden = if truncated { total_lines.saturating_sub(lines_used) } else { 0 };
    if hidden > 0 {
        if !out.is_empty() { out.push('\n'); }
        out.push_str(&format!("… +{hidden} more lines"));
    }
    (out, hidden)
}

pub fn parse_provider_model(input: &str) -> Result<(String, Option<String>), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() { return Err("Enter provider/model, for example ollama/llama3.2".into()); }
    let Some((provider, model)) = trimmed.split_once('/') else {
        return Err("Use provider/model format, for example openai/gpt-4.1".into());
    };
    let provider = provider.trim();
    let model = model.trim();
    if provider.is_empty() || model.is_empty() {
        return Err("Provider and model must both be non-empty".into());
    }
    Ok((provider.to_string(), Some(model.to_string())))
}

pub fn build_set_provider_command(
    provider_input: &str,
    provider_key_input: &str,
) -> Result<synthcode_channels::HarnessCommand, String> {
    let (provider_id, model) = parse_provider_model(provider_input)?;
    let api_key = Some(provider_key_input.trim().to_string()).filter(|s| !s.is_empty());
    Ok(synthcode_channels::HarnessCommand::SetProvider { provider_id, model, api_key })
}

pub fn normalize_session_id(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() { return Err("Session id cannot be empty".into()); }
    if trimmed.chars().count() > 128 { return Err("Session id is too long".into()); }
    Ok(trimmed.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiCommandAction {
    FocusPrompt,
    OpenDesk,
    OpenProofs,
    OpenMakers,
    OpenVoice,
    TogglePalette,
    UndoEdit,
    CancelTurn,
    CycleMode,
    NewSession,
    LoadSession,
    SetProvider,
    ToggleMute,
    ToggleListening,
    SpeakPrompt,
    ToggleDiffLayout,
}

impl GuiCommandAction {
    pub fn all() -> &'static [Self] {
        &[
            Self::FocusPrompt, Self::OpenDesk, Self::OpenProofs, Self::OpenMakers, Self::OpenVoice,
            Self::TogglePalette, Self::UndoEdit, Self::CancelTurn, Self::CycleMode,
            Self::NewSession, Self::LoadSession, Self::SetProvider,
            Self::ToggleMute, Self::ToggleListening, Self::SpeakPrompt, Self::ToggleDiffLayout,
        ]
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::FocusPrompt => "Focus prompt",
            Self::OpenDesk => "Go to Desk",
            Self::OpenProofs => "Go to Proofs",
            Self::OpenMakers => "Go to Makers",
            Self::OpenVoice => "Go to Voice",
            Self::TogglePalette => "Command palette",
            Self::UndoEdit => "Undo last edit",
            Self::CancelTurn => "Cancel turn / stop speech",
            Self::CycleMode => "Cycle permission mode",
            Self::NewSession => "New session",
            Self::LoadSession => "Load session",
            Self::SetProvider => "Set provider/model",
            Self::ToggleMute => "Toggle mute",
            Self::ToggleListening => "Start/stop listening",
            Self::SpeakPrompt => "Speak prompt text",
            Self::ToggleDiffLayout => "Toggle diff layout",
        }
    }
    pub fn shortcut(self) -> &'static str {
        match self {
            Self::FocusPrompt => "Enter",
            Self::OpenDesk => "Ctrl/Cmd+1",
            Self::OpenProofs => "Ctrl/Cmd+2",
            Self::OpenMakers => "Ctrl/Cmd+3",
            Self::OpenVoice => "Ctrl/Cmd+4",
            Self::TogglePalette => "Ctrl/Cmd+K",
            Self::UndoEdit => "Ctrl/Cmd+U",
            Self::CancelTurn => "Esc",
            Self::CycleMode => "Mode button",
            Self::NewSession => "Session modal",
            Self::LoadSession => "Session modal",
            Self::SetProvider => "Provider modal",
            Self::ToggleMute => "Voice panel",
            Self::ToggleListening => "Voice panel",
            Self::SpeakPrompt => "Voice panel",
            Self::ToggleDiffLayout => "Proofs",
        }
    }
    pub fn available(self, state: &GuiWorkbenchState) -> bool {
        match self {
            Self::UndoEdit | Self::CancelTurn => true,
            Self::ToggleDiffLayout => state.active_section == GuiSection::Proofs || !state.diffs.is_empty(),
            Self::SpeakPrompt => !state.prompt_text.trim().is_empty(),
            _ => true,
        }
    }
}

pub fn gui_actions(state: &GuiWorkbenchState) -> Vec<GuiCommandAction> {
    GuiCommandAction::all().iter().copied().filter(|a| a.available(state)).collect()
}

pub fn filter_gui_actions<'a>(state: &GuiWorkbenchState, query: &str) -> Vec<GuiCommandAction> {
    let q = query.trim().to_lowercase();
    gui_actions(state).into_iter().filter(|a| {
        q.is_empty() || a.label().to_lowercase().contains(&q) || a.shortcut().to_lowercase().contains(&q)
    }).collect()
}

#[derive(Debug, Clone)]
pub struct GuiWorkbenchState {
    pub workspace: String,
    pub provider: String,
    pub model: String,
    pub mode: PermissionMode,
    pub active_section: GuiSection,
    pub diff_layout: DiffLayout,
    pub active_voice: String,
    pub stt_model: String,
    pub voice_status: VoiceStatus,
    pub stt_status: SttStatus,
    pub voice_muted: bool,
    pub voice_progress: Option<f32>,
    pub waveform_rms: f32,
    pub prompt_text: String,
    pub stt_partial: Option<String>,
    pub timeline: Vec<GuiTimelineItem>,
    pub diffs: BTreeMap<String, String>,
    pub selected_diff: Option<String>,
    pub subagents: BTreeMap<String, GuiSubagentNode>,
    pub voice_catalog: Vec<VoiceEntry>,
    pub pending_approval: Option<GuiPendingApproval>,
    pub turn_active: bool,
    pub turn_id: Option<u64>,
    pub turn_started_at: Option<Instant>,
    pub status_line: String,
    pub session_notice: Option<String>,
}

impl GuiWorkbenchState {
    pub fn new(workspace: impl Into<String>, provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            workspace: workspace.into(),
            provider: provider.into(),
            model: model.into(),
            mode: PermissionMode::Ask,
            active_section: GuiSection::Desk,
            diff_layout: DiffLayout::Unified,
            active_voice: catalog::DEFAULT_VOICE_ID.to_string(),
            stt_model: "moonshine-base".to_string(),
            voice_status: VoiceStatus::Idle,
            stt_status: SttStatus::Idle,
            voice_muted: false,
            voice_progress: None,
            waveform_rms: 0.0,
            prompt_text: String::new(),
            stt_partial: None,
            timeline: Vec::new(),
            diffs: BTreeMap::new(),
            selected_diff: None,
            subagents: BTreeMap::new(),
            voice_catalog: catalog::builtin_voices(),
            pending_approval: None,
            turn_active: false,
            turn_id: None,
            turn_started_at: None,
            status_line: "READY".to_string(),
            session_notice: None,
        }
    }

    pub fn turn_elapsed_secs(&self) -> Option<u64> { self.turn_started_at.map(|t| t.elapsed().as_secs()) }

    pub fn diff_count(&self) -> usize { self.diffs.len() }
    pub fn subagent_count(&self) -> usize { self.subagents.len() }

    pub fn selected_diff_text(&self) -> Option<(&str, &str)> {
        let path = self.selected_diff.as_deref()?;
        let diff = self.diffs.get(path)?;
        Some((path, diff.as_str()))
    }

    pub fn ensure_diff_selection(&mut self) {
        if let Some(sel) = &self.selected_diff {
            if self.diffs.contains_key(sel) { return; }
        }
        self.selected_diff = self.diffs.keys().next().cloned();
    }

    pub fn select_diff(&mut self, path: impl Into<String>) {
        let p = path.into();
        if self.diffs.contains_key(&p) { self.selected_diff = Some(p); }
    }

    pub fn clear_session(&mut self) {
        self.timeline.clear();
        self.diffs.clear();
        self.selected_diff = None;
        self.subagents.clear();
        self.pending_approval = None;
        self.turn_active = false;
        self.turn_id = None;
        self.turn_started_at = None;
        self.waveform_rms = 0.0;
        self.voice_progress = None;
        self.stt_partial = None;
        self.session_notice = Some("New session requested".to_string());
        self.status_line = "NEW SESSION REQUESTED".to_string();
        self.push_system("New session requested.");
    }

    pub fn push_system(&mut self, text: impl Into<String>) {
        self.timeline.push(GuiTimelineItem::new(TimelineKind::System, text));
    }

    pub fn push_error(&mut self, code: impl Into<String>, message: impl Into<String>, recoverable: bool) {
        let code = code.into();
        let message = message.into();
        let voice_stt = is_recoverable_voice_stt_error(&code, recoverable);
        if !voice_stt {
            for item in &mut self.timeline {
                if item.kind == TimelineKind::ToolRunning {
                    item.kind = TimelineKind::ToolError;
                    if item.text.is_empty() { item.text = "Interrupted before completion".to_string(); }
                    else { item.text.push_str(" (interrupted before completion)"); }
                }
            }
        }
        let mut item = GuiTimelineItem::new(TimelineKind::Error, format!("{message}"));
        item.code = Some(code.clone());
        item.recoverable = recoverable;
        self.timeline.push(item);
        if voice_stt {
            let prefix = if is_stt_error_code(&code) { "STT" } else { "VOICE" };
            self.status_line = format!("{prefix} · ERROR: {message}");
            // keep turn/approval/running tools intact for recoverable voice/STT errors
        } else {
            self.status_line = format!("ERROR: {code}");
            self.turn_active = false;
            self.turn_id = None;
            self.turn_started_at = None;
            self.pending_approval = None;
        }
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { turn_id } => {
                self.turn_active = true;
                self.turn_id = Some(*turn_id);
                self.turn_started_at = Some(Instant::now());
                self.pending_approval = None;
                self.session_notice = None;
                self.status_line = format!("RUNNING · turn {turn_id}");
            }
            HarnessEvent::TurnFinished { summary, stats, .. } => {
                self.turn_active = false;
                self.turn_id = None;
                self.turn_started_at = None;
                self.pending_approval = None;
                for item in &mut self.timeline {
                    if item.kind == TimelineKind::ToolRunning {
                        item.kind = TimelineKind::ToolError;
                        if item.text.is_empty() { item.text = "Interrupted before completion".to_string(); }
                        else { item.text.push_str(" (interrupted before completion)"); }
                    }
                }
                self.status_line = "READY".to_string();
                let mut text = if summary.is_empty() { "Done".to_string() } else { summary.clone() };
                if stats.tool_calls > 0 || stats.duration_ms > 0 {
                    text.push_str(&format!(" · {} tool(s) · {}ms", stats.tool_calls, stats.duration_ms));
                }
                self.timeline.push(GuiTimelineItem::new(TimelineKind::Done, text));
            }
            HarnessEvent::ApprovalRequired { call_id, reason, preview } => {
                if self.pending_approval.as_ref().map(|p| p.call_id.as_str()) == Some(call_id.as_str()) {
                    // refresh preview/reason but do not duplicate
                    if let Some(p) = self.pending_approval.as_mut() { p.reason = reason.clone(); p.preview = preview.clone(); }
                } else {
                    self.pending_approval = Some(GuiPendingApproval { call_id: call_id.clone(), reason: reason.clone(), preview: preview.clone() });
                    let mut item = GuiTimelineItem::new(TimelineKind::Approval, format!("Approval required: {reason}"));
                    item.call_id = Some(call_id.clone());
                    self.timeline.push(item);
                }
                self.status_line = "WAITING FOR APPROVAL".to_string();
            }
            HarnessEvent::TokenDelta { text, .. } => {
                if let Some(last) = self.timeline.last_mut() {
                    if last.kind == TimelineKind::Assistant {
                        last.text.push_str(text);
                        return;
                    }
                }
                self.timeline.push(GuiTimelineItem::new(TimelineKind::Assistant, text.clone()));
            }
            HarnessEvent::ToolRequested { call_id, tool, summary, .. } => {
                let mut item = GuiTimelineItem::new(TimelineKind::ToolRunning, summary.clone());
                item.call_id = Some(call_id.clone());
                item.tool = Some(tool.clone());
                self.timeline.push(item);
                self.status_line = format!("RUNNING · {tool}");
            }
            HarnessEvent::ToolCompleted { call_id, ok, output_summary, changed_files } => {
                let (kind, tag) = if *ok { (TimelineKind::ToolOk, "TOOL OK") } else { (TimelineKind::ToolError, "TOOL ERROR") };
                if let Some(existing) = self.timeline.iter_mut().rev().find(|i| i.call_id.as_deref() == Some(call_id.as_str()) && i.kind == TimelineKind::ToolRunning) {
                    existing.kind = kind;
                    existing.text = output_summary.clone();
                    existing.changed_files = changed_files.clone();
                } else {
                    let mut item = GuiTimelineItem::new(kind, output_summary.clone());
                    item.call_id = Some(call_id.clone());
                    item.changed_files = changed_files.clone();
                    self.timeline.push(item);
                }
                self.status_line = format!("{tag}");
            }
            HarnessEvent::DiffUpdated { path, unified_diff } => {
                self.diffs.insert(path.clone(), unified_diff.clone());
                if self.selected_diff.is_none() || self.selected_diff.as_deref() == Some(path.as_str()) {
                    self.selected_diff = Some(path.clone());
                }
                self.ensure_diff_selection();
                // do not hijack active section
                self.status_line = format!("DIFF UPDATED · {path}");
            }
            HarnessEvent::SubagentEvent { subagent_id, role, status, summary, touched_files } => {
                self.subagents.insert(subagent_id.clone(), GuiSubagentNode {
                    id: subagent_id.clone(), role: role.clone(), status: status.clone(), summary: summary.clone(), touched_files: touched_files.clone(),
                });
            }
            HarnessEvent::VoiceState { status, voice_id, progress } => {
                self.voice_status = *status;
                if let Some(v) = voice_id { self.active_voice = v.clone(); }
                self.voice_progress = *progress;
                if matches!(status, VoiceStatus::Idle | VoiceStatus::Error) {
                    // keep progress only when real/meaningful; clear on idle/error
                    if matches!(status, VoiceStatus::Idle | VoiceStatus::Error) { self.voice_progress = None; }
                }
                if matches!(status, VoiceStatus::Idle | VoiceStatus::Error) { self.waveform_rms = 0.0; }
                self.status_line = format!("VOICE · {}", voice_status_label(*status));
            }
            HarnessEvent::SttState { status, partial_text, final_text } => {
                self.stt_status = *status;
                if let Some(partial) = partial_text {
                    let trimmed = partial.trim();
                    self.stt_partial = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
                }
                if let Some(t) = final_text {
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        if !self.prompt_text.is_empty() && !self.prompt_text.ends_with(char::is_whitespace) {
                            self.prompt_text.push(' ');
                        }
                        self.prompt_text.push_str(trimmed);
                    }
                    self.stt_partial = None;
                }
                if matches!(status, SttStatus::Idle | SttStatus::Error) {
                    self.stt_partial = None;
                }
                self.status_line = format!("STT · {}", stt_status_label(*status));
            }
            HarnessEvent::AudioChunk { pcm_i16, .. } => {
                if self.voice_status == VoiceStatus::Speaking {
                    let floats: Vec<f32> = pcm_i16.iter().map(|s| *s as f32 / 32768.0).collect();
                    self.waveform_rms = synthcode_voice::audio::rms_amplitude(&floats);
                }
            }
            HarnessEvent::SessionLoaded { session_id, entries } => {
                self.load_session_entries(session_id, entries);
            }
            HarnessEvent::ModeChanged { mode } => {
                self.mode = Self::from_channel_mode(*mode);
                self.status_line = format!("MODE · {:?}", self.mode).to_uppercase();
                self.push_system(format!("Mode changed to {:?}", self.mode));
            }
            HarnessEvent::ProviderChanged { provider_id, model, has_api_key } => {
                self.provider = provider_id.clone();
                self.model = model.clone();
                let key_note = match has_api_key {
                    Some(true) => " · key set",
                    Some(false) => " · no key",
                    None => "",
                };
                self.status_line = format!("PROVIDER · {provider_id}/{model}{key_note}");
                self.push_system(format!("Provider changed to {provider_id}/{model}{key_note}"));
            }
            HarnessEvent::Error { code, message, recoverable } => {
                self.push_error(code.clone(), message.clone(), *recoverable);
            }
        }
    }

    pub fn resolve_approval(&mut self, label: &str) {
        self.pending_approval = None;
        let kind = if label.to_uppercase().contains("DENIED") { TimelineKind::ApprovalDenied } else { TimelineKind::ApprovalAllowed };
        let mut item = GuiTimelineItem::new(kind, label.to_string());
        item.code = Some("resolved".into());
        self.timeline.push(item);
        self.status_line = label.to_string();
    }

    pub fn cycle_mode(&mut self) -> synthcode_channels::Mode {
        let (new_mode, proto) = match self.mode {
            PermissionMode::ReadOnly => (PermissionMode::Ask, synthcode_channels::Mode::Ask),
            PermissionMode::Ask => (PermissionMode::AutoEdit, synthcode_channels::Mode::AutoEdit),
            PermissionMode::AutoEdit => (PermissionMode::Trusted, synthcode_channels::Mode::Trusted),
            PermissionMode::Trusted => (PermissionMode::ReadOnly, synthcode_channels::Mode::ReadOnly),
        };
        self.mode = new_mode;
        proto
    }

    pub fn from_channel_mode(mode: synthcode_channels::Mode) -> PermissionMode {
        match mode {
            synthcode_channels::Mode::ReadOnly => PermissionMode::ReadOnly,
            synthcode_channels::Mode::Ask => PermissionMode::Ask,
            synthcode_channels::Mode::AutoEdit => PermissionMode::AutoEdit,
            synthcode_channels::Mode::Trusted => PermissionMode::Trusted,
        }
    }

    pub fn load_session_entries(&mut self, session_id: &str, entries: &[synthcode_channels::SessionEntryPayload]) {
        self.timeline.clear();
        self.diffs.clear();
        self.selected_diff = None;
        self.subagents.clear();
        self.pending_approval = None;
        self.turn_active = false;
        self.turn_id = None;
        self.turn_started_at = None;
        self.waveform_rms = 0.0;
        self.voice_progress = None;
        self.stt_partial = None;
        for e in entries {
            let text = e.text.trim();
            if text.is_empty() { continue; }
            match e.kind.as_str() {
                "user" => self.timeline.push(GuiTimelineItem::new(TimelineKind::User, text.to_string())),
                "assistant" => self.timeline.push(GuiTimelineItem::new(TimelineKind::Assistant, text.to_string())),
                "tool_call" => {
                    let mut item = GuiTimelineItem::new(TimelineKind::System, format!("tool call: {text}"));
                    item.code = Some("tool_call".into());
                    self.timeline.push(item);
                }
                "tool_result" => {
                    let mut item = GuiTimelineItem::new(TimelineKind::System, format!("tool result: {text}"));
                    item.code = Some("tool_result".into());
                    self.timeline.push(item);
                }
                other => {
                    let mut item = GuiTimelineItem::new(TimelineKind::System, format!("{other}: {text}"));
                    item.code = Some(other.to_string());
                    self.timeline.push(item);
                }
            }
        }
        self.session_notice = Some(format!("Loaded session {session_id}"));
        self.status_line = format!("SESSION LOADED · {session_id}");
        self.push_system(format!("Loaded session {session_id} ({} entries)", entries.len()));
    }
}

pub fn voice_status_label(s: VoiceStatus) -> &'static str {
    match s { VoiceStatus::Idle=>"IDLE", VoiceStatus::Downloading=>"DOWNLOADING", VoiceStatus::Synthesizing=>"SYNTHESIZING", VoiceStatus::Speaking=>"SPEAKING", VoiceStatus::Error=>"ERROR" }
}
pub fn stt_status_label(s: SttStatus) -> &'static str {
    match s { SttStatus::Idle=>"IDLE", SttStatus::Downloading=>"DOWNLOADING", SttStatus::Listening=>"LISTENING", SttStatus::Transcribing=>"TRANSCRIBING", SttStatus::Error=>"ERROR" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiStatusTone { Neutral, Info, Success, Warning, Error }

fn is_voice_error_code(code: &str) -> bool {
    let c = code.to_lowercase();
    c.starts_with("voice_") || c.starts_with("tts_")
}
fn is_stt_error_code(code: &str) -> bool {
    code.to_lowercase().starts_with("stt_")
}
fn is_recoverable_voice_stt_error(code: &str, recoverable: bool) -> bool {
    recoverable && (is_voice_error_code(code) || is_stt_error_code(code))
}

pub fn canonical_status(state: &GuiWorkbenchState) -> (String, GuiStatusTone) {
    if state.pending_approval.is_some() {
        return ("WAITING FOR APPROVAL".into(), GuiStatusTone::Warning);
    }
    let lower = state.status_line.to_lowercase();
    let is_denied = lower.contains("denied") || lower.contains("approval_denied");
    let is_stopped = lower.contains("stopped") || lower.contains("cancelled");
    let is_cancel = lower.contains("cancel requested") || lower.contains("cancel_requested");
    if is_denied { return ("DENIED".into(), GuiStatusTone::Error); }
    if is_stopped { return ("STOPPED".into(), GuiStatusTone::Error); }
    if is_cancel { return ("CANCEL REQUESTED".into(), GuiStatusTone::Warning); }
    if lower.starts_with("stt · error") || lower.contains("stt error") {
        return ("STT ERROR".into(), GuiStatusTone::Error);
    }
    if lower.starts_with("voice · error") || lower.contains("voice error") || lower.contains("tts error") {
        return ("VOICE ERROR".into(), GuiStatusTone::Error);
    }
    let is_error = lower.starts_with("error") || lower.contains(" failed") || lower.starts_with("failed") || lower.contains("tool error");
    if is_error {
        if lower.contains("stt") { return ("STT ERROR".into(), GuiStatusTone::Error); }
        if lower.contains("voice") || lower.contains("tts") { return ("VOICE ERROR".into(), GuiStatusTone::Error); }
        return ("FAILED".into(), GuiStatusTone::Error);
    }
    if lower.contains("new session requested") { return ("NEW SESSION REQUESTED".into(), GuiStatusTone::Neutral); }
    if lower.contains("allowed") { return (state.status_line.trim().to_uppercase(), GuiStatusTone::Success); }
    if state.turn_active { return ("RUNNING".into(), GuiStatusTone::Info); }
    match state.voice_status {
        VoiceStatus::Downloading => return ("DOWNLOADING".into(), GuiStatusTone::Info),
        VoiceStatus::Synthesizing => return ("SYNTHESIZING".into(), GuiStatusTone::Info),
        VoiceStatus::Speaking => return ("SPEAKING".into(), GuiStatusTone::Info),
        VoiceStatus::Error => return ("VOICE ERROR".into(), GuiStatusTone::Error),
        VoiceStatus::Idle => {}
    }
    match state.stt_status {
        SttStatus::Downloading => return ("DOWNLOADING".into(), GuiStatusTone::Info),
        SttStatus::Listening => return ("LISTENING".into(), GuiStatusTone::Info),
        SttStatus::Transcribing => return ("TRANSCRIBING".into(), GuiStatusTone::Info),
        SttStatus::Error => return ("STT ERROR".into(), GuiStatusTone::Error),
        SttStatus::Idle => {}
    }
    ("READY".into(), GuiStatusTone::Neutral)
}

pub fn normalize_subagent_status(status: &str) -> (&'static str, GuiStatusTone) {
    let s = status.trim().to_lowercase();
    match s.as_str() {
        "running" | "pending" => ("RUNNING", GuiStatusTone::Info),
        "completed" | "done" | "ok" => ("COMPLETED", GuiStatusTone::Success),
        "failed" | "error" => ("FAILED", GuiStatusTone::Error),
        "stopped" | "cancelled" | "canceled" => ("STOPPED", GuiStatusTone::Error),
        _ => ("NOTE", GuiStatusTone::Neutral),
    }
}

pub fn voice_group_label(g: synthcode_voice::catalog::VoiceGroup) -> &'static str {
    match g {
        synthcode_voice::catalog::VoiceGroup::Us => "US",
        synthcode_voice::catalog::VoiceGroup::Uk => "UK",
        synthcode_voice::catalog::VoiceGroup::Character => "Character",
        synthcode_voice::catalog::VoiceGroup::Custom => "Custom",
    }
}
pub fn voice_gender_label(g: synthcode_voice::catalog::VoiceGender) -> &'static str {
    match g {
        synthcode_voice::catalog::VoiceGender::Female => "Female",
        synthcode_voice::catalog::VoiceGender::Male => "Male",
        synthcode_voice::catalog::VoiceGender::Character => "Character",
        synthcode_voice::catalog::VoiceGender::Unspecified => "Unspecified",
    }
}

pub fn touched_files_display(files: &[String], limit: usize) -> (Vec<String>, usize) {
    let shown: Vec<String> = files.iter().take(limit).cloned().collect();
    let more = files.len().saturating_sub(shown.len());
    (shown, more)
}

/// Scroll math for gpui ScrollHandle: offset.y <= 0, max_offset.y >= 0.
pub fn at_scroll_bottom(offset_y: f32, max_y: f32, tolerance: f32) -> bool {
    if max_y <= 0.0 { return true; }
    ((-offset_y) - max_y).abs() <= tolerance
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowState { pub follow_latest: bool, pub stick_to_bottom: bool }

/// Compute follow state after a scroll position observation.
pub fn follow_after_scroll(prev: FollowState, offset_y: f32, max_y: f32, tolerance: f32) -> FollowState {
    let at_bottom = at_scroll_bottom(offset_y, max_y, tolerance);
    if prev.stick_to_bottom {
        if at_bottom || max_y <= 0.0 { FollowState { follow_latest: true, stick_to_bottom: false } }
        else { FollowState { follow_latest: true, stick_to_bottom: true } }
    } else if at_bottom {
        FollowState { follow_latest: true, stick_to_bottom: false }
    } else if max_y > 0.0 {
        FollowState { follow_latest: false, stick_to_bottom: false }
    } else {
        FollowState { follow_latest: true, stick_to_bottom: false }
    }
}


pub fn clamp_palette_selection(selected: usize, len: usize) -> usize {
    if len == 0 { 0 } else { selected.min(len - 1) }
}


#[cfg(test)]
mod tests {
    use super::*;
    use synthcode_channels::{HarnessEvent, TurnStats};

    #[test]
    fn timeline_structured_and_tool_lifecycle_in_place() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::TokenDelta { turn_id: 1, text: "Hello".into() });
        gui.apply_event(&HarnessEvent::ToolRequested { call_id: "c1".into(), tool: "read".into(), summary: "src/lib.rs".into(), diff_preview: None });
        gui.apply_event(&HarnessEvent::TokenDelta { turn_id: 1, text: " world".into() });
        assert_eq!(gui.timeline.len(), 3);
        assert_eq!(gui.timeline[0].kind, TimelineKind::Assistant);
        assert_eq!(gui.timeline[0].text, "Hello");
        assert_eq!(gui.timeline[1].kind, TimelineKind::ToolRunning);
        assert_eq!(gui.timeline[1].call_id.as_deref(), Some("c1"));
        assert_eq!(gui.timeline[2].kind, TimelineKind::Assistant);
        assert_eq!(gui.timeline[2].text, " world");

        gui.apply_event(&HarnessEvent::ToolCompleted { call_id: "c1".into(), ok: true, output_summary: "done".into(), changed_files: vec!["a.rs".into()] });
        assert_eq!(gui.timeline[1].kind, TimelineKind::ToolOk);
        assert_eq!(gui.timeline[1].text, "done");
        assert_eq!(gui.timeline[1].changed_files, vec!["a.rs"]);
    }

    #[test]
    fn orphan_tool_completion_appends_result() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::ToolCompleted { call_id: "orphan".into(), ok: false, output_summary: "boom".into(), changed_files: vec![] });
        assert_eq!(gui.timeline.len(), 1);
        assert_eq!(gui.timeline[0].kind, TimelineKind::ToolError);
        assert_eq!(gui.timeline[0].text, "boom");
    }

    #[test]
    fn approval_sets_pending_and_resolves() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::ApprovalRequired { call_id: "call-1".into(), reason: "shell command".into(), preview: "rm -rf /tmp/x".into() });
        let pending = gui.pending_approval.as_ref().expect("pending");
        assert_eq!(pending.call_id, "call-1");
        assert_eq!(gui.status_line, "WAITING FOR APPROVAL");
        let approval_items = gui.timeline.iter().filter(|i| i.kind == TimelineKind::Approval).count();
        assert_eq!(approval_items, 1);
        gui.apply_event(&HarnessEvent::ApprovalRequired { call_id: "call-1".into(), reason: "shell command".into(), preview: "rm -rf /tmp/x".into() });
        let approval_items2 = gui.timeline.iter().filter(|i| i.kind == TimelineKind::Approval).count();
        assert_eq!(approval_items2, 1);
        gui.resolve_approval("DENIED");
        assert!(gui.pending_approval.is_none());
        let resolved = gui.timeline.iter().find(|i| i.text=="DENIED").unwrap();
        assert_eq!(resolved.kind, TimelineKind::ApprovalDenied);
        assert_eq!(resolved.tag(), "DENIED");
    }

    #[test]
    fn diff_updated_stores_selection_and_does_not_hijack_section() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.active_section = GuiSection::Desk;
        gui.apply_event(&HarnessEvent::DiffUpdated { path: "src/main.rs".into(), unified_diff: "+ok\n-old".into() });
        assert_eq!(gui.active_section, GuiSection::Desk);
        assert_eq!(gui.selected_diff.as_deref(), Some("src/main.rs"));
        assert_eq!(gui.diff_count(), 1);
        gui.apply_event(&HarnessEvent::DiffUpdated { path: "src/lib.rs".into(), unified_diff: "+a".into() });
        assert_eq!(gui.selected_diff.as_deref(), Some("src/main.rs")); // keep existing
        assert_eq!(gui.diff_count(), 2);
    }

    #[test]
    fn diff_stats_and_split_parser_work() {
        let diff = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-old\n+new\n same\n";
        let stats = diff_stats(diff);
        assert_eq!(stats.additions, 1);
        assert_eq!(stats.deletions, 1);
        let rows = split_diff_rows(diff);
        assert!(rows.iter().any(|r| r.kind == SplitDiffKind::Hunk));
        let change = rows.iter().find(|r| r.left=="old" || r.right=="new").unwrap();
        assert_eq!(change.left, "old");
        assert_eq!(change.right, "new");
        assert_eq!(change.kind, SplitDiffKind::Change);
        let ctx = rows.iter().find(|r| r.left=="same" && r.right=="same").unwrap();
        assert_eq!(ctx.kind, SplitDiffKind::Context);
    }

    #[test]
    fn bounded_preview_marks_hidden_lines() {
        let text = (0..20).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n");
        let (out, hidden) = bounded_preview(&text, 5, 10_000);
        assert!(out.contains("line0"));
        assert!(out.contains("+15 more lines"));
        assert_eq!(hidden, 15);
    }

    #[test]
    fn session_clear_resets_transient_state() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.timeline.push(GuiTimelineItem::new(TimelineKind::User, "hi"));
        gui.diffs.insert("a".into(), "+a".into());
        gui.selected_diff = Some("a".into());
        gui.pending_approval = Some(GuiPendingApproval { call_id: "c".into(), reason: "r".into(), preview: "p".into() });
        gui.turn_active = true;
        gui.turn_id = Some(1);
        gui.turn_started_at = Some(Instant::now());
        gui.clear_session();
        assert!(gui.diffs.is_empty());
        assert!(gui.pending_approval.is_none());
        assert!(!gui.turn_active);
        assert!(gui.timeline.iter().any(|i| i.kind==TimelineKind::System && i.text.contains("New session requested")));
        assert_eq!(gui.status_line, "NEW SESSION REQUESTED");
    }

    #[test]
    fn parse_provider_model_and_session_validation() {
        assert_eq!(parse_provider_model("openai/gpt-4.1").unwrap(), ("openai".into(), Some("gpt-4.1".into())));
        assert!(parse_provider_model("bad").is_err());
        assert!(parse_provider_model("/model").is_err());
        assert!(parse_provider_model("prov/").is_err());
        assert_eq!(normalize_session_id("  abc  ").unwrap(), "abc");
        assert!(normalize_session_id("   ").is_err());
    }

    #[test]
    fn command_filter_and_availability() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.active_section = GuiSection::Desk;
        let all = gui_actions(&gui);
        assert!(!all.iter().any(|a| *a == GuiCommandAction::ToggleDiffLayout));
        let filtered = filter_gui_actions(&gui, "provider");
        assert_eq!(filtered, vec![GuiCommandAction::SetProvider]);
        gui.diffs.insert("a.rs".into(), "+a".into());
        let all2 = gui_actions(&gui);
        assert!(all2.iter().any(|a| *a == GuiCommandAction::ToggleDiffLayout));
        gui.diffs.clear();
        gui.active_section = GuiSection::Proofs;
        let all3 = gui_actions(&gui);
        assert!(all3.iter().any(|a| *a == GuiCommandAction::ToggleDiffLayout));
    }

    #[test]
    fn voice_and_stt_state_are_real_and_bounded() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Downloading, voice_id: Some("Zoey".into()), progress: Some(0.25) });
        assert_eq!(gui.voice_status, VoiceStatus::Downloading);
        assert_eq!(gui.voice_progress, Some(0.25));
        gui.apply_event(&HarnessEvent::SttState { status: SttStatus::Listening, partial_text: Some("  hello ".into()), final_text: None });
        assert_eq!(gui.stt_partial.as_deref(), Some("hello"));
        assert_eq!(gui.prompt_text, "");
        gui.apply_event(&HarnessEvent::SttState { status: SttStatus::Idle, partial_text: None, final_text: Some("world".into()) });
        assert_eq!(gui.prompt_text, "world");
        assert!(gui.stt_partial.is_none());
        gui.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Speaking, voice_id: None, progress: None });
        gui.apply_event(&HarnessEvent::AudioChunk { seq: 1, sample_rate: 24000, pcm_i16: vec![16384, -16384] });
        assert!(gui.waveform_rms > 0.4);
        gui.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Idle, voice_id: None, progress: None });
        assert_eq!(gui.waveform_rms, 0.0);
        assert_eq!(gui.voice_progress, None);
    }

    #[test]
    fn turn_finish_and_error_cleanup() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 7 });
        assert!(gui.turn_active);
        assert!(gui.turn_elapsed_secs().is_some());
        gui.apply_event(&HarnessEvent::TurnFinished { turn_id: 7, summary: "ok".into(), stats: TurnStats { tool_calls: 2, duration_ms: 30, ..Default::default() } });
        assert!(!gui.turn_active);
        assert!(gui.pending_approval.is_none());
        let done = gui.timeline.last().unwrap();
        assert_eq!(done.kind, TimelineKind::Done);
        assert!(done.text.contains("2 tool(s)"));

        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 8 });
        gui.apply_event(&HarnessEvent::Error { code: "E".into(), message: "bad".into(), recoverable: false });
        assert!(!gui.turn_active);
        assert!(gui.pending_approval.is_none());
        let err = gui.timeline.last().unwrap();
        assert_eq!(err.kind, TimelineKind::Error);
        assert_eq!(err.code.as_deref(), Some("E"));
    }

    #[test]
    fn mode_cycle_maps_modes() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        assert_eq!(gui.mode, PermissionMode::Ask);
        let p = gui.cycle_mode();
        assert_eq!(p, synthcode_channels::Mode::AutoEdit);
        assert_eq!(gui.mode, PermissionMode::AutoEdit);
        let _ = gui.cycle_mode();
        assert_eq!(gui.mode, PermissionMode::Trusted);
        let _ = gui.cycle_mode();
        assert_eq!(gui.mode, PermissionMode::ReadOnly);
    }

    #[test]
    fn bounded_preview_keeps_long_single_line() {
        let text = "ERROR: ".to_string() + &"x".repeat(200);
        let (out, _hidden) = bounded_preview(&text, 5, 40);
        assert!(out.contains("ERROR:"));
        assert!(out.contains("…"));
    }

    #[test]
    fn diff_stats_ignore_header_like_hunk_content_only_inside_hunk() {
        let diff = "--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n--- keep this deleted line\n+++ keep this added line\n context\n\\ No newline at end of file\n";
        let stats = diff_stats(diff);
        assert_eq!(stats.deletions, 1);
        assert_eq!(stats.additions, 1);
        let rows = split_diff_rows(diff);
        assert!(rows.iter().any(|r| r.kind == SplitDiffKind::Change && r.left == "-- keep this deleted line" && r.right == "++ keep this added line"));
        assert!(rows.iter().any(|r| r.kind == SplitDiffKind::Meta && r.left.contains("No newline")));
    }

    #[test]
    fn canonical_status_maps_real_states() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        assert_eq!(canonical_status(&gui).0, "READY");
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 1 });
        assert_eq!(canonical_status(&gui).0, "RUNNING");
        gui.apply_event(&HarnessEvent::ApprovalRequired { call_id: "c".into(), reason: "r".into(), preview: "p".into() });
        assert_eq!(canonical_status(&gui).0, "WAITING FOR APPROVAL");
        gui.resolve_approval("DENIED");
        assert_eq!(canonical_status(&gui).0, "DENIED");
        gui.status_line = "VOICE · ERROR".into();
        gui.voice_status = VoiceStatus::Error;
        assert_eq!(canonical_status(&gui).0, "VOICE ERROR");
        gui.status_line = "STT · ERROR".into();
        gui.stt_status = SttStatus::Error;
        gui.voice_status = VoiceStatus::Idle;
        assert_eq!(canonical_status(&gui).0, "STT ERROR");
        gui.status_line = "CANCEL REQUESTED".into();
        gui.stt_status = SttStatus::Idle;
        assert_eq!(canonical_status(&gui).0, "CANCEL REQUESTED");
    }

    #[test]
    fn stt_partial_clears_on_idle_or_error() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::SttState { status: SttStatus::Listening, partial_text: Some("hey".into()), final_text: None });
        assert_eq!(gui.stt_partial.as_deref(), Some("hey"));
        gui.apply_event(&HarnessEvent::SttState { status: SttStatus::Idle, partial_text: None, final_text: None });
        assert!(gui.stt_partial.is_none());
    }

    #[test]
    fn lingering_tool_running_is_closed_on_finish() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 1 });
        gui.apply_event(&HarnessEvent::ToolRequested { call_id: "c1".into(), tool: "sh".into(), summary: "ls".into(), diff_preview: None });
        gui.apply_event(&HarnessEvent::TurnFinished { turn_id: 1, summary: "done".into(), stats: TurnStats::default() });
        assert_eq!(gui.timeline[0].kind, TimelineKind::ToolError);
        assert!(gui.timeline[0].text.contains("interrupted"));
    }

    #[test]
    fn new_session_status_is_requested() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.clear_session();
        assert_eq!(gui.status_line, "NEW SESSION REQUESTED");
        assert_eq!(canonical_status(&gui).0, "NEW SESSION REQUESTED");
    }

    #[test]
    fn subagent_helpers_and_touched_files() {
        let (label, tone) = normalize_subagent_status("Running");
        assert_eq!(label, "RUNNING");
        assert_eq!(tone, GuiStatusTone::Info);
        assert_eq!(normalize_subagent_status("DONE").0, "COMPLETED");
        let (s, t) = normalize_subagent_status("stopped");
        assert_eq!(s, "STOPPED");
        assert_eq!(t, GuiStatusTone::Error);
        let (shown, more) = touched_files_display(&["a".into(),"b".into(),"c".into()], 2);
        assert_eq!(shown, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(more, 1);
        assert_eq!(voice_group_label(synthcode_voice::catalog::VoiceGroup::Us), "US");
        assert_eq!(voice_gender_label(synthcode_voice::catalog::VoiceGender::Female), "Female");
    }

    #[test]
    fn scroll_bottom_and_palette_clamp_helpers() {
        assert!(at_scroll_bottom(0.0, 0.0, 1.0));
        assert!(at_scroll_bottom(-100.0, 100.0, 1.0));
        assert!(!at_scroll_bottom(-20.0, 100.0, 1.0));
        assert_eq!(clamp_palette_selection(5, 3), 2);
        assert_eq!(clamp_palette_selection(0, 0), 0);
        let prev = FollowState { follow_latest: true, stick_to_bottom: false };
        let paused = follow_after_scroll(prev, -20.0, 100.0, 2.0);
        assert!(!paused.follow_latest && !paused.stick_to_bottom);
        let resumed = follow_after_scroll(paused, -100.0, 100.0, 2.0);
        assert!(resumed.follow_latest);
        let sticking = FollowState { follow_latest: true, stick_to_bottom: true };
        let still = follow_after_scroll(sticking, -10.0, 100.0, 2.0);
        assert!(still.follow_latest && still.stick_to_bottom);
    }

    #[test]
    fn session_loaded_replays_entries_and_resets_state() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 9 });
        gui.apply_event(&HarnessEvent::ToolRequested { call_id: "c1".into(), tool: "sh".into(), summary: "ls".into(), diff_preview: None });
        gui.diffs.insert("a.rs".into(), "+a".into());
        gui.pending_approval = Some(GuiPendingApproval { call_id: "x".into(), reason: "r".into(), preview: "p".into() });
        gui.apply_event(&HarnessEvent::SessionLoaded {
            session_id: "session-123".into(),
            entries: vec![
                synthcode_channels::SessionEntryPayload { timestamp_secs: 1, kind: "user".into(), text: "hello".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 2, kind: "assistant".into(), text: "hi there".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 3, kind: "tool_call".into(), text: "read src/lib.rs".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 4, kind: "tool_result".into(), text: "ok".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 5, kind: "assistant".into(), text: "   ".into() },
            ],
        });
        assert!(!gui.turn_active);
        assert!(gui.pending_approval.is_none());
        assert!(gui.diffs.is_empty());
        assert_eq!(gui.selected_diff, None);
        assert_eq!(gui.status_line, "SESSION LOADED · session-123");
        assert!(gui.session_notice.as_deref().unwrap().contains("session-123"));
        // replayed entries: user, assistant, tool_call(system), tool_result(system), plus trailing "Loaded session..." system note
        assert!(gui.timeline.iter().any(|i| i.kind == TimelineKind::User && i.text == "hello"));
        assert!(gui.timeline.iter().any(|i| i.kind == TimelineKind::Assistant && i.text == "hi there"));
        assert!(gui.timeline.iter().any(|i| i.kind == TimelineKind::System && i.text.contains("tool call: read src/lib.rs")));
        assert!(gui.timeline.iter().any(|i| i.kind == TimelineKind::System && i.text.contains("tool result: ok")));
        // empty assistant skipped
        assert!(!gui.timeline.iter().any(|i| i.kind == TimelineKind::Assistant && i.text.trim().is_empty()));
    }

    #[test]
    fn mode_and_provider_changed_update_state() {
        let mut gui = GuiWorkbenchState::new(".", "oldp", "oldm");
        gui.apply_event(&HarnessEvent::ModeChanged { mode: synthcode_channels::Mode::AutoEdit });
        assert_eq!(gui.mode, PermissionMode::AutoEdit);
        gui.apply_event(&HarnessEvent::ProviderChanged { provider_id: "openai".into(), model: "gpt-5".into(), has_api_key: Some(true) });
        assert_eq!(gui.provider, "openai");
        assert_eq!(gui.model, "gpt-5");
        assert!(gui.status_line.contains("openai/gpt-5"));
        assert!(gui.status_line.contains("key set"));
    }

    #[test]
    fn provider_key_included_in_set_provider_command() {
        let cmd = build_set_provider_command("openai/gpt-5", "sk-test").expect("command");
        match cmd {
            synthcode_channels::HarnessCommand::SetProvider { provider_id, model, api_key } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model.as_deref(), Some("gpt-5"));
                assert_eq!(api_key.as_deref(), Some("sk-test"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cmd2 = build_set_provider_command("openai/gpt-5", "   ").expect("command");
        match cmd2 {
            synthcode_channels::HarnessCommand::SetProvider { api_key, .. } => {
                assert_eq!(api_key, None);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn recoverable_voice_stt_errors_are_contextual_and_non_disruptive() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 1 });
        gui.apply_event(&HarnessEvent::ToolRequested { call_id: "c1".into(), tool: "sh".into(), summary: "ls".into(), diff_preview: None });
        gui.pending_approval = Some(GuiPendingApproval { call_id: "ap".into(), reason: "r".into(), preview: "p".into() });

        gui.apply_event(&HarnessEvent::Error { code: "voice_not_found".into(), message: "no such voice".into(), recoverable: true });
        assert!(gui.turn_active, "voice error should not end turn");
        assert!(gui.pending_approval.is_some(), "voice error should not clear approval");
        assert_eq!(gui.timeline.iter().filter(|i| i.kind == TimelineKind::ToolRunning).count(), 1, "tool should remain running");
        assert_eq!(gui.status_line, "VOICE · ERROR: no such voice");
        // pending approval still takes precedence in canonical status, but status line is contextual.
        assert_eq!(canonical_status(&gui).0, "WAITING FOR APPROVAL");
        let err = gui.timeline.last().unwrap();
        assert_eq!(err.kind, TimelineKind::Error);
        assert_eq!(err.code.as_deref(), Some("voice_not_found"));
        assert!(err.recoverable);

        gui.apply_event(&HarnessEvent::Error { code: "stt_backend_missing".into(), message: "mic unavailable".into(), recoverable: true });
        assert!(gui.turn_active);
        assert!(gui.pending_approval.is_some());
        assert_eq!(gui.status_line, "STT · ERROR: mic unavailable");
        assert_eq!(canonical_status(&gui).0, "WAITING FOR APPROVAL");

        // without pending approval, canonical status maps to voice/stt error tone
        gui.pending_approval = None;
        gui.status_line = "VOICE · ERROR: no such voice".into();
        assert_eq!(canonical_status(&gui), ("VOICE ERROR".into(), GuiStatusTone::Error));
        gui.status_line = "STT · ERROR: mic unavailable".into();
        assert_eq!(canonical_status(&gui), ("STT ERROR".into(), GuiStatusTone::Error));
    }

    #[test]
    fn voice_state_carries_canonical_voice_and_progress() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.active_voice = "Old".into();
        gui.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Downloading, voice_id: Some("Kokoro-en".into()), progress: Some(0.42) });
        assert_eq!(gui.active_voice, "Kokoro-en");
        assert_eq!(gui.voice_status, VoiceStatus::Downloading);
        assert_eq!(gui.voice_progress, Some(0.42));
        // on successful ready/idle, worker may send canonical voice id
        gui.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Idle, voice_id: Some("Kokoro-en".into()), progress: None });
        assert_eq!(gui.active_voice, "Kokoro-en");
        assert_eq!(gui.voice_progress, None);
    }
}
