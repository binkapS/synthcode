//! Keyboard-first terminal UI over `synthcode-channels` (Apache-2.0).
//!
//! `TuiState` is a pure state reducer that works everywhere (including protocol parity tests).
//! Enable `--features terminal` for the live `ratatui` + `crossterm` renderer.

use std::collections::BTreeMap;
use std::time::Instant;
use synthcode_channels::{HarnessEvent, SttStatus, VoiceStatus};
use synthcode_config::PermissionMode;
use synthcode_voice::catalog::{self, VoiceEntry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineItem {
    pub kind: String,
    pub text: String,
    pub call_id: Option<String>,
    pub tool: Option<String>,
}

impl TimelineItem {
    pub fn new(kind: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            text: text.into(),
            call_id: None,
            tool: None,
        }
    }
    pub fn tool_running(call_id: String, tool: String, summary: String) -> Self {
        Self {
            kind: "tool".to_string(),
            text: format!("[tool_running] {tool}: {summary}"),
            call_id: Some(call_id),
            tool: Some(tool),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentSummary {
    pub id: String,
    pub role: String,
    pub status: String,
    pub summary: String,
    pub touched_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub call_id: String,
    pub reason: String,
    pub preview: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    CommandPalette,
    ProviderInput,
    SessionLoadInput,
    SpeakTextInput,
}

/// Active main-sheet page. `Conversation` is the default timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Conversation,
    Proofs,
    Makers,
    Voices,
    Keybook,
}

#[derive(Debug, Clone)]
pub struct CommandAction {
    pub id: &'static str,
    pub label: &'static str,
    /// Keyboard shortcut (displayed in footer/palette/help).
    pub shortcut: &'static str,
    /// Canonical key name (same as shortcut; kept explicit for the keymap/registry layer).
    pub key: &'static str,
    /// Whether the command is currently available in this state.
    pub available: bool,
}

#[derive(Debug, Clone)]
pub struct CommandPaletteState {
    pub query: String,
    pub selected: usize,
}

impl Default for CommandPaletteState {
    fn default() -> Self {
        Self {
            query: String::new(),
            selected: 0,
        }
    }
}

pub fn command_actions() -> Vec<CommandAction> {
    command_actions_for_state(None)
}

/// Command registry/keymap layer. When `state` is provided, availability reflects
/// real reducer state (spec §4.2: discoverable actions + keymap).
pub fn action_available(state: &TuiState, id: &str) -> bool {
    command_actions_for_state(Some(state)).into_iter().any(|a| a.id == id && a.available)
}

pub fn paste_allowed(state: &TuiState) -> bool {
    if state.pending_approval.is_some() {
        return false;
    }
    matches!(state.input_mode, InputMode::ProviderInput | InputMode::SessionLoadInput | InputMode::SpeakTextInput)
        || (state.input_mode == InputMode::Normal && state.page == Page::Conversation)
}

pub fn approval_key_decision(ch: char, ctrl: bool, alt: bool) -> Option<&'static str> {
    if ctrl || alt { return None; }
    match ch {
        'y' | 'Y' => Some("allow_once"),
        'a' | 'A' => Some("allow_session"),
        'n' | 'N' => Some("deny"),
        _ => None,
    }
}

pub fn esc_closes_overlay_only(state: &TuiState) -> bool {
    state.pending_approval.is_none() && (state.input_mode != InputMode::Normal || state.page != Page::Conversation)
}

pub fn action_blocked_message(state: &TuiState, id: &str) -> String {
    if action_available(state, id) {
        String::new()
    } else if state.turn_active && matches!(id, "new_session" | "load_session" | "undo_last_edit" | "set_provider" | "speak_text" | "cycle_mode") {
        "ERROR: action unavailable while turn is active".to_string()
    } else if state.pending_approval.is_some() && matches!(id, "set_provider" | "speak_text" | "cycle_mode") {
        "ERROR: action unavailable while approval is pending".to_string()
    } else {
        "ERROR: action unavailable".to_string()
    }
}

pub fn command_actions_for_state(state: Option<&TuiState>) -> Vec<CommandAction> {
    let pending = state.and_then(|s| s.pending_approval.as_ref()).is_some();
    let turn_active = state.map(|s| s.turn_active).unwrap_or(false);
    let listening = state
        .map(|s| {
            matches!(
                s.stt_status,
                SttStatus::Listening | SttStatus::Transcribing
            )
        })
        .unwrap_or(false);
    let has_subagent = state.map(|s| s.selected_subagent().is_some()).unwrap_or(false);
    let actions = vec![
        CommandAction { id: "toggle_diff", label: "Open proofs (diff review)", shortcut: "Ctrl+D", key: "Ctrl+D", available: true },
        CommandAction { id: "toggle_voices", label: "Open voices", shortcut: "Ctrl+V", key: "Ctrl+V", available: true },
        CommandAction { id: "toggle_subagents", label: "Open makers / subagents", shortcut: "Ctrl+B", key: "Ctrl+B", available: true },
        CommandAction { id: "cycle_mode", label: "Cycle mode (read-only/ask/auto-edit/trusted)", shortcut: "Ctrl+O", key: "Ctrl+O", available: !pending },
        CommandAction { id: "set_provider", label: "Set provider/model", shortcut: "Ctrl+L", key: "Ctrl+L", available: !pending },
        CommandAction { id: "new_session", label: "New session", shortcut: "Ctrl+N", key: "Ctrl+N", available: !turn_active },
        CommandAction { id: "load_session", label: "Load session by id", shortcut: "Ctrl+G", key: "Ctrl+G", available: !turn_active },
        CommandAction { id: "undo_last_edit", label: "Undo last edit", shortcut: "Ctrl+U", key: "Ctrl+U", available: !turn_active },
        CommandAction { id: "toggle_mute", label: "Toggle voice mute", shortcut: "Ctrl+M", key: "Ctrl+M", available: true },
        CommandAction { id: "speak_text", label: "Speak text (TTS)", shortcut: "Ctrl+T", key: "Ctrl+T", available: !pending },
        CommandAction { id: "toggle_listening", label: if listening { "Stop listening (mic)" } else { "Start listening (mic)" }, shortcut: "Ctrl+Y", key: "Ctrl+Y", available: true },
        CommandAction { id: "cancel_turn", label: "Cancel turn / stop speech", shortcut: "Esc", key: "Esc", available: turn_active || pending || true },
        CommandAction { id: "approve_allow_once", label: "Approve tool once (when pending)", shortcut: "y", key: "y", available: pending },
        CommandAction { id: "approve_allow_session", label: "Approve tool for session (when pending)", shortcut: "a", key: "a", available: pending },
        CommandAction { id: "approve_deny", label: "Deny tool (when pending)", shortcut: "n", key: "n", available: pending },
        CommandAction { id: "history_prev", label: "History previous", shortcut: "Up", key: "Up", available: true },
        CommandAction { id: "history_next", label: "History next", shortcut: "Down", key: "Down", available: true },
        CommandAction { id: "stop_subagent", label: "Stop selected running subagent", shortcut: "Enter (makers)", key: "Enter", available: has_subagent },
        CommandAction { id: "open_keybook", label: "Open keybook / help", shortcut: "F1", key: "F1", available: true },
    ];
    let _ = has_subagent;
    actions
}

pub fn to_channel_mode(mode: PermissionMode) -> synthcode_channels::Mode {
    match mode {
        PermissionMode::ReadOnly => synthcode_channels::Mode::ReadOnly,
        PermissionMode::Ask => synthcode_channels::Mode::Ask,
        PermissionMode::AutoEdit => synthcode_channels::Mode::AutoEdit,
        PermissionMode::Trusted => synthcode_channels::Mode::Trusted,
    }
}

pub fn from_channel_mode(mode: synthcode_channels::Mode) -> PermissionMode {
    match mode {
        synthcode_channels::Mode::ReadOnly => PermissionMode::ReadOnly,
        synthcode_channels::Mode::Ask => PermissionMode::Ask,
        synthcode_channels::Mode::AutoEdit => PermissionMode::AutoEdit,
        synthcode_channels::Mode::Trusted => PermissionMode::Trusted,
    }
}

/// Returns the command(s) emitted by a palette/control action, if any.
/// This is used by controls and tests to keep command emission deterministic.
pub fn commands_for_action(
    state: &TuiState,
    action_id: &str,
) -> Vec<synthcode_channels::HarnessCommand> {
    use synthcode_channels::{HarnessCommand, UndoScope};
    match action_id {
        "cycle_mode" => vec![HarnessCommand::SetMode {
            mode: to_channel_mode(next_mode(state.mode)),
        }],
        "set_provider" => vec![HarnessCommand::SetProvider {
            provider_id: state.provider.clone(),
            model: Some(state.model.clone()),
            api_key: None,
        }],
        "new_session" => vec![HarnessCommand::NewSession],
        "load_session" => {
            if state.session_input.trim().is_empty() {
                Vec::new()
            } else {
                vec![HarnessCommand::LoadSession {
                    session_id: state.session_input.trim().to_string(),
                }]
            }
        }
        "undo_last_edit" => vec![HarnessCommand::Undo {
            scope: UndoScope::LastEdit,
        }],
        "toggle_mute" => vec![HarnessCommand::SetVoice {
            enabled: !state.voice_muted,
            voice_id: Some(state.active_voice.clone()),
            muted: state.voice_muted,
            rate: None,
        }],
        "cancel_turn" => vec![HarnessCommand::CancelTurn, HarnessCommand::StopSpeech],
        "select_voice" => vec![HarnessCommand::SelectVoice {
            voice_id: state.active_voice.clone(),
        }],
        "download_voice" => state
            .voice_catalog
            .get(state.voice_selected)
            .map(|v| {
                vec![HarnessCommand::DownloadVoice {
                    voice_id: v.id.clone(),
                }]
            })
            .unwrap_or_default(),
        "speak_text" => {
            let text = state.speak_input.trim().to_string();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![HarnessCommand::SpeakText { text }]
            }
        }
        "toggle_listening" => {
            if matches!(
                state.stt_status,
                synthcode_channels::SttStatus::Listening | synthcode_channels::SttStatus::Transcribing
            ) {
                vec![HarnessCommand::StopListening]
            } else {
                vec![HarnessCommand::StartListening]
            }
        }
        "stop_subagent" => state
            .selected_subagent()
            .map(|s| {
                vec![HarnessCommand::StopSubagent {
                    subagent_id: s.id.clone(),
                }]
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub fn next_mode(mode: PermissionMode) -> PermissionMode {
    match mode {
        PermissionMode::ReadOnly => PermissionMode::Ask,
        PermissionMode::Ask => PermissionMode::AutoEdit,
        PermissionMode::AutoEdit => PermissionMode::Trusted,
        PermissionMode::Trusted => PermissionMode::ReadOnly,
    }
}

pub fn parse_provider_input(raw: &str) -> Result<(String, String, Option<String>), String> {
    let trimmed = raw.trim();
    let mut parts = trimmed.splitn(3, '/');
    let provider_id = parts.next().unwrap_or("").trim().to_string();
    let model = parts.next().unwrap_or("").trim().to_string();
    let api_key = parts.next().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if provider_id.is_empty() || model.is_empty() {
        return Err("invalid provider/model (use provider_id/model)".to_string());
    }
    Ok((provider_id, model, api_key))
}



#[cfg(any(feature = "terminal", test))]
pub(crate) fn normalize_subagent_status(status: &str) -> (&'static str, &'static str) {
    let s = status.trim().to_lowercase();
    match s.as_str() {
        "running" | "pending" => ("RUNNING", "running"),
        "completed" | "done" | "ok" => ("COMPLETED", "completed"),
        "failed" | "error" => ("FAILED", "failed"),
        "stopped" | "cancelled" | "canceled" => ("STOPPED", "stopped"),
        _ => ("NOTE", "note"),
    }
}

#[cfg(any(feature = "terminal", test))]
pub(crate) fn subagent_is_running(status: &str) -> bool {
    matches!(status.trim().to_lowercase().as_str(), "running" | "pending")
}
fn clamp_cursor_to_boundary(s: &str, cursor: usize) -> usize {
    let mut c = cursor.min(s.len());
    while c > 0 && !s.is_char_boundary(c) {
        c -= 1;
    }
    c
}

fn prev_char_boundary(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor_to_boundary(s, cursor);
    if c == 0 {
        return 0;
    }
    let mut p = c - 1;
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

fn next_char_boundary(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor_to_boundary(s, cursor);
    if c >= s.len() {
        return s.len();
    }
    let mut n = c + 1;
    while n < s.len() && !s.is_char_boundary(n) {
        n += 1;
    }
    n
}

fn line_start(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor_to_boundary(s, cursor);
    s[..c].rfind('\n').map(|i| i + 1).unwrap_or(0)
}

fn line_end(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor_to_boundary(s, cursor);
    s[c..].find('\n').map(|i| c + i).unwrap_or(s.len())
}

#[derive(Debug, Clone)]
pub struct TuiState {
    pub workspace: String,
    pub provider: String,
    pub model: String,
    pub mode: PermissionMode,
    pub show_diff: bool,
    pub show_voices: bool,
    pub show_subagents: bool,
    pub voice_muted: bool,
    pub active_voice: String,
    pub voice_status: VoiceStatus,
    pub stt_status: SttStatus,
    pub stt_partial: Option<String>,
    pub input: String,
    pub input_cursor: usize,
    pub timeline: Vec<TimelineItem>,
    pub diffs: BTreeMap<String, String>,
    pub diff_selected: usize,
    pub diff_scroll: usize,
    pub subagents: BTreeMap<String, SubagentSummary>,
    pub subagent_selected: usize,
    pub pending_approval: Option<PendingApproval>,
    pub voice_catalog: Vec<VoiceEntry>,
    pub voice_selected: usize,
    pub turn_active: bool,
    pub active_tool: Option<String>,
    pub turn_started_at: Option<Instant>,
    pub scroll_offset: usize,
    pub scroll_max: usize,
    pub follow_output: bool,
    pub tick: u64,
    pub status_line: String,
    pub input_mode: InputMode,
    pub command_palette: CommandPaletteState,
    pub provider_input: String,
    pub provider_cursor: usize,
    pub provider_key_input: String,
    pub provider_key_cursor: usize,
    pub session_input: String,
    pub session_cursor: usize,
    pub speak_input: String,
    pub speak_cursor: usize,
    pub input_history: Vec<String>,
    pub history_index: Option<usize>,
    pub history_draft: String,
    pub page: Page,
}

impl TuiState {
    pub fn new(
        workspace: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let mut this = Self {
            workspace: workspace.into(),
            provider: provider.into(),
            model: model.into(),
            mode: PermissionMode::Ask,
            show_diff: false,
            show_voices: false,
            show_subagents: false,
            voice_muted: false,
            active_voice: catalog::DEFAULT_VOICE_ID.to_string(),
            voice_status: VoiceStatus::Idle,
            stt_status: SttStatus::Idle,
            stt_partial: None,
            input: String::new(),
            input_cursor: 0,
            timeline: Vec::new(),
            diffs: BTreeMap::new(),
            diff_selected: 0,
            diff_scroll: 0,
            subagents: BTreeMap::new(),
            subagent_selected: 0,
            pending_approval: None,
            voice_catalog: catalog::builtin_voices(),
            voice_selected: 0,
            turn_active: false,
            active_tool: None,
            turn_started_at: None,
            scroll_offset: 0,
            scroll_max: 0,
            follow_output: true,
            tick: 0,
            status_line: "READY: ready for a task".to_string(),
            input_mode: InputMode::Normal,
            command_palette: CommandPaletteState::default(),
            provider_input: String::new(),
            provider_cursor: 0,
            provider_key_input: String::new(),
            provider_key_cursor: 0,
            session_input: String::new(),
            session_cursor: 0,
            speak_input: String::new(),
            speak_cursor: 0,
            input_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            page: Page::Conversation,
        };
        this.sync_voice_selection();
        this
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { turn_id } => {
                self.status_line = format!("RUNNING: turn {turn_id} in progress");
                self.turn_active = true;
                self.active_tool = None;
                self.turn_started_at = Some(Instant::now());
            }
            HarnessEvent::TokenDelta { text, .. } => {
                if let Some(last) = self.timeline.last_mut() {
                    if last.kind == "assistant" {
                        last.text.push_str(text);
                    } else {
                        self.timeline.push(TimelineItem::new("assistant", text.clone()));
                    }
                } else {
                    self.timeline.push(TimelineItem::new("assistant", text.clone()));
                }
            }
            HarnessEvent::ToolRequested {
                call_id,
                tool,
                summary,
                ..
            } => {
                self.active_tool = Some(tool.clone());
                self.status_line = format!("TOOL RUNNING: {tool}");
                self.timeline.push(TimelineItem::tool_running(
                    call_id.clone(),
                    tool.clone(),
                    summary.clone(),
                ));
            }
            HarnessEvent::ToolCompleted {
                call_id,
                ok,
                output_summary,
                ..
            } => {
                self.active_tool = None;
                let tag = if *ok { "tool_ok" } else { "tool_error" };
                let mut updated = false;
                if let Some(item) = self.timeline.iter_mut().rev().find(|i| {
                    i.kind == "tool"
                        && i.call_id.as_deref() == Some(call_id.as_str())
                        && i.text.starts_with("[tool_running]")
                }) {
                    let tool_name = item.tool.clone().unwrap_or_else(|| "tool".to_string());
                    let prefix = format!("[tool_running] {tool_name}: ");
                    let summary = item
                        .text
                        .strip_prefix(&prefix)
                        .unwrap_or(&item.text)
                        .to_string();
                    item.kind = "tool_result".to_string();
                    item.text = format!("[{tag}] {tool_name}: {summary} -> {output_summary}");
                    updated = true;
                }
                if !updated {
                    // Orphan completion: do not hijack another running tool; append a result item.
                    self.timeline.push(TimelineItem {
                        kind: "tool_result".to_string(),
                        text: format!("[{tag}] {output_summary}"),
                        call_id: Some(call_id.clone()),
                        tool: None,
                    });
                }
                self.status_line = if *ok {
                    format!("TOOL OK: {output_summary}")
                } else {
                    format!("TOOL ERROR: {output_summary}")
                };
            }
            HarnessEvent::SubagentEvent {
                subagent_id,
                role,
                status,
                summary,
                touched_files,
                ..
            } => {
                let entry = self
                    .subagents
                    .entry(subagent_id.clone())
                    .or_insert(SubagentSummary {
                        id: subagent_id.clone(),
                        role: role.clone(),
                        status: status.clone(),
                        summary: summary.clone(),
                        touched_files: Vec::new(),
                    });
                entry.role = role.clone();
                entry.status = status.clone();
                entry.summary = summary.clone();
                if !touched_files.is_empty() {
                    entry.touched_files = touched_files.clone();
                }
                self.sync_subagent_selection();
            }
            HarnessEvent::DiffUpdated { path, unified_diff } => {
                let was_empty = self.diffs.is_empty();
                self.diffs.insert(path.clone(), unified_diff.clone());
                if was_empty {
                    self.diff_selected = 0;
                }
                self.sync_diff_selection();
                // keep legacy behavior: diff event makes diff visible
                self.show_diff = true;
                if self.page == Page::Conversation && self.input_mode == InputMode::Normal {
                    // don't force-switch page; proofs are discoverable via badge/rail.
                }
            }
            HarnessEvent::ApprovalRequired {
                call_id,
                reason,
                preview,
            } => {
                self.status_line = format!("WAITING FOR APPROVAL: {reason}");
                self.pending_approval = Some(PendingApproval {
                    call_id: call_id.clone(),
                    reason: reason.clone(),
                    preview: preview.clone(),
                });
            }
            HarnessEvent::VoiceState {
                status, voice_id, ..
            } => {
                self.voice_status = *status;
                if let Some(v) = voice_id {
                    self.active_voice = v.clone();
                }
                self.sync_voice_selection();
            }
            HarnessEvent::SttState {
                status,
                partial_text,
                final_text,
            } => {
                self.stt_status = *status;
                match status {
                    SttStatus::Idle | SttStatus::Error => {
                        // clear partial on idle/error regardless of payload
                        self.stt_partial = None;
                    }
                    SttStatus::Listening | SttStatus::Transcribing | SttStatus::Downloading => {
                        if let Some(partial) = partial_text {
                            let trimmed = partial.trim();
                            self.stt_partial = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
                        }
                        // keep existing partial if no new partial_text provided while still active
                    }
                }
                if let Some(t) = final_text {
                    let t = t.trim();
                    if !t.is_empty() {
                        if !self.input.is_empty() && !self.input.ends_with(char::is_whitespace) {
                            self.input.push(' ');
                        }
                        self.input.push_str(t);
                        self.input_cursor = self.input.len();
                    }
                    self.stt_partial = None;
                }
                // Final safety: Idle/Error never keep stale partial.
                if matches!(status, SttStatus::Idle | SttStatus::Error) {
                    self.stt_partial = None;
                }
            }
            HarnessEvent::TurnFinished { stats, summary, .. } => {
                self.turn_active = false;
                self.pending_approval = None;
                self.reconcile_running_tools("interrupted before completion");
                let done = format!(
                    "READY: done: {} tool call(s), {} ms",
                    stats.tool_calls, stats.duration_ms
                );
                self.status_line = if summary.trim().is_empty() {
                    done
                } else {
                    format!("{done} · {}", summary.trim())
                };
            }
            HarnessEvent::SessionLoaded { session_id, entries } => {
                self.reset_session_view();
                for e in entries {
                    let text = e.text.trim();
                    if text.is_empty() { continue; }
                    match e.kind.as_str() {
                        "user" => self.timeline.push(TimelineItem::new("user", text.to_string())),
                        "assistant" => self.timeline.push(TimelineItem::new("assistant", text.to_string())),
                        "tool_call" => self.timeline.push(TimelineItem::new("tool", format!("[tool_call] {text}"))),
                        "tool_result" => self.timeline.push(TimelineItem::new("tool_result", format!("[tool_result] {text}"))),
                        other => self.timeline.push(TimelineItem::new("system", format!("[{other}] {text}"))),
                    }
                }
                self.status_line = format!("READY: loaded session {session_id}");
                self.timeline.push(TimelineItem::new("system", format!("Loaded session {session_id} ({} entries)", entries.len())));
            }
            HarnessEvent::ModeChanged { mode } => {
                self.mode = from_channel_mode(*mode);
                self.status_line = format!("READY: mode {:?}", self.mode);
                self.timeline.push(TimelineItem::new("system", format!("Mode changed to {:?}", self.mode)));
            }
            HarnessEvent::ProviderChanged { provider_id, model, has_api_key } => {
                self.provider = provider_id.clone();
                self.model = model.clone();
                let key_note = if *has_api_key == Some(true) { " · key" } else { "" };
                self.status_line = format!("READY: provider {provider_id}/{model}{key_note}");
                self.timeline.push(TimelineItem::new("system", format!("Provider changed to {provider_id}/{model}{key_note}")));
            }
            HarnessEvent::Error {
                code,
                message,
                recoverable,
                ..
            } => {
                let code_l = code.to_lowercase();
                let is_voice = code_l.starts_with("voice_") || code_l.starts_with("tts_");
                let is_stt = code_l.starts_with("stt_");
                let voice_stt_recoverable = *recoverable && (is_voice || is_stt);
                if !voice_stt_recoverable {
                    self.turn_active = false;
                    self.pending_approval = None;
                    self.reconcile_running_tools("interrupted before completion");
                }
                let (label, word) = if voice_stt_recoverable {
                    if is_stt { ("STT · ERROR", "recoverable_error") } else { ("VOICE · ERROR", "recoverable_error") }
                } else if *recoverable {
                    ("RECOVERABLE ERROR", "recoverable_error")
                } else {
                    ("FAILED", "failed")
                };
                self.status_line = format!("{label}: {message}");
                self.timeline.push(TimelineItem::new(
                    "error",
                    format!("[{word}] {message}"),
                ));
            }
            HarnessEvent::AudioChunk { .. } => {}
        }
    }

    pub fn toggle_diff(&mut self) {
        if self.page == Page::Proofs {
            self.page = Page::Conversation;
            self.show_diff = false;
        } else {
            self.page = Page::Proofs;
            self.show_diff = true;
            self.show_voices = false;
            self.show_subagents = false;
            self.sync_diff_selection();
        }
    }

    pub fn toggle_voices_page(&mut self) {
        if self.page == Page::Voices {
            self.page = Page::Conversation;
            self.show_voices = false;
        } else {
            self.page = Page::Voices;
            self.show_voices = true;
            self.show_diff = false;
            self.show_subagents = false;
            self.sync_voice_selection();
        }
    }

    pub fn toggle_makers_page(&mut self) {
        if self.page == Page::Makers {
            self.page = Page::Conversation;
            self.show_subagents = false;
        } else {
            self.page = Page::Makers;
            self.show_subagents = true;
            self.show_diff = false;
            self.show_voices = false;
            self.sync_subagent_selection();
        }
    }

    pub fn toggle_keybook(&mut self) {
        if self.page == Page::Keybook {
            self.page = Page::Conversation;
        } else {
            self.page = Page::Keybook;
            self.show_diff = false;
            self.show_voices = false;
            self.show_subagents = false;
        }
    }

    pub fn toggle_mute(&mut self) {
        self.voice_muted = !self.voice_muted;
    }

    pub fn clear_approval(&mut self) -> Option<PendingApproval> {
        self.pending_approval.take()
    }

    fn reconcile_running_tools(&mut self, reason: &str) {
        for item in &mut self.timeline {
            if item.kind == "tool" && item.text.starts_with("[tool_running]") {
                let tool_name = item.tool.clone().unwrap_or_else(|| "tool".to_string());
                let prefix = format!("[tool_running] {tool_name}: ");
                let summary = item.text.strip_prefix(&prefix).unwrap_or(&item.text).to_string();
                item.kind = "tool_result".to_string();
                item.text = format!("[tool_error] {tool_name}: {summary} -> {reason}");
            }
        }
        self.active_tool = None;
    }

    pub fn cycle_mode(&mut self) -> PermissionMode {
        self.mode = next_mode(self.mode);
        self.mode
    }

    pub fn filtered_commands(&self) -> Vec<CommandAction> {
        let q = self.command_palette.query.trim().to_lowercase();
        command_actions_for_state(Some(self))
            .into_iter()
            .filter(|action| {
                q.is_empty()
                    || action.label.to_lowercase().contains(&q)
                    || action.id.contains(&q)
                    || action.shortcut.to_lowercase().contains(&q)
                    || action.key.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn clamp_palette_selection(&mut self) {
        let count = self.filtered_commands().len();
        if count == 0 {
            self.command_palette.selected = 0;
        } else if self.command_palette.selected >= count {
            self.command_palette.selected = count - 1;
        }
    }

    pub fn open_provider_input(&mut self) {
        self.input_mode = InputMode::ProviderInput;
        self.provider_input = format!("{}/{}", self.provider, self.model);
        self.provider_cursor = self.provider_input.len();
        self.provider_key_input.clear();
        self.provider_key_cursor = 0;
        self.status_line = "SET PROVIDER: enter provider_id/model [key]".to_string();
    }

    pub fn open_session_load_input(&mut self) {
        self.input_mode = InputMode::SessionLoadInput;
        self.session_input.clear();
        self.session_cursor = 0;
        self.status_line = "LOAD SESSION: enter session id".to_string();
    }

    pub fn open_speak_input(&mut self) {
        self.input_mode = InputMode::SpeakTextInput;
        self.speak_input.clear();
        self.speak_cursor = 0;
        self.status_line = "SPEAK: enter text to synthesize".to_string();
    }

    pub fn open_command_palette(&mut self) {
        self.input_mode = InputMode::CommandPalette;
        self.command_palette.query.clear();
        self.command_palette.selected = 0;
    }

    pub fn reset_session_view(&mut self) {
        self.timeline.clear();
        self.diffs.clear();
        self.diff_selected = 0;
        self.diff_scroll = 0;
        self.pending_approval = None;
        self.subagents.clear();
        self.subagent_selected = 0;
        self.scroll_offset = 0;
        self.scroll_max = 0;
        self.follow_output = true;
        self.turn_active = false;
        self.active_tool = None;
        self.turn_started_at = None;
        // keep prompt/input as-is
    }

    pub fn close_overlay(&mut self) {
        self.input_mode = InputMode::Normal;
        self.command_palette.query.clear();
        self.command_palette.selected = 0;
        // Spec: closing an input overlay returns to conversation (preserves prompt text).
        self.page = Page::Conversation;
        self.show_diff = false;
        self.show_voices = false;
        self.show_subagents = false;
    }

    pub fn close_page(&mut self) {
        self.page = Page::Conversation;
        self.show_diff = false;
        self.show_voices = false;
        self.show_subagents = false;
    }

    pub fn push_history(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.input_history.last().is_some_and(|last| last == trimmed) {
            return;
        }
        self.input_history.push(trimmed.to_string());
        if self.input_history.len() > 200 {
            let drop = self.input_history.len() - 200;
            self.input_history.drain(0..drop);
        }
    }

    pub fn history_prev(&mut self) {
        if self.input_history.is_empty() {
            return;
        }
        let next = match self.history_index {
            None => {
                self.history_draft = self.input.clone();
                self.input_history.len().saturating_sub(1)
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(next);
        if let Some(value) = self.input_history.get(next) {
            self.input = value.clone();
            self.input_cursor = self.input.len();
        }
    }

    pub fn history_next(&mut self) {
        let Some(i) = self.history_index else {
            return;
        };
        if i + 1 >= self.input_history.len() {
            self.history_index = None;
            self.input = std::mem::take(&mut self.history_draft);
            self.input_cursor = self.input.len();
            return;
        }
        let next = i + 1;
        self.history_index = Some(next);
        if let Some(value) = self.input_history.get(next) {
            self.input = value.clone();
            self.input_cursor = self.input.len();
        }
    }

    pub fn reset_history_nav(&mut self) {
        self.history_index = None;
        self.history_draft.clear();
    }

    fn current_input_mut(&mut self) -> (&mut String, &mut usize) {
        match self.input_mode {
            InputMode::ProviderInput => (&mut self.provider_input, &mut self.provider_cursor),
            InputMode::SessionLoadInput => (&mut self.session_input, &mut self.session_cursor),
            InputMode::SpeakTextInput => (&mut self.speak_input, &mut self.speak_cursor),
            _ => (&mut self.input, &mut self.input_cursor),
        }
    }

    pub fn input_insert_char(&mut self, ch: char) {
        let (buf, cursor) = self.current_input_mut();
        let c = clamp_cursor_to_boundary(buf, *cursor);
        buf.insert(c, ch);
        *cursor = c + ch.len_utf8();
        if matches!(self.input_mode, InputMode::Normal) {
            self.reset_history_nav();
        }
    }

    pub fn input_insert_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if normalized.is_empty() {
            return;
        }
        let (buf, cursor) = self.current_input_mut();
        let c = clamp_cursor_to_boundary(buf, *cursor);
        buf.insert_str(c, &normalized);
        *cursor = c + normalized.len();
        if matches!(self.input_mode, InputMode::Normal) {
            self.reset_history_nav();
        }
    }

    pub fn input_backspace(&mut self) {
        let (buf, cursor) = self.current_input_mut();
        let c = clamp_cursor_to_boundary(buf, *cursor);
        if c == 0 {
            return;
        }
        let p = prev_char_boundary(buf, c);
        buf.drain(p..c);
        *cursor = p;
        if matches!(self.input_mode, InputMode::Normal) {
            self.reset_history_nav();
        }
    }

    pub fn input_delete(&mut self) {
        let (buf, cursor) = self.current_input_mut();
        let c = clamp_cursor_to_boundary(buf, *cursor);
        if c >= buf.len() {
            return;
        }
        let n = next_char_boundary(buf, c);
        buf.drain(c..n);
        *cursor = c;
        if matches!(self.input_mode, InputMode::Normal) {
            self.reset_history_nav();
        }
    }

    pub fn input_move_left(&mut self) {
        let (buf, cursor) = self.current_input_mut();
        *cursor = prev_char_boundary(buf, *cursor);
    }

    pub fn input_move_right(&mut self) {
        let (buf, cursor) = self.current_input_mut();
        *cursor = next_char_boundary(buf, *cursor);
    }

    pub fn input_move_home(&mut self) {
        let (buf, cursor) = self.current_input_mut();
        *cursor = line_start(buf, *cursor);
    }

    pub fn input_move_end(&mut self) {
        let (buf, cursor) = self.current_input_mut();
        *cursor = line_end(buf, *cursor);
    }

    pub fn input_insert_newline(&mut self) {
        self.input_insert_text("\n");
    }

    pub fn sync_voice_selection(&mut self) {
        if self.voice_catalog.is_empty() {
            self.voice_selected = 0;
            return;
        }
        if let Some(pos) = self
            .voice_catalog
            .iter()
            .position(|v| v.id == self.active_voice)
        {
            self.voice_selected = pos;
        } else if self.voice_selected >= self.voice_catalog.len() {
            self.voice_selected = self.voice_catalog.len() - 1;
        }
    }

    pub fn subagent_ids(&self) -> Vec<String> {
        self.subagents.keys().cloned().collect()
    }

    pub fn sync_subagent_selection(&mut self) {
        let count = self.subagents.len();
        if count == 0 {
            self.subagent_selected = 0;
        } else if self.subagent_selected >= count {
            self.subagent_selected = count - 1;
        }
    }

    pub fn selected_subagent(&self) -> Option<&SubagentSummary> {
        let id = self.subagent_ids().get(self.subagent_selected)?.clone();
        self.subagents.get(&id)
    }

    pub fn diff_paths(&self) -> Vec<String> {
        self.diffs.keys().cloned().collect()
    }

    pub fn sync_diff_selection(&mut self) {
        let count = self.diffs.len();
        if count == 0 {
            self.diff_selected = 0;
            self.diff_scroll = 0;
        } else {
            if self.diff_selected >= count {
                self.diff_selected = count - 1;
            }
        }
    }

    pub fn selected_diff_path(&self) -> Option<String> {
        self.diff_paths().get(self.diff_selected).cloned()
    }

    pub fn selected_diff(&self) -> Option<(&str, &str)> {
        let path = self.selected_diff_path()?;
        self.diffs.get_key_value(&path).map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn diff_counts(diff: &str) -> (usize, usize) {
        let mut add = 0usize;
        let mut del = 0usize;
        for line in diff.lines() {
            if line.starts_with("+++") || line.starts_with("---") || line.starts_with("@@") {
                continue;
            }
            if line.starts_with('+') {
                add += 1;
            } else if line.starts_with('-') {
                del += 1;
            }
        }
        (add, del)
    }

    pub fn diff_max_scroll(total_lines: usize, visible_cap: usize) -> usize {
        let visible = visible_cap.min(total_lines.max(1)).max(1);
        total_lines.saturating_sub(visible)
    }

    pub fn clamp_diff_scroll(&mut self, visible_cap: usize) {
        let total = self.selected_diff().map(|(_, d)| d.lines().count()).unwrap_or(0);
        let max_scroll = Self::diff_max_scroll(total, visible_cap);
        if self.diff_scroll > max_scroll {
            self.diff_scroll = max_scroll;
        }
    }

    pub fn elapsed_label(&self) -> Option<String> {
        let started = self.turn_started_at?;
        if !self.turn_active {
            return None;
        }
        let secs = started.elapsed().as_secs();
        Some(format!("{:02}:{:02}", secs / 60, secs % 60))
    }
}

#[cfg(feature = "terminal")]
pub mod terminal_ui {
    use super::*;
    use crossterm::event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind,
    };
    use crossterm::execute;
    use crossterm::terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
    };
    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Paragraph, Wrap};
    use ratatui::Terminal;
    use std::io;
    use std::time::Duration;
    use synthcode_channels::{ApprovalDecision, FrontendHandle, HarnessCommand, UndoScope};
    use unicode_width::UnicodeWidthStr;

    /// Central Broadsheet theme. All color literals live here only.
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct Theme {
        canvas: Color,
        paper: Color,
        paper_raised: Color,
        paper_sunk: Color,
        ink: Color,
        ink_soft: Color,
        ink_muted: Color,
        ink_faint: Color,
        rule: Color,
        rule_strong: Color,
        accent: Color,
        accent_bright: Color,
        accent_tint: Color,
        info: Color,
        info_tint: Color,
        success: Color,
        success_tint: Color,
        warning: Color,
        warning_tint: Color,
        error: Color,
        error_tint: Color,
        focus: Color,
        accent_text: Color,
    }

    impl Theme {
        fn detect() -> Self {
            let truecolor = std::env::var("COLORTERM")
                .map(|v| {
                    let v = v.to_lowercase();
                    v.contains("truecolor") || v.contains("24bit")
                })
                .unwrap_or(false)
                || std::env::var("TERM").map(|v| {
                    let v = v.to_lowercase();
                    v.contains("direct") || v.contains("truecolor")
                })
                .unwrap_or(false);
            if truecolor {
                Self {
                    canvas: Color::Rgb(0xEF, 0xE8, 0xDA),
                    paper: Color::Rgb(0xFA, 0xF5, 0xEB),
                    paper_raised: Color::Rgb(0xFF, 0xFD, 0xF7),
                    paper_sunk: Color::Rgb(0xE5, 0xDC, 0xCA),
                    ink: Color::Rgb(0x1D, 0x1A, 0x16),
                    ink_soft: Color::Rgb(0x44, 0x3E, 0x36),
                    ink_muted: Color::Rgb(0x6B, 0x62, 0x57),
                    ink_faint: Color::Rgb(0x8E, 0x84, 0x75),
                    rule: Color::Rgb(0xD6, 0xCB, 0xB8),
                    rule_strong: Color::Rgb(0xB3, 0xA5, 0x8E),
                    accent: Color::Rgb(0xAA, 0x3D, 0x21),
                    accent_bright: Color::Rgb(0xC6, 0x4B, 0x2C),
                    accent_tint: Color::Rgb(0xF2, 0xD9, 0xCF),
                    info: Color::Rgb(0x2F, 0x58, 0x74),
                    info_tint: Color::Rgb(0xD9, 0xE4, 0xEC),
                    success: Color::Rgb(0x2F, 0x62, 0x46),
                    success_tint: Color::Rgb(0xD9, 0xE6, 0xDB),
                    warning: Color::Rgb(0x85, 0x58, 0x10),
                    warning_tint: Color::Rgb(0xF2, 0xE4, 0xC7),
                    error: Color::Rgb(0x92, 0x2D, 0x25),
                    error_tint: Color::Rgb(0xF1, 0xD7, 0xD2),
                    focus: Color::Rgb(0x2F, 0x58, 0x74),
                    accent_text: Color::Rgb(0xFF, 0xF8, 0xEE),
                }
            } else {
                // xterm-256 approximations: warm light bg, dark ink, distinct semantics.
                Self {
                    canvas: Color::Indexed(230),
                    paper: Color::Indexed(231),
                    paper_raised: Color::Indexed(15),
                    paper_sunk: Color::Indexed(187),
                    ink: Color::Indexed(234),
                    ink_soft: Color::Indexed(237),
                    ink_muted: Color::Indexed(241),
                    ink_faint: Color::Indexed(245),
                    rule: Color::Indexed(251),
                    rule_strong: Color::Indexed(246),
                    accent: Color::Indexed(130),
                    accent_bright: Color::Indexed(166),
                    accent_tint: Color::Indexed(224),
                    info: Color::Indexed(24),
                    info_tint: Color::Indexed(152),
                    success: Color::Indexed(22),
                    success_tint: Color::Indexed(194),
                    warning: Color::Indexed(136),
                    warning_tint: Color::Indexed(229),
                    error: Color::Indexed(124),
                    error_tint: Color::Indexed(224),
                    focus: Color::Indexed(24),
                    accent_text: Color::Indexed(230),
                }
            }
        }

        fn status_style(&self, token: &str) -> Style {
            let t = token.to_uppercase();
            let c = match t.as_str() {
                "READY" | "NEW SESSION REQUESTED" => self.ink_muted,
                "TOOL OK" | "OK" | "ALLOWED" | "APPROVAL_ALLOWED" | "DONE" => self.success,
                "RUNNING" | "STREAMING" | "TOOL RUNNING" | "SUBAGENT RUNNING" | "LISTENING"
                | "TRANSCRIBING" | "SPEAKING" | "DOWNLOADING" | "SYNTHESIZING" | "CONNECTING"
                | "STT LISTENING" | "STT TRANSCRIBING" | "STT DOWNLOADING" | "VOICE DOWNLOADING"
                | "VOICE SYNTHESIZING" | "VOICE SPEAKING" => self.info,
                "WAITING FOR APPROVAL" | "CANCEL REQUESTED" => self.warning,
                "FAILED" | "ERROR" | "TOOL ERROR" | "DENIED" | "APPROVAL_DENIED" | "VOICE ERROR"
                | "STT ERROR" | "RECOVERABLE ERROR" | "STOPPED" | "CANCELLED" => self.error,
                _ => self.ink_muted,
            };
            Style::default().fg(c)
        }
    }

    fn canonical_status_token(status_line: &str) -> String {
        let lower = status_line.to_lowercase();
        let token = if lower.starts_with("waiting_for_approval") || lower.starts_with("waiting for approval") {
            "WAITING FOR APPROVAL"
        } else if lower.starts_with("cancel_requested") || lower.starts_with("cancel requested") {
            "CANCEL REQUESTED"
        } else if lower.starts_with("tool_running") || lower.starts_with("tool running") {
            "TOOL RUNNING"
        } else if lower.starts_with("tool_ok") || lower.starts_with("tool ok") {
            "TOOL OK"
        } else if lower.starts_with("tool_error") || lower.starts_with("tool error") {
            "TOOL ERROR"
        } else if lower.starts_with("recoverable_error") || lower.starts_with("recoverable error") {
            "RECOVERABLE ERROR"
        } else if lower.starts_with("failed") || lower.starts_with("error") {
            "ERROR"
        } else if lower.starts_with("running") {
            "RUNNING"
        } else if lower.starts_with("streaming") {
            "STREAMING"
        } else if lower.starts_with("voice_error") || lower.starts_with("voice error") {
            "VOICE ERROR"
        } else if lower.starts_with("stt_error") || lower.starts_with("stt error") {
            "STT ERROR"
        } else if lower.starts_with("voice_downloading") || lower.starts_with("voice downloading") {
            "DOWNLOADING"
        } else if lower.starts_with("voice_synthesizing") || lower.starts_with("voice synthesizing") {
            "SYNTHESIZING"
        } else if lower.starts_with("voice_speaking") || lower.starts_with("voice speaking") {
            "SPEAKING"
        } else if lower.starts_with("stt_listening") || lower.starts_with("stt listening") || lower.starts_with("listening") {
            "LISTENING"
        } else if lower.starts_with("stt_transcribing") || lower.starts_with("stt transcribing") || lower.starts_with("transcribing") {
            "TRANSCRIBING"
        } else if lower.starts_with("downloading") {
            "DOWNLOADING"
        } else if lower.starts_with("stopped") || lower.starts_with("cancelled") {
            "STOPPED"
        } else if lower.starts_with("new_session_requested") || lower.starts_with("new session requested") {
            "NEW SESSION REQUESTED"
        } else if lower.starts_with("approval_allowed") || lower.starts_with("approval allowed") || lower.starts_with("allowed") {
            "ALLOWED"
        } else if lower.starts_with("approval_denied") || lower.starts_with("approval denied") || lower.starts_with("denied") {
            "DENIED"
        } else if lower.starts_with("ready") {
            "READY"
        } else {
            "READY"
        };
        token.to_string()
    }

    fn canonical_stt_tag(status: SttStatus) -> &'static str {
        match status {
            SttStatus::Idle => "STT IDLE",
            SttStatus::Downloading => "STT DOWNLOADING",
            SttStatus::Listening => "STT LISTENING",
            SttStatus::Transcribing => "STT TRANSCRIBING",
            SttStatus::Error => "STT ERROR",
        }
    }

    fn canonical_voice_tag(status: VoiceStatus) -> &'static str {
        match status {
            VoiceStatus::Idle => "VOICE IDLE",
            VoiceStatus::Downloading => "VOICE DOWNLOADING",
            VoiceStatus::Synthesizing => "VOICE SYNTHESIZING",
            VoiceStatus::Speaking => "VOICE SPEAKING",
            VoiceStatus::Error => "VOICE ERROR",
        }
    }

    fn mode_label(mode: PermissionMode) -> &'static str {
        match mode {
            PermissionMode::ReadOnly => "READ ONLY",
            PermissionMode::Ask => "ASK",
            PermissionMode::AutoEdit => "AUTO-EDIT",
            PermissionMode::Trusted => "TRUSTED",
        }
    }


    fn truncate_to_width(s: &str, max_width: usize) -> String {
        if UnicodeWidthStr::width(s) <= max_width {
            return s.to_string();
        }
        if max_width == 0 {
            return String::new();
        }
        let mut out = String::new();
        let mut w = 0usize;
        let budget = max_width.saturating_sub(1);
        for ch in s.chars() {
            let cw = UnicodeWidthStr::width(ch.to_string().as_str());
            if w + cw > budget {
                break;
            }
            out.push(ch);
            w += cw;
        }
        out.push('…');
        out
    }

    fn middle_truncate(s: &str, max_width: usize) -> String {
        let w = UnicodeWidthStr::width(s);
        if w <= max_width || max_width < 5 {
            return truncate_to_width(s, max_width);
        }
        let keep = max_width - 1;
        let left = keep / 2;
        let right = keep - left;
        let mut out = String::new();
        let mut used = 0usize;
        for ch in s.chars() {
            let cw = UnicodeWidthStr::width(ch.to_string().as_str());
            if used + cw > left { break; }
            out.push(ch);
            used += cw;
        }
        out.push('…');
        let tail: String = s.chars().rev().take(right * 2).collect::<Vec<_>>().into_iter().rev().collect();
        // collect right side by width
        let mut rev = String::new();
        let mut usedr = 0usize;
        for ch in s.chars().rev() {
            let cw = UnicodeWidthStr::width(ch.to_string().as_str());
            if usedr + cw > right { break; }
            rev.insert(0, ch);
            usedr += cw;
        }
        let _ = tail;
        out.push_str(&rev);
        out
    }


    fn ensure_action_available(state: &mut TuiState, id: &str) -> bool {
        if super::action_available(state, id) {
            true
        } else {
            state.status_line = super::action_blocked_message(state, id);
            false
        }
    }

    fn do_new_session(state: &mut TuiState, handle: &FrontendHandle) {
        if !ensure_action_available(state, "new_session") { return; }
        let _ = handle.cmd_tx.send(HarnessCommand::NewSession);
        state.status_line = "NEW SESSION REQUESTED: requested new session".to_string();
        state.reset_session_view();
    }

    fn do_load_session(state: &mut TuiState) {
        if !ensure_action_available(state, "load_session") { return; }
        state.open_session_load_input();
    }

    fn do_undo_last_edit(state: &mut TuiState, handle: &FrontendHandle) {
        if !ensure_action_available(state, "undo_last_edit") { return; }
        let _ = handle.cmd_tx.send(HarnessCommand::Undo { scope: UndoScope::LastEdit });
        state.status_line = "READY: undo requested".to_string();
    }

    fn do_set_provider(state: &mut TuiState) {
        if !ensure_action_available(state, "set_provider") { return; }
        state.open_provider_input();
    }

    fn do_cycle_mode(state: &mut TuiState, handle: &FrontendHandle) {
        if !ensure_action_available(state, "cycle_mode") { return; }
        let mode = state.cycle_mode();
        let _ = handle.cmd_tx.send(HarnessCommand::SetMode { mode: super::to_channel_mode(mode) });
        state.status_line = format!("READY: mode set: {:?}", state.mode);
    }

    fn do_speak_text(state: &mut TuiState) {
        if !ensure_action_available(state, "speak_text") { return; }
        state.open_speak_input();
    }

    fn dispatch_palette_action(state: &mut TuiState, handle: &FrontendHandle, id: &str) {
        if !super::action_available(state, id) {
            state.status_line = super::action_blocked_message(state, id);
            return;
        }
        match id {
            "toggle_diff" => { state.toggle_diff(); }
            "toggle_voices" => { state.toggle_voices_page(); }
            "toggle_subagents" => { state.toggle_makers_page(); }
            "cycle_mode" => do_cycle_mode(state, handle),
            "set_provider" => do_set_provider(state),
            "new_session" => do_new_session(state, handle),
            "load_session" => do_load_session(state),
            "undo_last_edit" => do_undo_last_edit(state, handle),
            "toggle_mute" => {
                state.toggle_mute();
                let _ = handle.cmd_tx.send(HarnessCommand::SetVoice { enabled: !state.voice_muted, voice_id: Some(state.active_voice.clone()), muted: state.voice_muted, rate: None });
            }
            "speak_text" => do_speak_text(state),
            "toggle_listening" => {
                if matches!(state.stt_status, SttStatus::Listening | SttStatus::Transcribing) {
                    let _ = handle.cmd_tx.send(HarnessCommand::StopListening);
                    state.status_line = "READY: requested stop listening".to_string();
                } else {
                    let _ = handle.cmd_tx.send(HarnessCommand::StartListening);
                    state.status_line = "READY: requested start listening".to_string();
                }
            }
            "cancel_turn" => { send_cancel(handle, state); }
            "open_keybook" => { state.toggle_keybook(); }
            "stop_subagent" => {
                state.sync_subagent_selection();
                if let Some(agent) = state.selected_subagent().cloned() {
                    if super::subagent_is_running(&agent.status) {
                        let _ = handle.cmd_tx.send(HarnessCommand::StopSubagent { subagent_id: agent.id.clone() });
                        state.status_line = format!("READY: requested stop subagent: {}", agent.id);
                    } else {
                        state.status_line = format!("ERROR: subagent {} is not running ({})", agent.id, agent.status);
                    }
                } else {
                    state.status_line = "ERROR: no subagent selected".to_string();
                }
            }
            _ => {}
        }
    }
    fn wrapped_line_count(lines: &[Line<'_>], width: u16) -> usize {
        let width = width.max(1) as usize;
        lines
            .iter()
            .map(|line| {
                let mut row_widths = vec![0usize];
                for span in &line.spans {
                    for (index, part) in span.content.split('\n').enumerate() {
                        if index > 0 {
                            row_widths.push(0);
                        }
                        if let Some(row_width) = row_widths.last_mut() {
                            *row_width += UnicodeWidthStr::width(part);
                        }
                    }
                }
                row_widths
                    .iter()
                    .map(|row_width| (*row_width).max(1).div_ceil(width))
                    .sum::<usize>()
            })
            .sum()
    }

    fn page_name(state: &TuiState) -> &'static str {
        match (&state.input_mode, state.page) {
            (InputMode::CommandPalette, _) => "COMMANDS",
            (InputMode::ProviderInput, _) => "PROVIDER",
            (InputMode::SessionLoadInput, _) => "SESSION",
            (InputMode::SpeakTextInput, _) => "SPEAK",
            (_, Page::Conversation) => "SESSION",
            (_, Page::Proofs) => "PROOFS",
            (_, Page::Makers) => "MAKERS",
            (_, Page::Voices) => "VOICES",
            (_, Page::Keybook) => "KEYBOOK",
        }
    }

    fn approval_keys_lines(width: u16) -> u16 {
        if width < 50 { 2 } else { 1 }
    }


    fn slab_height(state: &TuiState, width: u16) -> u16 {
        if state.pending_approval.is_some() {
            let keys = approval_keys_lines(width);
            // header + reason + preview(min 1) + keys + top rule
            let min_h = 1 + 1 + 1 + keys + 1; // top rule + header+reason+preview+keys
            let desired = 1 + 1 + 1 + 3 + keys; // prefer up to 3 preview lines
            // actual clamp will be by caller too; keep within reasonable range
            desired.max(min_h).clamp(min_h, 9)
        } else {
            match state.input_mode {
                InputMode::ProviderInput | InputMode::SessionLoadInput | InputMode::SpeakTextInput => 4,
                InputMode::CommandPalette => 3,
                InputMode::Normal => {
                    if matches!(state.page, Page::Conversation) {
                        let h = input_height(&state.input, width);
                        (h + 2).clamp(4, 10) // + hint row + top rule
                    } else {
                        3
                    }
                }
            }
        }
    }
    fn input_height(input: &str, width: u16) -> u16 {
        let text_width = width.saturating_sub(6).max(1) as usize; // matches prompt padding/prefix
        let mut rows = 0usize;
        for part in input.split('\n') {
            let w = UnicodeWidthStr::width(part);
            let n = if w == 0 { 1 } else { (w + text_width - 1) / text_width };
            rows += n.max(1);
        }
        rows.clamp(1, 8) as u16
    }

    fn draw_screen(frame: &mut ratatui::Frame, state: &mut TuiState) {
        let theme = Theme::detect();
        let area = frame.area();
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);

        if area.height < 6 || area.width < 20 {
            let msg = Paragraph::new("SYNTHCODE").style(Style::default().fg(theme.ink).bg(theme.canvas));
            frame.render_widget(msg, area);
            return;
        }

        let footer_h = 1u16;
        let masthead_h = if area.height < 10 { 1 } else { 2 };
        let min_body = if state.pending_approval.is_some() { 1 } else { 3 };
        let slab_h = slab_height(state, area.width).min(area.height.saturating_sub(masthead_h + footer_h + min_body));
        let body_h = area.height.saturating_sub(masthead_h + slab_h + footer_h);
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(masthead_h),
                Constraint::Length(body_h),
                Constraint::Length(slab_h),
                Constraint::Length(footer_h),
            ])
            .split(area);

        draw_masthead(frame, rows[0], state, theme);
        draw_body(frame, rows[1], state, theme);
        draw_slab(frame, rows[2], state, theme);
        draw_footer(frame, rows[3], state, theme);
    }

    fn draw_masthead(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.paper)), area);
        let status = canonical_status_token(&state.status_line);
        let mode = mode_label(state.mode);
        if area.height == 0 { return; }
        let row1 = Rect { height: 1, ..area };
        let _left = format!("■ SYNTHCODE / {}", truncate_to_width(&state.workspace, (area.width as usize).saturating_sub(40)));
        let right = format!("{} / {}  [{}]", state.provider, state.model, mode);
        let right_w = UnicodeWidthStr::width(right.as_str()) as u16;
        let left_w = area.width.saturating_sub(right_w + 2);
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(left_w), Constraint::Min(right_w + 1)])
            .split(row1);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("■ ", Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
                Span::styled("SYNTHCODE", Style::default().fg(theme.ink).add_modifier(Modifier::BOLD)),
                Span::styled("  /  ", Style::default().fg(theme.ink_faint)),
                Span::styled(truncate_to_width(&state.workspace, cols[0].width.saturating_sub(16) as usize), Style::default().fg(theme.ink_muted)),
            ])).style(Style::default().bg(theme.paper)),
            cols[0],
        );
        let right_line = Line::from(vec![
            Span::styled(middle_truncate(&format!("{}/{}", state.provider, state.model), cols[1].width.saturating_sub(mode.len() as u16 + 6) as usize), Style::default().fg(theme.ink_soft)),
            Span::styled("  ", Style::default()),
            Span::styled(format!("[{}]", mode), Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
            Span::raw(" "),
        ]);
        frame.render_widget(Paragraph::new(right_line).alignment(Alignment::Right).style(Style::default().bg(theme.paper)), cols[1]);

        if area.height >= 2 {
            let row2 = Rect { y: area.y + 1, height: 1, width: area.width, x: area.x };
            // hairline context strip
            let elapsed = state.elapsed_label().map(|e| format!("  ·  {}", e)).unwrap_or_default();
            let follow = if state.follow_output { "FOLLOW" } else { "PAUSED" };
            let page = page_name(state);
            let mut spans = vec![
                Span::styled("─ ", Style::default().fg(theme.rule_strong)),
                Span::styled(status.clone(), theme.status_style(&status).add_modifier(Modifier::BOLD)),
                Span::styled(elapsed, Style::default().fg(theme.ink_muted)),
                Span::styled("  ·  ", Style::default().fg(theme.rule_strong)),
                Span::styled(page, Style::default().fg(theme.ink_soft)),
                Span::styled("  ·  ", Style::default().fg(theme.rule_strong)),
                Span::styled(follow, Style::default().fg(if state.follow_output { theme.info } else { theme.warning })),
            ];
            if state.pending_approval.is_some() {
                spans.push(Span::styled("  ·  SIGN-OFF REQUIRED", Style::default().fg(theme.warning).add_modifier(Modifier::BOLD)));
            }
            frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.paper)), row2);
        }
    }

    fn draw_body(frame: &mut ratatui::Frame, area: Rect, state: &mut TuiState, theme: Theme) {
        if area.width >= 100 {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(29), Constraint::Min(10)])
                .split(area);
            draw_index_rail(frame, cols[0], state, theme);
            draw_main_sheet(frame, cols[1], state, theme);
        } else {
            draw_main_sheet(frame, area, state, theme);
        }
    }

    fn draw_index_rail(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.paper_sunk)), area);
        // right hairline
        let inner = Rect { width: area.width.saturating_sub(1), ..area };
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(Span::styled(" INDEX", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
        lines.push(Line::from(Span::styled(" ──────────────────────────", Style::default().fg(theme.rule))));
        let active = page_name(state);
        let sections = [
            ("01 SESSION", "SESSION", Page::Conversation),
            ("02 PROOFS", "PROOFS", Page::Proofs),
            ("03 MAKERS", "MAKERS", Page::Makers),
            ("04 VOICES", "VOICES", Page::Voices),
        ];
        for (label, name, _page) in sections {
            let is_active = active == name || (name == "SESSION" && matches!(state.page, Page::Conversation) && state.input_mode == InputMode::Normal);
            let count = match name {
                "PROOFS" => format!(" · {}", state.diffs.len()),
                "MAKERS" => format!(" · {}", state.subagents.len()),
                _ => String::new(),
            };
            let text = format!(" {}{}", label, count);
            let style = if is_active {
                Style::default().fg(theme.paper).bg(theme.ink).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.ink_soft)
            };
            lines.push(Line::from(Span::styled(truncate_to_width(&text, inner.width.saturating_sub(1) as usize), style)));
        }
        lines.push(Line::from(Span::styled(" ──────────────────────────", Style::default().fg(theme.rule))));
        lines.push(Line::from(Span::styled(" CONTEXT", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
        lines.push(Line::from(Span::styled(format!(" {}", truncate_to_width(&state.provider, inner.width.saturating_sub(2) as usize)), Style::default().fg(theme.ink_soft))));
        lines.push(Line::from(Span::styled(format!(" {}", truncate_to_width(&state.model, inner.width.saturating_sub(2) as usize)), Style::default().fg(theme.ink_muted))));
        lines.push(Line::from(Span::styled(format!(" mode: {}", mode_label(state.mode)), Style::default().fg(theme.ink_muted))));
        lines.push(Line::from(Span::styled(format!(" voice: {}", truncate_to_width(&state.active_voice, inner.width.saturating_sub(9) as usize)), Style::default().fg(theme.ink_muted))));
        let mic = match state.stt_status {
            SttStatus::Listening => "mic: listening",
            SttStatus::Transcribing => "mic: transcribing",
            SttStatus::Downloading => "mic: downloading",
            SttStatus::Error => "mic: error",
            SttStatus::Idle => "mic: idle",
        };
        lines.push(Line::from(Span::styled(format!(" {mic}"), Style::default().fg(theme.ink_muted))));
        if area.height > 18 {
            lines.push(Line::from(Span::styled(" ──────────────────────────", Style::default().fg(theme.rule))));
            lines.push(Line::from(Span::styled(" KEYS", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
            for k in [
                " F1 keybook",
                " Ctrl+P commands",
                " Ctrl+D proofs",
                " Ctrl+B makers",
                " Ctrl+V voices",
                " Ctrl+O mode",
                " Ctrl+L provider",
                " Ctrl+G session",
                " Ctrl+U undo",
                " Esc cancel/close",
            ] {
                if (lines.len() as u16) + 1 >= inner.height { break; }
                lines.push(Line::from(Span::styled(k, Style::default().fg(theme.ink_faint))));
            }
        }
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_sunk)), inner);
        // right rule
        for y in area.y..area.y + area.height {
            if let Some(cell) = frame.buffer_mut().cell_mut((area.x + area.width - 1, y)) {
                cell.set_symbol("│").set_fg(theme.rule).set_bg(theme.paper_sunk);
            }
        }
    }

    fn draw_main_sheet(frame: &mut ratatui::Frame, area: Rect, state: &mut TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        match (&state.input_mode, state.page) {
            (InputMode::CommandPalette, _) => draw_command_palette(frame, area, state, theme),
            (_, Page::Proofs) => draw_proofs(frame, area, state, theme),
            (_, Page::Makers) => draw_makers(frame, area, state, theme),
            (_, Page::Voices) => draw_voices(frame, area, state, theme),
            (_, Page::Keybook) => draw_keybook(frame, area, state, theme),
            _ => draw_conversation(frame, area, state, theme),
        }
    }

    fn gutter(kind: &str, text: &str) -> (&'static str, &'static str) {
        match kind {
            "user" => ("YOU", "user"),
            "assistant" => ("SYNTH", "assistant"),
            "tool" => ("TOOL", "tool"),
            "tool_result" => {
                if text.starts_with("[tool_ok]") || text.starts_with("[ok]") {
                    ("OK", "ok")
                } else {
                    ("ERR", "err")
                }
            }
            "approval" => {
                if text.contains("approval_allowed") || text.contains("ALLOW") { ("APRV", "ok") } else { ("APRV", "err") }
            }
            "error" => ("ERR", "err"),
            _ => ("NOTE", "note"),
        }
    }

    fn gutter_style(kind: &str, theme: Theme) -> Style {
        match kind {
            "user" => Style::default().fg(theme.accent).add_modifier(Modifier::BOLD),
            "assistant" => Style::default().fg(theme.info).add_modifier(Modifier::BOLD),
            "tool" => Style::default().fg(theme.info).add_modifier(Modifier::BOLD),
            "ok" => Style::default().fg(theme.success).add_modifier(Modifier::BOLD),
            "err" => Style::default().fg(theme.error).add_modifier(Modifier::BOLD),
            _ => Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD),
        }
    }

    fn body_style(kind: &str, theme: Theme) -> Style {
        match kind {
            "user" => Style::default().fg(theme.ink),
            "assistant" => Style::default().fg(theme.ink),
            "err" => Style::default().fg(theme.ink_soft),
            _ => Style::default().fg(theme.ink_soft),
        }
    }

    fn push_timeline_lines(lines: &mut Vec<Line<'static>>, item: &TimelineItem, theme: Theme, max_body_lines: usize, streaming: bool) {
        let (label, gkind) = gutter(&item.kind, &item.text);
        let gstyle = gutter_style(gkind, theme);
        let bstyle = body_style(gkind, theme);
        let body = item.text.as_str();
        let body = if item.kind == "user" { body.trim_start_matches("> ") } else { body };
        let body_lines: Vec<&str> = body.lines().collect();
        let show = body_lines.len().min(max_body_lines);
        for (i, l) in body_lines.iter().take(show).enumerate() {
            if i == 0 {
                lines.push(Line::from(vec![
                    Span::styled(format!("{label:<5}  "), gstyle),
                    Span::styled((*l).to_string(), bstyle),
                ]));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("       ".to_string(), Style::default()),
                    Span::styled((*l).to_string(), bstyle),
                ]));
            }
        }
        if body_lines.is_empty() {
            lines.push(Line::from(vec![Span::styled(format!("{label:<5}  "), gstyle)]));
        }
        if body_lines.len() > show {
            lines.push(Line::from(vec![
                Span::styled("       ", Style::default()),
                Span::styled(format!("… +{} more lines", body_lines.len() - show), Style::default().fg(theme.ink_muted)),
            ]));
        }
        if streaming {
            if let Some(last) = lines.last_mut() {
                last.spans.push(Span::styled("▍", Style::default().fg(theme.accent)));
            }
        }
        lines.push(Line::from(""));
    }

    fn draw_conversation(frame: &mut ratatui::Frame, area: Rect, state: &mut TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        let mut lines: Vec<Line> = Vec::new();
        if state.timeline.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("WORKBENCH / FIELD NOTES", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("What are we making?", Style::default().fg(theme.ink).add_modifier(Modifier::BOLD))));
            lines.push(Line::from(Span::styled("Describe a task. Synthcode will show its work, ask before risky moves, and keep proofs close by.", Style::default().fg(theme.ink_soft))));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("  1. Enter      send a prompt", Style::default().fg(theme.ink_muted))));
            lines.push(Line::from(Span::styled("  2. Ctrl+P     command index", Style::default().fg(theme.ink_muted))));
            lines.push(Line::from(Span::styled("  3. F1         keybook", Style::default().fg(theme.ink_muted))));
            lines.push(Line::from(Span::styled("  4. Ctrl+D     proofs / diff review", Style::default().fg(theme.ink_muted))));
        } else {
            let last_assistant = state.timeline.iter().rposition(|i| i.kind == "assistant");
            for (idx, item) in state.timeline.iter().enumerate() {
                let streaming = state.turn_active && Some(idx) == last_assistant;
                let max = match item.kind.as_str() {
                    "assistant" | "user" => 200,
                    _ => 16,
                };
                push_timeline_lines(&mut lines, item, theme, max, streaming);
            }
        }
        let inner = area;
        let total_lines = wrapped_line_count(&lines, inner.width.saturating_sub(2));
        state.scroll_max = total_lines.saturating_sub(inner.height as usize);
        if state.follow_output {
            state.scroll_offset = state.scroll_max;
        } else {
            state.scroll_offset = state.scroll_offset.min(state.scroll_max);
        }
        let scroll = state.scroll_offset.min(u16::MAX as usize) as u16;
        let paragraph = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.ink).bg(theme.canvas))
            .scroll((scroll, 0));
        // left margin
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        frame.render_widget(paragraph, padded);
    }

    fn draw_command_palette(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(Span::styled("COMMAND INDEX", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
        lines.push(Line::from(Span::styled("Type to filter. Enter runs. Esc closes.", Style::default().fg(theme.ink_muted))));
        lines.push(Line::from(Span::styled("─".repeat(padded.width.saturating_sub(1) as usize), Style::default().fg(theme.rule))));
        lines.push(Line::from(vec![
            Span::styled("› ", Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)),
            Span::styled(state.command_palette.query.clone(), Style::default().fg(theme.ink)),
            Span::styled("▍", Style::default().fg(theme.accent)),
        ]));
        lines.push(Line::from(""));
        let actions = state.filtered_commands();
        if actions.is_empty() {
            lines.push(Line::from(Span::styled("No matching commands", Style::default().fg(theme.warning))));
        } else {
            let max_rows = (padded.height as usize).saturating_sub(lines.len() + 1).max(1);
            let sel = state.command_palette.selected.min(actions.len().saturating_sub(1));
            let start = if sel >= max_rows { sel + 1 - max_rows } else { 0 };
            let end = (start + max_rows).min(actions.len());
            for (idx, action) in actions.iter().enumerate().take(end).skip(start) {
                let selected = idx == state.command_palette.selected;
                let avail = if action.available { "" } else { " (unavailable)" };
                let label = format!("{}{}", action.label, avail);
                let shortcut = action.shortcut;
                let width = padded.width.saturating_sub(2) as usize;
                let sw = UnicodeWidthStr::width(shortcut);
                let lw = width.saturating_sub(sw + 2);
                let label = truncate_to_width(&label, lw);
                let pad = width.saturating_sub(UnicodeWidthStr::width(label.as_str()) + sw);
                let mut text = String::new();
                text.push_str(&label);
                text.push_str(&" ".repeat(pad));
                text.push_str(shortcut);
                let style = if selected {
                    Style::default().fg(theme.paper).bg(theme.ink).add_modifier(Modifier::BOLD)
                } else if action.available {
                    Style::default().fg(theme.ink_soft)
                } else {
                    Style::default().fg(theme.ink_faint)
                };
                lines.push(Line::from(Span::styled(text, style)));
            }
        }
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.canvas)), padded);
    }

    fn draw_proofs(frame: &mut ratatui::Frame, area: Rect, state: &mut TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        if state.diffs.is_empty() {
            let lines = vec![
                Line::from(Span::styled("PROOFS", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                Line::from(""),
                Line::from(Span::styled("Nothing changed yet.", Style::default().fg(theme.ink))),
                Line::from(Span::styled("When Synthcode edits files, diffs will appear here.", Style::default().fg(theme.ink_muted))),
            ];
            frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.canvas)), padded);
            return;
        }
        state.sync_diff_selection();
        let paths = state.diff_paths();
        let selected = state.diff_selected.min(paths.len().saturating_sub(1));
        let wide = padded.width >= 90;
        if wide {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(28), Constraint::Min(10)])
                .split(padded);
            // file list
            let mut left: Vec<Line> = Vec::new();
            left.push(Line::from(Span::styled("PROOFS / FILES", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
            left.push(Line::from(Span::styled("─".repeat(cols[0].width.saturating_sub(1) as usize), Style::default().fg(theme.rule))));
            for (i, p) in paths.iter().enumerate() {
                let diff = state.diffs.get(p).map(|s| s.as_str()).unwrap_or("");
                let (add, del) = TuiState::diff_counts(diff);
                let name = truncate_to_width(p, cols[0].width.saturating_sub(10) as usize);
                let suffix = format!(" +{} -{}", add, del);
                let style = if i == selected {
                    Style::default().fg(theme.paper).bg(theme.ink).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.ink_soft)
                };
                left.push(Line::from(Span::styled(truncate_to_width(&format!("{name}{suffix}"), cols[0].width.saturating_sub(1) as usize), style)));
            }
            frame.render_widget(Paragraph::new(left).style(Style::default().bg(theme.canvas)), cols[0]);

            let right_area = Rect { x: cols[1].x + 1, width: cols[1].width.saturating_sub(1), ..cols[1] };
            draw_diff_view(frame, right_area, state, theme, &paths, selected);
        } else {
            // stacked
            let top_h = (paths.len() as u16 + 3).min(padded.height / 3).max(3);
            let rows = Layout::default().direction(Direction::Vertical).constraints([Constraint::Length(top_h), Constraint::Min(3)]).split(padded);
            let mut left: Vec<Line> = Vec::new();
            left.push(Line::from(Span::styled("PROOFS / FILES (Up/Down select)", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
            for (i, p) in paths.iter().enumerate() {
                let (add, del) = TuiState::diff_counts(state.diffs.get(p).map(|s| s.as_str()).unwrap_or(""));
                let style = if i == selected { Style::default().fg(theme.paper).bg(theme.ink).add_modifier(Modifier::BOLD) } else { Style::default().fg(theme.ink_soft) };
                left.push(Line::from(Span::styled(truncate_to_width(&format!("{p} +{add} -{del}"), rows[0].width.saturating_sub(1) as usize), style)));
            }
            frame.render_widget(Paragraph::new(left).style(Style::default().bg(theme.canvas)), rows[0]);
            draw_diff_view(frame, rows[1], state, theme, &paths, selected);
        }
    }

    fn draw_diff_view(frame: &mut ratatui::Frame, area: Rect, state: &mut TuiState, theme: Theme, paths: &[String], selected: usize) {
        let mut lines: Vec<Line> = Vec::new();
        if let Some(path) = paths.get(selected) {
            let diff = state.diffs.get(path).map(|s| s.as_str()).unwrap_or("");
            let (add, del) = TuiState::diff_counts(diff);
            lines.push(Line::from(vec![
                Span::styled(truncate_to_width(path, area.width.saturating_sub(18) as usize), Style::default().fg(theme.ink).add_modifier(Modifier::BOLD)),
                Span::styled(format!("  +{add}"), Style::default().fg(theme.success)),
                Span::styled(format!(" -{del}"), Style::default().fg(theme.error)),
            ]));
            lines.push(Line::from(Span::styled("─".repeat(area.width.saturating_sub(1) as usize), Style::default().fg(theme.rule))));
            let all: Vec<&str> = diff.lines().collect();
            let max = 120usize;
            let visible_cap = (area.height as usize).saturating_sub(4).max(3);
            let max_scroll = TuiState::diff_max_scroll(all.len(), visible_cap);
            state.diff_scroll = state.diff_scroll.min(max_scroll);
            let start = state.diff_scroll;
            let end = (start + max).min(all.len());
            for line in all.iter().take(end).skip(start) {
                let (style, prefix, content) = if line.starts_with('+') && !line.starts_with("+++") {
                    (Style::default().fg(theme.success).bg(theme.success_tint), "+", line.strip_prefix('+').unwrap_or(line))
                } else if line.starts_with('-') && !line.starts_with("---") {
                    (Style::default().fg(theme.error).bg(theme.error_tint), "-", line.strip_prefix('-').unwrap_or(line))
                } else if line.starts_with("@@") {
                    let c = line.strip_prefix("@@").unwrap_or(line).trim_start();
                    (Style::default().fg(theme.info), "@", c)
                } else if line.starts_with("+++") || line.starts_with("---") {
                    (Style::default().fg(theme.ink).add_modifier(Modifier::BOLD), "·", *line)
                } else if line.starts_with(' ') {
                    (Style::default().fg(theme.ink_soft), " ", line.strip_prefix(' ').unwrap_or(line))
                } else {
                    (Style::default().fg(theme.ink_soft), " ", *line)
                };
                let shown = truncate_to_width(content, area.width.saturating_sub(3) as usize);
                lines.push(Line::from(vec![Span::styled(format!("{prefix} "), Style::default().fg(style.fg.unwrap_or(theme.ink_muted))), Span::styled(shown, style)]));
            }
            let remaining = all.len().saturating_sub(end);
            if remaining > 0 {
                lines.push(Line::from(Span::styled(format!("… +{remaining} more lines — full diff in state"), Style::default().fg(theme.ink_muted))));
            }
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).style(Style::default().bg(theme.canvas)), area);
    }

    fn draw_makers(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(Span::styled("MAKERS / SUBAGENTS", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
        lines.push(Line::from(Span::styled("Up/Down select. Enter stops a running maker. Esc closes.", Style::default().fg(theme.ink_muted))));
        lines.push(Line::from(Span::styled("─".repeat(padded.width.saturating_sub(1) as usize), Style::default().fg(theme.rule))));
        if state.subagents.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("No delegated work yet.", Style::default().fg(theme.ink))));
        } else {
            let ids = state.subagent_ids();
            let max_rows = (padded.height as usize).saturating_sub(lines.len() + 2).max(1);
            let sel = state.subagent_selected.min(ids.len().saturating_sub(1));
            let start = if sel >= max_rows { sel + 1 - max_rows } else { 0 };
            let end = (start + max_rows).min(ids.len());
            for (idx, id) in ids.iter().enumerate().take(end).skip(start) {
                if let Some(agent) = state.subagents.get(id) {
                    let selected = idx == state.subagent_selected;
                    let (status_tag, status_kind) = super::normalize_subagent_status(&agent.status);
                    let st_style = match status_kind {
                        "running" => theme.status_style("RUNNING"),
                        "completed" => theme.status_style("TOOL OK"),
                        "failed" => theme.status_style("FAILED"),
                        "stopped" => theme.status_style("STOPPED"),
                        _ => Style::default().fg(theme.ink_muted),
                    };
                    let marker = if selected { "▸" } else { " " };
                    let row_style = if selected { Style::default().fg(theme.paper).bg(theme.ink) } else { Style::default().fg(theme.ink_soft) };
                    let head = format!("{marker} {:<16} {:<10} {}", truncate_to_width(&agent.id, 16), truncate_to_width(&agent.role, 10), status_tag);
                    if selected {
                        lines.push(Line::from(Span::styled(truncate_to_width(&head, padded.width.saturating_sub(1) as usize), row_style.add_modifier(Modifier::BOLD))));
                    } else {
                        lines.push(Line::from(vec![
                            Span::styled(format!("{marker} "), Style::default().fg(theme.ink_faint)),
                            Span::styled(truncate_to_width(&agent.id, 16), Style::default().fg(theme.ink).add_modifier(Modifier::BOLD)),
                            Span::styled(format!("  {:<10}", truncate_to_width(&agent.role, 10)), Style::default().fg(theme.ink_muted)),
                            Span::styled(format!("  {status_tag}"), st_style),
                        ]));
                    }
                    let summary = truncate_to_width(&agent.summary, padded.width.saturating_sub(6) as usize);
                    lines.push(Line::from(vec![Span::styled("    ", Style::default()), Span::styled(summary, Style::default().fg(theme.ink_soft))]));
                    if !agent.touched_files.is_empty() {
                        let cap = 6usize;
                        let files = agent.touched_files.iter().take(cap).cloned().collect::<Vec<_>>().join(", ");
                        let more = if agent.touched_files.len() > cap { format!(" +{} more files", agent.touched_files.len() - cap) } else { String::new() };
                        lines.push(Line::from(vec![
                            Span::styled("    files: ", Style::default().fg(theme.ink_muted)),
                            Span::styled(truncate_to_width(&format!("{files}{more}"), padded.width.saturating_sub(12) as usize), Style::default().fg(theme.ink_muted)),
                        ]));
                    }
                    if selected && super::subagent_is_running(&agent.status) {
                        lines.push(Line::from(Span::styled("    Enter: stop this maker", Style::default().fg(theme.warning))));
                    }
                    lines.push(Line::from(""));
                }
            }
        }
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.canvas)), padded);
    }

    fn draw_voices(frame: &mut ratatui::Frame, area: Rect, state: &mut TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        state.sync_voice_selection();
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(Span::styled("VOICES", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
        let stt = canonical_stt_tag(state.stt_status);
        let voice = canonical_voice_tag(state.voice_status);
        lines.push(Line::from(vec![
            Span::styled("active: ", Style::default().fg(theme.ink_muted)),
            Span::styled(state.active_voice.clone(), Style::default().fg(theme.ink).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {voice}  "), theme.status_style(voice)),
            Span::styled(stt.to_string(), theme.status_style(stt)),
            Span::styled(if state.voice_muted { "  muted" } else { "" }, Style::default().fg(theme.warning)),
        ]));
        lines.push(Line::from(Span::styled("Up/Down select. Enter selects. d downloads remote. Esc closes.", Style::default().fg(theme.ink_muted))));
        lines.push(Line::from(Span::styled("─".repeat(padded.width.saturating_sub(1) as usize), Style::default().fg(theme.rule))));
        let max_rows = (padded.height as usize).saturating_sub(lines.len() + 1).max(1);
        let sel = state.voice_selected.min(state.voice_catalog.len().saturating_sub(1));
        let start = if sel >= max_rows { sel + 1 - max_rows } else { 0 };
        let end = (start + max_rows).min(state.voice_catalog.len());
        for (idx, v) in state.voice_catalog.iter().enumerate().take(end).skip(start) {
            let selected = idx == state.voice_selected;
            let active = v.id == state.active_voice;
            let cache = if v.cached { "LOCAL" } else { "REMOTE" };
            let marker = if selected { "▸" } else if active { "●" } else { " " };
            let mut label = format!("{marker} {:<24} {:<8} {:<6} {}", truncate_to_width(&v.id, 24), format!("{:?}", v.group), format!("{:?}", v.gender), cache);
            if active { label.push_str("  [active]"); }
            let style = if selected {
                Style::default().fg(theme.paper).bg(theme.ink).add_modifier(Modifier::BOLD)
            } else if active {
                Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.ink_soft)
            };
            lines.push(Line::from(Span::styled(truncate_to_width(&label, padded.width.saturating_sub(1) as usize), style)));
        }
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.canvas)), padded);
    }

    fn draw_keybook(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.canvas)), area);
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(Span::styled("KEYBOOK", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))));
        lines.push(Line::from(Span::styled("Keyboard reference. Esc closes.", Style::default().fg(theme.ink_muted))));
        lines.push(Line::from(Span::styled("─".repeat(padded.width.saturating_sub(1) as usize), Style::default().fg(theme.rule))));
        let groups: Vec<(&str, Vec<(&str, &str)>)> = vec![
            ("PROMPT", vec![("Enter", "Send prompt"), ("Shift+Enter", "New line"), ("Backspace/Delete", "Edit at cursor"), ("Left/Right/Home/End", "Move cursor"), ("Up/Down", "History (conversation)"), ("Paste", "Paste text (bracketed terminal paste)")]),
            ("NAVIGATION", vec![("PgUp/PgDn", "Scroll transcript"), ("Ctrl+Home/End", "Top/bottom + follow"), ("Mouse wheel", "Scroll transcript"), ("F1", "Keybook"), ("Ctrl+P", "Command index")]),
            ("PAGES", vec![("Ctrl+D", "Proofs / diff review"), ("Ctrl+B", "Makers / subagents"), ("Ctrl+V", "Voices"), ("Esc", "Close page / cancel")]),
            ("WORK", vec![("Ctrl+O", "Cycle mode"), ("Ctrl+L", "Provider/model"), ("Ctrl+N", "New session"), ("Ctrl+G", "Load session"), ("Ctrl+U", "Undo last edit")]),
            ("VOICE", vec![("Ctrl+M", "Mute/unmute"), ("Ctrl+Y", "Mic start/stop"), ("Ctrl+T", "Speak text")]),
            ("APPROVAL", vec![("y", "Allow once"), ("a", "Allow session"), ("n", "Deny"), ("Esc", "Cancel turn (keeps pending until event)")]),
        ];
        let two_col = padded.width >= 84;
        if two_col {
            let col_w = (padded.width / 2).saturating_sub(2) as usize;
            let mut left_col: Vec<Line> = Vec::new();
            let mut right_col: Vec<Line> = Vec::new();
            let (left_groups, right_groups) = groups.split_at(3);
            for (name, items) in left_groups {
                left_col.push(Line::from(Span::styled(name.to_string(), Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))));
                for (k, d) in items { left_col.push(Line::from(vec![Span::styled(format!("{k:<18}"), Style::default().fg(theme.ink)), Span::styled((*d).to_string(), Style::default().fg(theme.ink_muted))])); }
                left_col.push(Line::from(""));
            }
            for (name, items) in right_groups {
                right_col.push(Line::from(Span::styled(name.to_string(), Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))));
                for (k, d) in items { right_col.push(Line::from(vec![Span::styled(format!("{k:<18}"), Style::default().fg(theme.ink)), Span::styled((*d).to_string(), Style::default().fg(theme.ink_muted))])); }
                right_col.push(Line::from(""));
            }
            let rows = left_col.len().max(right_col.len());
            for i in 0..rows {
                let l = left_col.get(i).cloned().unwrap_or_else(|| Line::from(""));
                let r = right_col.get(i).cloned().unwrap_or_else(|| Line::from(""));
                // render as two blocks manually
                let mut spans = l.spans;
                // pad
                let lw: usize = spans.iter().map(|s| UnicodeWidthStr::width(s.content.as_ref())).sum();
                if lw < col_w { spans.push(Span::raw(" ".repeat(col_w - lw))); }
                spans.push(Span::raw("  "));
                spans.extend(r.spans);
                lines.push(Line::from(spans));
            }
        } else {
            for (name, items) in groups {
                lines.push(Line::from(Span::styled(name, Style::default().fg(theme.accent).add_modifier(Modifier::BOLD))));
                for (k, d) in items {
                    lines.push(Line::from(vec![Span::styled(format!("{k:<16} "), Style::default().fg(theme.ink)), Span::styled(d, Style::default().fg(theme.ink_muted))]));
                }
                lines.push(Line::from(""));
            }
        }
        let _ = state; // silence
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.canvas)), padded);
    }

    fn window_single_line(text: &str, cursor: usize, max_width: usize) -> (String, usize) {
        let c = super::clamp_cursor_to_boundary(text, cursor);
        let max_width = max_width.max(4);
        let before = &text[..c];
        let before_w = UnicodeWidthStr::width(before);
        if before_w < max_width.saturating_sub(1) && UnicodeWidthStr::width(text) <= max_width {
            return (text.to_string(), c);
        }
        // keep a window ending near cursor
        // find start so that before[start..] fits
        // compute width from start candidate to cursor
        let target = max_width.saturating_sub(2);
        // naive: advance start while width before cursor from start > target
        let mut s = 0usize;
        while s < c {
            let w = UnicodeWidthStr::width(&text[s..c]);
            if w <= target { break; }
            // advance one char
            let mut n = s + 1;
            while n < text.len() && !text.is_char_boundary(n) { n += 1; }
            s = n;
        }
        // also limit total width from s
        let mut end = text.len();
        let mut w = 0usize;
        for (i,ch) in text[s..].char_indices() {
            let cw = UnicodeWidthStr::width(ch.to_string().as_str());
            if w + cw > max_width { end = s + i; break; }
            w += cw;
            end = s + i + ch.len_utf8();
        }
        (text[s..end].to_string(), c.saturating_sub(s))
    }

    fn render_input_with_caret(text: &str, cursor: usize, style: Style, caret_style: Style) -> Vec<Span<'static>> {
        let c = super::clamp_cursor_to_boundary(text, cursor);
        let (before, after) = text.split_at(c);
        let mut spans = Vec::new();
        if !before.is_empty() {
            spans.push(Span::styled(before.to_string(), style));
        }
        // caret: show next char inverted or a block
        let mut chars = after.chars();
        if let Some(ch) = chars.next() {
            let ch_s = ch.to_string();
            spans.push(Span::styled(ch_s, caret_style));
            let rest: String = chars.collect();
            if !rest.is_empty() {
                spans.push(Span::styled(rest, style));
            }
        } else {
            spans.push(Span::styled(" ".to_string(), caret_style));
        }
        spans
    }

    fn draw_slab(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.paper_raised)), area);
        // top rule
        for x in area.x..area.x + area.width {
            if let Some(cell) = frame.buffer_mut().cell_mut((x, area.y)) {
                cell.set_symbol("─").set_fg(theme.rule_strong).set_bg(theme.paper_raised);
            }
        }
        let inner = Rect { y: area.y + 1, height: area.height.saturating_sub(1), ..area };
        if inner.height == 0 { return; }

        if let Some(pending) = &state.pending_approval {
            draw_approval_band(frame, inner, pending, theme);
            return;
        }

        match state.input_mode {
            InputMode::ProviderInput => {
                let lines = vec![
                    Line::from(Span::styled("PROVIDER / MODEL", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                    Line::from({
                        let mut s = vec![Span::styled("› ", Style::default().fg(theme.accent))];
                        let (wtext, wcursor) = window_single_line(&state.provider_input, state.provider_cursor, inner.width.saturating_sub(4) as usize);
                        s.extend(render_input_with_caret(&wtext, wcursor, Style::default().fg(theme.ink), Style::default().fg(theme.paper).bg(theme.focus)));
                        s
                    }),
                    Line::from(Span::styled("Enter set  ·  Esc cancel  ·  format: provider_id/model", Style::default().fg(theme.ink_muted))),
                ];
                frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
            }
            InputMode::SessionLoadInput => {
                let lines = vec![
                    Line::from(Span::styled("LOAD SESSION", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                    Line::from({
                        let mut s = vec![Span::styled("› ", Style::default().fg(theme.accent))];
                        let (wtext, wcursor) = window_single_line(&state.session_input, state.session_cursor, inner.width.saturating_sub(4) as usize);
                        s.extend(render_input_with_caret(&wtext, wcursor, Style::default().fg(theme.ink), Style::default().fg(theme.paper).bg(theme.focus)));
                        s
                    }),
                    Line::from(Span::styled("Enter load  ·  Esc cancel", Style::default().fg(theme.ink_muted))),
                ];
                frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
            }
            InputMode::SpeakTextInput => {
                let lines = vec![
                    Line::from(Span::styled("SPEAK TEXT", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                    Line::from({
                        let mut s = vec![Span::styled("› ", Style::default().fg(theme.accent))];
                        let (wtext, wcursor) = window_single_line(&state.speak_input, state.speak_cursor, inner.width.saturating_sub(4) as usize);
                        s.extend(render_input_with_caret(&wtext, wcursor, Style::default().fg(theme.ink), Style::default().fg(theme.paper).bg(theme.focus)));
                        s
                    }),
                    Line::from(Span::styled("Enter speak  ·  Esc cancel", Style::default().fg(theme.ink_muted))),
                ];
                frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
            }
            InputMode::CommandPalette => {
                let lines = vec![
                    Line::from(Span::styled("COMMAND INDEX", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                    Line::from(Span::styled("Type to filter  ·  Up/Down select  ·  Enter run  ·  Esc close", Style::default().fg(theme.ink_muted))),
                ];
                frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
            }
            InputMode::Normal => {
                match state.page {
                    Page::Proofs => {
                        let lines = vec![
                            Line::from(Span::styled("PROOFS", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                            Line::from(Span::styled("Up/Down select file  ·  PgUp/PgDn scroll diff  ·  Esc close", Style::default().fg(theme.ink_muted))),
                        ];
                        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
                    }
                    Page::Makers => {
                        let lines = vec![
                            Line::from(Span::styled("MAKERS", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                            Line::from(Span::styled("Up/Down select  ·  Enter stop running maker  ·  Esc close", Style::default().fg(theme.ink_muted))),
                        ];
                        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
                    }
                    Page::Voices => {
                        let lines = vec![
                            Line::from(Span::styled("VOICES", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                            Line::from(Span::styled("Up/Down select  ·  Enter choose  ·  d download  ·  Esc close", Style::default().fg(theme.ink_muted))),
                        ];
                        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
                    }
                    Page::Keybook => {
                        let lines = vec![
                            Line::from(Span::styled("KEYBOOK", Style::default().fg(theme.ink_muted).add_modifier(Modifier::BOLD))),
                            Line::from(Span::styled("Esc close  ·  Ctrl+P commands", Style::default().fg(theme.ink_muted))),
                        ];
                        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner });
                    }
                    Page::Conversation => {
                        draw_prompt(frame, inner, state, theme);
                    }
                }
            }
        }
    }

    fn draw_approval_band(frame: &mut ratatui::Frame, area: Rect, pending: &PendingApproval, theme: Theme) {
        frame.render_widget(Block::default().style(Style::default().bg(theme.warning_tint)), area);
        let inner = Rect { x: area.x + 1, width: area.width.saturating_sub(2), y: area.y, height: area.height };
        let keys_lines = approval_keys_lines(inner.width);
        let fixed = 2usize + keys_lines as usize; // header + reason + keys
        let budget = (area.height as usize).saturating_sub(fixed).clamp(1, 4);
        let total_preview = pending.preview.lines().count();
        let mut lines: Vec<Line> = Vec::new();
        lines.push(Line::from(vec![
            Span::styled("SIGN-OFF REQUIRED", Style::default().fg(theme.warning).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  call {}", truncate_to_width(&pending.call_id, inner.width.saturating_sub(20) as usize)), Style::default().fg(theme.ink_muted)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("Reason: ", Style::default().fg(theme.ink_muted)),
            Span::styled(truncate_to_width(&pending.reason, inner.width.saturating_sub(9) as usize), Style::default().fg(theme.ink)),
        ]));

        // preview budget includes marker when truncated
        let marker_needed = total_preview > budget;
        let (show_lines, show_marker) = if marker_needed {
            if budget <= 1 { (0usize, true) } else { (budget - 1, true) }
        } else {
            (total_preview.min(budget), false)
        };
        let mut shown = 0usize;
        for (i, pl) in pending.preview.lines().enumerate() {
            if shown >= show_lines { break; }
            let label = if i == 0 { "Preview: " } else { "         " };
            lines.push(Line::from(vec![
                Span::styled(label, Style::default().fg(theme.ink_muted)),
                Span::styled(truncate_to_width(pl, inner.width.saturating_sub(10) as usize), Style::default().fg(theme.ink_soft)),
            ]));
            shown += 1;
        }
        if show_marker {
            let remaining = total_preview.saturating_sub(shown);
            let label = if shown == 0 { "Preview: " } else { "         " };
            lines.push(Line::from(vec![
                Span::styled(label, Style::default().fg(theme.ink_muted)),
                Span::styled(truncate_to_width(&format!("+{remaining} more lines"), inner.width.saturating_sub(10) as usize), Style::default().fg(theme.ink_muted)),
            ]));
        } else if shown == 0 {
            // no preview lines available but budget gave none; show empty preview marker minimally
            lines.push(Line::from(vec![Span::styled("Preview: ", Style::default().fg(theme.ink_muted)), Span::styled("(hidden)", Style::default().fg(theme.ink_muted))]));
        }

        if keys_lines == 1 {
            lines.push(Line::from(vec![
                Span::styled("Y", Style::default().fg(theme.success).add_modifier(Modifier::BOLD)),
                Span::styled(" Allow once   ", Style::default().fg(theme.ink)),
                Span::styled("A", Style::default().fg(theme.success).add_modifier(Modifier::BOLD)),
                Span::styled(" Allow session   ", Style::default().fg(theme.ink)),
                Span::styled("N", Style::default().fg(theme.error).add_modifier(Modifier::BOLD)),
                Span::styled(" Deny", Style::default().fg(theme.ink)),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled("Y", Style::default().fg(theme.success).add_modifier(Modifier::BOLD)),
                Span::styled(" Allow once  ", Style::default().fg(theme.ink)),
                Span::styled("A", Style::default().fg(theme.success).add_modifier(Modifier::BOLD)),
                Span::styled(" Allow session", Style::default().fg(theme.ink)),
            ]));
            lines.push(Line::from(vec![
                Span::styled("N", Style::default().fg(theme.error).add_modifier(Modifier::BOLD)),
                Span::styled(" Deny", Style::default().fg(theme.ink)),
            ]));
        }
        // Render only as many lines as fit, but budget should guarantee keys fit.
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.warning_tint)), inner);
    }
    fn wrapped_input_lines(text: &str, cursor: usize, width: usize) -> (Vec<(String, Option<usize>)>, usize) {
        // Returns visual lines as (text, Some(cursor_col_bytes)) for the cursor line, and the cursor visual row index.
        let width = width.max(1);
        let cursor = super::clamp_cursor_to_boundary(text, cursor);
        let mut rows: Vec<(String, Option<usize>)> = Vec::new();
        let mut cur_row = 0usize;
        // iterate by logical lines, then soft wrap
        let mut byte_pos = 0usize;
        let parts: Vec<&str> = text.split('\n').collect();
        for (li, part) in parts.iter().enumerate() {
            let line_start = byte_pos;
            let line_end = line_start + part.len();
            let mut col = 0usize;
            let mut row_text = String::new();
            let mut row_start_col = 0usize;
            let _cursor_in_this_logical = cursor >= line_start && cursor <= line_end;
            let mut row_cursor: Option<usize> = None;
            let chars: Vec<(usize, char)> = part.char_indices().collect();
            if chars.is_empty() {
                let mut rc = None;
                if cursor == line_start {
                    rc = Some(0usize);
                    cur_row = rows.len();
                }
                rows.push((String::new(), rc));
            } else {
                let mut i = 0usize;
                while i < chars.len() {
                    let (b, ch) = chars[i];
                    let ch_w = UnicodeWidthStr::width(ch.to_string().as_str()).max(1);
                    let abs_byte = line_start + b;
                    // place cursor before this char if matches
                    if cursor == abs_byte {
                        row_cursor = Some(row_text.len());
                        cur_row = rows.len();
                    }
                    if col + ch_w > width && !row_text.is_empty() {
                        rows.push((row_text.clone(), row_cursor.take()));
                        row_text.clear();
                        col = 0;
                        row_start_col = i;
                        // if cursor was at this char, it belongs to new row
                        if cursor == abs_byte {
                            row_cursor = Some(0);
                            cur_row = rows.len();
                        }
                    }
                    row_text.push(ch);
                    col += ch_w;
                    i += 1;
                }
                // cursor at end of logical line
                if cursor == line_end {
                    // may need to wrap cursor to next visual row if exactly full
                    if col >= width && !row_text.is_empty() {
                        rows.push((row_text.clone(), row_cursor.take()));
                        row_text.clear();
                        row_cursor = Some(0);
                        cur_row = rows.len();
                        rows.push((String::new(), row_cursor.take()));
                    } else {
                        row_cursor = Some(row_text.len());
                        cur_row = rows.len();
                        rows.push((row_text.clone(), row_cursor.take()));
                    }
                } else {
                    rows.push((row_text.clone(), row_cursor.take()));
                }
            }
            byte_pos = line_end + 1; // +\n
            let _ = (li, _cursor_in_this_logical, row_start_col);
        }
        if rows.is_empty() {
            rows.push((String::new(), Some(0)));
            cur_row = 0;
        }
        // ensure cursor row is marked
        if !rows.iter().any(|(_, c)| c.is_some()) {
            if let Some(last) = rows.last_mut() {
                last.1 = Some(last.0.len());
                cur_row = rows.len() - 1;
            }
        } else {
            for (idx, (_, c)) in rows.iter().enumerate() { if c.is_some() { cur_row = idx; break; } }
        }
        (rows, cur_row)
    }

    fn render_wrapped_input(text: &str, cursor: usize, area: Rect, theme: Theme, prompt_prefix: &str, cont_prefix: &str, placeholder: &str) -> Vec<Line<'static>> {
        let width = area.width.saturating_sub(UnicodeWidthStr::width(prompt_prefix) as u16).max(1) as usize;
        if text.is_empty() {
            return vec![Line::from(vec![
                Span::styled(prompt_prefix.to_string(), Style::default().fg(theme.accent)),
                Span::styled(" ", Style::default().fg(theme.paper).bg(theme.focus)),
                Span::styled(placeholder.to_string(), Style::default().fg(theme.ink_faint)),
            ])];
        }
        let (rows, cur_row) = wrapped_input_lines(text, cursor, width);
        let avail = area.height as usize;
        let max_rows = avail.max(1);
        let start = if cur_row >= max_rows { cur_row + 1 - max_rows } else { 0 };
        let end = (start + max_rows).min(rows.len());
        let mut out = Vec::new();
        for (i, (row_text, row_cursor)) in rows.iter().enumerate().take(end).skip(start) {
            let prefix = if i == 0 { prompt_prefix } else { cont_prefix };
            let mut spans = vec![Span::styled(prefix.to_string(), Style::default().fg(theme.accent))];
            if let Some(c) = row_cursor {
                let c = (*c).min(row_text.len());
                let (before, after) = row_text.split_at(c);
                if !before.is_empty() { spans.push(Span::styled(before.to_string(), Style::default().fg(theme.ink))); }
                let mut chars = after.chars();
                if let Some(ch) = chars.next() {
                    spans.push(Span::styled(ch.to_string(), Style::default().fg(theme.paper).bg(theme.focus)));
                    let rest: String = chars.collect();
                    if !rest.is_empty() { spans.push(Span::styled(rest, Style::default().fg(theme.ink))); }
                } else {
                    spans.push(Span::styled(" ".to_string(), Style::default().fg(theme.paper).bg(theme.focus)));
                }
            } else {
                spans.push(Span::styled(row_text.clone(), Style::default().fg(theme.ink)));
            }
            out.push(Line::from(spans));
        }
        out
    }

    fn draw_prompt(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        let hint = "Enter send · Shift+Enter line · Ctrl+P commands · F1 keybook";
        let padded = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
        let input_area = Rect { height: padded.height.saturating_sub(1), ..padded };
        let mut lines = render_wrapped_input(
            &state.input,
            state.input_cursor,
            input_area,
            theme,
            "› ",
            "  ",
            "Describe a task, ask a question, or press Ctrl+P for commands",
        );
        let max_input = input_area.height as usize;
        if lines.len() > max_input { lines.truncate(max_input); }
        lines.push(Line::from(Span::styled(
            truncate_to_width(hint, padded.width.saturating_sub(1) as usize),
            Style::default().fg(theme.ink_muted),
        )));
        frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.paper_raised)), padded);
    }

    fn draw_footer(frame: &mut ratatui::Frame, area: Rect, state: &TuiState, theme: Theme) {
        let status = canonical_status_token(&state.status_line);
        let stt = canonical_stt_tag(state.stt_status);
        let voice = canonical_voice_tag(state.voice_status);
        let page = page_name(state);
        let pos = if state.scroll_max > 0 {
            format!("ln {}/{}", state.scroll_offset.saturating_add(1), state.scroll_max + 1)
        } else {
            "ln 1/1".to_string()
        };
        let narrow = area.width < 72;
        let very_narrow = area.width < 56;
        let mut spans: Vec<Span> = vec![
            Span::styled(" ", Style::default()),
            Span::styled(status.clone(), theme.status_style(&status).add_modifier(Modifier::BOLD)),
        ];

        let mut right: Vec<Span> = Vec::new();
        if !very_narrow {
            right.push(Span::styled(stt.to_string(), theme.status_style(stt)));
            right.push(Span::styled("  ", Style::default()));
            right.push(Span::styled(voice.to_string(), theme.status_style(voice)));
            right.push(Span::styled("  ", Style::default()));
        } else {
            right.push(Span::styled(stt.to_string(), theme.status_style(stt)));
            right.push(Span::styled(" ", Style::default()));
        }
        if !narrow {
            right.push(Span::styled(pos.clone(), Style::default().fg(theme.ink_faint)));
            right.push(Span::styled("  ", Style::default()));
        }
        right.push(Span::styled(page.to_string(), Style::default().fg(theme.ink_muted)));
        if let Some(partial) = &state.stt_partial {
            if !narrow {
                right.push(Span::styled(format!("  {}", truncate_to_width(partial, 18)), Style::default().fg(theme.info)));
            }
        }

        let left_fixed: usize = 1 + UnicodeWidthStr::width(status.as_str());
        let right_w: usize = right.iter().map(|sp| UnicodeWidthStr::width(sp.content.as_ref())).sum();
        let avail = (area.width as usize).saturating_sub(left_fixed + right_w + 2);
        if avail > 6 && !very_narrow {
            let msg = truncate_to_width(&state.status_line, avail);
            spans.push(Span::styled("  ", Style::default()));
            spans.push(Span::styled(msg, Style::default().fg(theme.ink_muted)));
        }
        let left_w: usize = spans.iter().map(|sp| UnicodeWidthStr::width(sp.content.as_ref())).sum();
        let pad = (area.width as usize).saturating_sub(left_w + right_w);
        spans.push(Span::styled(" ".repeat(pad), Style::default()));
        spans.extend(right);
        frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.canvas)), area);
    }

    fn send_cancel(handle: &FrontendHandle, state: &mut TuiState) {
        let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
        let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
        state.status_line = "CANCEL REQUESTED: turn cancel + speech stop requested (Ctrl+C to quit)".to_string();
    }

    fn submit_prompt(state: &mut TuiState, handle: &FrontendHandle) {
        let text = std::mem::take(&mut state.input);
        state.input_cursor = 0;
        if !text.trim().is_empty() {
            state.push_history(&text);
            state.reset_history_nav();
            state.timeline.push(TimelineItem::new("user", format!("> {text}")));
            let _ = handle.cmd_tx.send(HarnessCommand::SubmitPrompt {
                text,
                attachments: Vec::new(),
                mode: None,
            });
            state.follow_output = true;
        }
    }

    fn apply_approval_key(state: &mut TuiState, handle: &FrontendHandle, decision: ApprovalDecision, label: &str) {
        if let Some(p) = state.clear_approval() {
            let status = match &decision {
                ApprovalDecision::Deny { .. } => format!("approval_denied: {label} ({})", p.call_id),
                _ => format!("approval_allowed: {label} ({})", p.call_id),
            };
            state.status_line = status;
            let tag = match &decision {
                ApprovalDecision::Deny { .. } => "approval_denied",
                _ => "approval_allowed",
            };
            state.timeline.push(TimelineItem::new("approval", format!("[{tag}] {label} call_id={} reason={}", p.call_id, p.reason)));
            let _ = handle.cmd_tx.send(HarnessCommand::ApproveToolCall { call_id: p.call_id, decision });
        }
    }

    pub fn run_interactive(state: &mut TuiState, handle: &FrontendHandle) -> io::Result<()> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        let res = (|| -> io::Result<()> {
            loop {
                state.tick = state.tick.wrapping_add(1);
                while let Ok(evt) = handle.event_rx.try_recv() {
                    state.apply_event(&evt);
                }

                terminal.draw(|frame| draw_screen(frame, state))?;

                if event::poll(Duration::from_millis(80))? {
                    match event::read()? {
                        Event::Paste(text) => {
                            if super::paste_allowed(state) {
                                state.input_insert_text(&text);
                            }
                        }
                        Event::Mouse(mouse) => match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                state.follow_output = false;
                                state.scroll_offset = state.scroll_offset.saturating_sub(3);
                            }
                            MouseEventKind::ScrollDown => {
                                state.scroll_offset = (state.scroll_offset + 3).min(state.scroll_max);
                                state.follow_output = state.scroll_offset >= state.scroll_max;
                            }
                            _ => {}
                        },
                        Event::Key(key) if key.kind == KeyEventKind::Press => {
                            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                            let shift = key.modifiers.contains(KeyModifiers::SHIFT);

                            // Global Ctrl+C exits
                            if ctrl && matches!(key.code, KeyCode::Char('c')) {
                                let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                                let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                                state.status_line = "stopped: exiting TUI".to_string();
                                break;
                            }

                            // Approval pending: only y/a/n/esc/ctrl+c handled
                            if state.pending_approval.is_some() {
                                let alt = key.modifiers.contains(KeyModifiers::ALT);
                                let no_ctrl_alt = !ctrl && !alt;
                                match key.code {
                                    KeyCode::Char('y') | KeyCode::Char('Y') if no_ctrl_alt => { apply_approval_key(state, handle, ApprovalDecision::AllowOnce, "allow_once"); continue; }
                                    KeyCode::Char('a') | KeyCode::Char('A') if no_ctrl_alt => { apply_approval_key(state, handle, ApprovalDecision::AllowSession, "allow_session"); continue; }
                                    KeyCode::Char('n') | KeyCode::Char('N') if no_ctrl_alt => { apply_approval_key(state, handle, ApprovalDecision::Deny { reason: "denied in TUI".to_string() }, "deny"); continue; }
                                    KeyCode::Esc => { send_cancel(handle, state); continue; }
                                    _ => { continue; } // ignore other typing while pending
                                }
                            }

                            // Overlay/input modes
                            match state.input_mode {
                                InputMode::CommandPalette => match key.code {
                                    KeyCode::Esc => state.close_overlay(),
                                    KeyCode::Up => {
                                        let count = state.filtered_commands().len();
                                        if count > 0 { state.command_palette.selected = state.command_palette.selected.saturating_sub(1); }
                                    }
                                    KeyCode::Down => {
                                        let count = state.filtered_commands().len();
                                        if count > 0 { state.command_palette.selected = (state.command_palette.selected + 1).min(count - 1); }
                                    }
                                    KeyCode::Backspace => { state.command_palette.query.pop(); state.command_palette.selected = 0; state.clamp_palette_selection(); }
                                    KeyCode::Enter => {
                                        let actions = state.filtered_commands();
                                        if let Some(action) = actions.get(state.command_palette.selected) {
                                            if !action.available {
                                                state.status_line = format!("ERROR: action unavailable: {}", action.label);
                                            } else {
                                                let id = action.id;
                                                state.close_overlay();
                                                dispatch_palette_action(state, handle, id);
                                            }
                                        } else {
                                            state.close_overlay();
                                        }
                                    }
                                    KeyCode::Char(ch) if !ctrl => { state.command_palette.query.push(ch); state.command_palette.selected = 0; state.clamp_palette_selection(); }
                                    KeyCode::Char('p') if ctrl => state.close_overlay(),
                                    _ => {}
                                },
                                InputMode::ProviderInput => match key.code {
                                    KeyCode::Esc => { state.close_overlay(); state.status_line = "provider/model unchanged".to_string(); }
                                    KeyCode::Backspace => state.input_backspace(),
                                    KeyCode::Delete => state.input_delete(),
                                    KeyCode::Left => state.input_move_left(),
                                    KeyCode::Right => state.input_move_right(),
                                    KeyCode::Home => state.input_move_home(),
                                    KeyCode::End => state.input_move_end(),
                                    KeyCode::Enter => {
                                        let raw = state.provider_input.trim().to_string();
                                        match parse_provider_input(&raw) {
                                            Ok((provider_id, model, api_key)) => {
                                                state.provider = provider_id.clone();
                                                state.model = model.clone();
                                                let _ = handle.cmd_tx.send(HarnessCommand::SetProvider {
                                                    provider_id,
                                                    model: Some(model),
                                                    api_key,
                                                });
                                                state.status_line = format!("READY: provider set: {}/{}", state.provider, state.model);
                                                state.close_overlay();
                                            }
                                            Err(e) => {
                                                state.status_line = format!("ERROR: {e}");
                                            }
                                        }
                                    }
                                    KeyCode::Char(ch) if !ctrl => state.input_insert_char(ch),
                                    _ => {}
                                },
                                InputMode::SessionLoadInput => match key.code {
                                    KeyCode::Esc => { state.close_overlay(); state.status_line = "READY: session load cancelled".to_string(); }
                                    KeyCode::Backspace => state.input_backspace(),
                                    KeyCode::Delete => state.input_delete(),
                                    KeyCode::Left => state.input_move_left(),
                                    KeyCode::Right => state.input_move_right(),
                                    KeyCode::Home => state.input_move_home(),
                                    KeyCode::End => state.input_move_end(),
                                    KeyCode::Enter => {
                                        let session_id = state.session_input.trim().to_string();
                                        if session_id.is_empty() {
                                            state.status_line = "ERROR: session id required".to_string();
                                        } else {
                                            let _ = handle.cmd_tx.send(HarnessCommand::LoadSession { session_id: session_id.clone() });
                                            state.status_line = format!("READY: requested session load: {session_id}");
                                            state.close_overlay();
                                        }
                                    }
                                    KeyCode::Char(ch) if !ctrl => state.input_insert_char(ch),
                                    _ => {}
                                },
                                InputMode::SpeakTextInput => match key.code {
                                    KeyCode::Esc => { state.close_overlay(); state.status_line = "READY: speak cancelled".to_string(); }
                                    KeyCode::Backspace => state.input_backspace(),
                                    KeyCode::Delete => state.input_delete(),
                                    KeyCode::Left => state.input_move_left(),
                                    KeyCode::Right => state.input_move_right(),
                                    KeyCode::Home => state.input_move_home(),
                                    KeyCode::End => state.input_move_end(),
                                    KeyCode::Enter => {
                                        let text = state.speak_input.trim().to_string();
                                        if text.is_empty() {
                                            state.status_line = "ERROR: speak text required".to_string();
                                        } else {
                                            let _ = handle.cmd_tx.send(HarnessCommand::SpeakText { text });
                                            state.status_line = "READY: requested speech".to_string();
                                            state.speak_input.clear();
                                            state.speak_cursor = 0;
                                            state.close_overlay();
                                        }
                                    }
                                    KeyCode::Char(ch) if !ctrl => state.input_insert_char(ch),
                                    _ => {}
                                },
                                InputMode::Normal => {
                                    // Page-specific navigation
                                    match state.page {
                                        Page::Proofs => match key.code {
                                            KeyCode::Esc => { state.close_page(); }
                                            KeyCode::Up => { state.diff_selected = state.diff_selected.saturating_sub(1); state.diff_scroll = 0; }
                                            KeyCode::Down => { let max = state.diffs.len().saturating_sub(1); state.diff_selected = (state.diff_selected + 1).min(max); state.diff_scroll = 0; }
                                            KeyCode::PageUp => { state.diff_scroll = state.diff_scroll.saturating_sub(10); }
                                            KeyCode::PageDown => {
                                                state.sync_diff_selection();
                                                let total = state.selected_diff().map(|(_, d)| d.lines().count()).unwrap_or(0);
                                                let max_scroll = TuiState::diff_max_scroll(total, 20);
                                                state.diff_scroll = (state.diff_scroll + 10).min(max_scroll);
                                            }
                                            KeyCode::Char('p') if ctrl => { state.open_command_palette(); }
                                            KeyCode::Char('d') if ctrl => { state.close_page(); }
                                            KeyCode::Char('b') if ctrl => { state.toggle_makers_page(); }
                                            KeyCode::Char('v') if ctrl => { state.toggle_voices_page(); }
                                            KeyCode::F(1) => { state.toggle_keybook(); }
                                            KeyCode::Char('o') if ctrl => { do_cycle_mode(state, handle); }
                                            KeyCode::Char('l') if ctrl => { do_set_provider(state); }
                                            KeyCode::Char('n') if ctrl => { do_new_session(state, handle); }
                                            KeyCode::Char('g') if ctrl => { do_load_session(state); }
                                            KeyCode::Char('u') if ctrl => { do_undo_last_edit(state, handle); }
                                            KeyCode::Char('m') if ctrl => { state.toggle_mute(); let _ = handle.cmd_tx.send(HarnessCommand::SetVoice { enabled: !state.voice_muted, voice_id: Some(state.active_voice.clone()), muted: state.voice_muted, rate: None }); }
                                            KeyCode::Char('t') if ctrl => { do_speak_text(state); }
                                            KeyCode::Char('y') if ctrl => { if matches!(state.stt_status, SttStatus::Listening | SttStatus::Transcribing) { let _ = handle.cmd_tx.send(HarnessCommand::StopListening); state.status_line = "READY: requested stop listening".to_string(); } else { let _ = handle.cmd_tx.send(HarnessCommand::StartListening); state.status_line = "READY: requested start listening".to_string(); } }
                                            _ => {}
                                        },
                                        Page::Makers => match key.code {
                                            KeyCode::Esc => { state.close_page(); }
                                            KeyCode::Up => { state.sync_subagent_selection(); state.subagent_selected = state.subagent_selected.saturating_sub(1); }
                                            KeyCode::Down => { state.sync_subagent_selection(); let max = state.subagents.len().saturating_sub(1); state.subagent_selected = (state.subagent_selected + 1).min(max); }
                                            KeyCode::Enter => {
                                                state.sync_subagent_selection();
                                                if let Some(agent) = state.selected_subagent().cloned() {
                                                    if super::subagent_is_running(&agent.status) {
                                                        let _ = handle.cmd_tx.send(HarnessCommand::StopSubagent { subagent_id: agent.id.clone() });
                                                        state.status_line = format!("READY: requested stop subagent: {}", agent.id);
                                                    } else {
                                                        state.status_line = format!("READY: subagent {} is not running ({})", agent.id, agent.status);
                                                    }
                                                } else {
                                                    state.status_line = "READY: no subagent selected".to_string();
                                                }
                                            }
                                            KeyCode::Char('p') if ctrl => { state.open_command_palette(); }
                                            KeyCode::Char('d') if ctrl => { state.toggle_diff(); }
                                            KeyCode::Char('b') if ctrl => { state.close_page(); }
                                            KeyCode::Char('v') if ctrl => { state.toggle_voices_page(); }
                                            KeyCode::F(1) => { state.toggle_keybook(); }
                                            KeyCode::Char('o') if ctrl => { do_cycle_mode(state, handle); }
                                            KeyCode::Char('l') if ctrl => { do_set_provider(state); }
                                            KeyCode::Char('n') if ctrl => { do_new_session(state, handle); }
                                            KeyCode::Char('g') if ctrl => { do_load_session(state); }
                                            KeyCode::Char('u') if ctrl => { do_undo_last_edit(state, handle); }
                                            KeyCode::Char('m') if ctrl => { state.toggle_mute(); let _ = handle.cmd_tx.send(HarnessCommand::SetVoice { enabled: !state.voice_muted, voice_id: Some(state.active_voice.clone()), muted: state.voice_muted, rate: None }); }
                                            KeyCode::Char('t') if ctrl => { do_speak_text(state); }
                                            KeyCode::Char('y') if ctrl => { if matches!(state.stt_status, SttStatus::Listening | SttStatus::Transcribing) { let _ = handle.cmd_tx.send(HarnessCommand::StopListening); state.status_line = "READY: requested stop listening".to_string(); } else { let _ = handle.cmd_tx.send(HarnessCommand::StartListening); state.status_line = "READY: requested start listening".to_string(); } }
                                            _ => {}
                                        },
                                        Page::Voices => match key.code {
                                            KeyCode::Esc => { state.close_page(); }
                                            KeyCode::Up => { state.sync_voice_selection(); state.voice_selected = state.voice_selected.saturating_sub(1); }
                                            KeyCode::Down => { state.sync_voice_selection(); let max = state.voice_catalog.len().saturating_sub(1); state.voice_selected = (state.voice_selected + 1).min(max); }
                                            KeyCode::Enter => {
                                                state.sync_voice_selection();
                                                if let Some(v) = state.voice_catalog.get(state.voice_selected) {
                                                    let voice_id = v.id.clone();
                                                    state.active_voice = voice_id.clone();
                                                    let _ = handle.cmd_tx.send(HarnessCommand::SelectVoice { voice_id: voice_id.clone() });
                                                    state.status_line = format!("READY: selected voice: {voice_id}");
                                                }
                                            }
                                            KeyCode::Char('d') if !ctrl => {
                                                state.sync_voice_selection();
                                                if let Some(v) = state.voice_catalog.get(state.voice_selected) {
                                                    if v.cached {
                                                        state.status_line = format!("READY: voice already cached: {}", v.id);
                                                    } else {
                                                        let voice_id = v.id.clone();
                                                        let _ = handle.cmd_tx.send(HarnessCommand::DownloadVoice { voice_id: voice_id.clone() });
                                                        state.status_line = format!("DOWNLOADING: voice {voice_id}");
                                                    }
                                                }
                                            }
                                            KeyCode::Char('p') if ctrl => { state.open_command_palette(); }
                                            KeyCode::Char('d') if ctrl => { state.toggle_diff(); }
                                            KeyCode::Char('b') if ctrl => { state.toggle_makers_page(); }
                                            KeyCode::Char('v') if ctrl => { state.close_page(); }
                                            KeyCode::F(1) => { state.toggle_keybook(); }
                                            KeyCode::Char('o') if ctrl => { do_cycle_mode(state, handle); }
                                            KeyCode::Char('l') if ctrl => { do_set_provider(state); }
                                            KeyCode::Char('n') if ctrl => { do_new_session(state, handle); }
                                            KeyCode::Char('g') if ctrl => { do_load_session(state); }
                                            KeyCode::Char('u') if ctrl => { do_undo_last_edit(state, handle); }
                                            KeyCode::Char('m') if ctrl => { state.toggle_mute(); let _ = handle.cmd_tx.send(HarnessCommand::SetVoice { enabled: !state.voice_muted, voice_id: Some(state.active_voice.clone()), muted: state.voice_muted, rate: None }); }
                                            KeyCode::Char('t') if ctrl => { do_speak_text(state); }
                                            KeyCode::Char('y') if ctrl => { if matches!(state.stt_status, SttStatus::Listening | SttStatus::Transcribing) { let _ = handle.cmd_tx.send(HarnessCommand::StopListening); state.status_line = "READY: requested stop listening".to_string(); } else { let _ = handle.cmd_tx.send(HarnessCommand::StartListening); state.status_line = "READY: requested start listening".to_string(); } }
                                            _ => {}
                                        },
                                        Page::Keybook => match key.code {
                                            KeyCode::Esc | KeyCode::F(1) => { state.close_page(); }
                                            KeyCode::Char('p') if ctrl => { state.open_command_palette(); }
                                            KeyCode::Char('d') if ctrl => { state.toggle_diff(); }
                                            KeyCode::Char('b') if ctrl => { state.toggle_makers_page(); }
                                            KeyCode::Char('v') if ctrl => { state.toggle_voices_page(); }
                                            KeyCode::Char('o') if ctrl => { do_cycle_mode(state, handle); }
                                            KeyCode::Char('l') if ctrl => { do_set_provider(state); }
                                            KeyCode::Char('n') if ctrl => { do_new_session(state, handle); }
                                            KeyCode::Char('g') if ctrl => { do_load_session(state); }
                                            KeyCode::Char('u') if ctrl => { do_undo_last_edit(state, handle); }
                                            KeyCode::Char('m') if ctrl => { state.toggle_mute(); let _ = handle.cmd_tx.send(HarnessCommand::SetVoice { enabled: !state.voice_muted, voice_id: Some(state.active_voice.clone()), muted: state.voice_muted, rate: None }); }
                                            KeyCode::Char('t') if ctrl => { do_speak_text(state); }
                                            KeyCode::Char('y') if ctrl => { if matches!(state.stt_status, SttStatus::Listening | SttStatus::Transcribing) { let _ = handle.cmd_tx.send(HarnessCommand::StopListening); state.status_line = "READY: requested stop listening".to_string(); } else { let _ = handle.cmd_tx.send(HarnessCommand::StartListening); state.status_line = "READY: requested start listening".to_string(); } }
                                            _ => {}
                                        },
                                        Page::Conversation => {
                                            // conversation mode: prompt editing + global shortcuts
                                            match key.code {
                                                KeyCode::Esc => { send_cancel(handle, state); }
                                                KeyCode::F(1) => { state.toggle_keybook(); }
                                                KeyCode::Char('d') if ctrl => { state.toggle_diff(); }
                                                KeyCode::Char('v') if ctrl => { state.toggle_voices_page(); }
                                                KeyCode::Char('b') if ctrl => { state.toggle_makers_page(); }
                                                KeyCode::Char('t') if ctrl => { do_speak_text(state); }
                                                KeyCode::Char('y') if ctrl => {
                                                    if matches!(state.stt_status, SttStatus::Listening | SttStatus::Transcribing) {
                                                        let _ = handle.cmd_tx.send(HarnessCommand::StopListening);
                                                        state.status_line = "READY: requested stop listening".to_string();
                                                    } else {
                                                        let _ = handle.cmd_tx.send(HarnessCommand::StartListening);
                                                        state.status_line = "READY: requested start listening".to_string();
                                                    }
                                                }
                                                KeyCode::Char('m') if ctrl => {
                                                    state.toggle_mute();
                                                    let _ = handle.cmd_tx.send(HarnessCommand::SetVoice { enabled: !state.voice_muted, voice_id: Some(state.active_voice.clone()), muted: state.voice_muted, rate: None });
                                                }
                                                KeyCode::Char('u') if ctrl => { do_undo_last_edit(state, handle); }
                                                KeyCode::Char('p') if ctrl => { state.open_command_palette(); }
                                                KeyCode::Char('o') if ctrl => { do_cycle_mode(state, handle); }
                                                KeyCode::Char('l') if ctrl => { do_set_provider(state); }
                                                KeyCode::Char('n') if ctrl => { do_new_session(state, handle); }
                                                KeyCode::Char('g') if ctrl => { do_load_session(state); }
                                                KeyCode::PageUp => { state.follow_output = false; state.scroll_offset = state.scroll_offset.saturating_sub(8); }
                                                KeyCode::PageDown => { state.scroll_offset = (state.scroll_offset + 8).min(state.scroll_max); state.follow_output = state.scroll_offset >= state.scroll_max; }
                                                KeyCode::Home if ctrl => { state.follow_output = false; state.scroll_offset = 0; }
                                                KeyCode::End if ctrl => { state.scroll_offset = state.scroll_max; state.follow_output = true; }
                                                KeyCode::Up => { state.history_prev(); }
                                                KeyCode::Down => { state.history_next(); }
                                                KeyCode::Left => { state.input_move_left(); }
                                                KeyCode::Right => { state.input_move_right(); }
                                                KeyCode::Home => { state.input_move_home(); }
                                                KeyCode::End => { state.input_move_end(); }
                                                KeyCode::Delete => { state.input_delete(); }
                                                KeyCode::Backspace => { state.input_backspace(); }
                                                KeyCode::Enter if shift => { state.input_insert_newline(); }
                                                KeyCode::Enter => { submit_prompt(state, handle); }
                                                KeyCode::Char(ch) if !ctrl => { state.input_insert_char(ch); }
                                                _ => {}
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(())
        })();

        // restore terminal always
        let _ = disable_raw_mode();
        let _ = execute!(terminal.backend_mut(), DisableMouseCapture, DisableBracketedPaste, LeaveAlternateScreen);
        let _ = terminal.show_cursor();
        res
    }

    /// Runs the interactive TUI using an existing frontend handle.
    ///
    /// This does not fabricate a dummy core handle; callers provide the channel.
    pub fn render_once(state: &mut TuiState, handle: &FrontendHandle) -> io::Result<()> {
        run_interactive(state, handle)
    }

    #[cfg(test)]
    mod renderer_tests {
        use super::*;
        use ratatui::backend::TestBackend;

        fn render(state: &mut TuiState, width: u16, height: u16) -> String {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| draw_screen(frame, state)).unwrap();
            let buffer = terminal.backend().buffer();
            let mut output = String::new();
            for y in 0..buffer.area.height {
                for x in 0..buffer.area.width {
                    output.push_str(buffer[(x, y)].symbol());
                }
                output.push('\n');
            }
            output
        }

        #[test]
        fn wide_layout_shows_index_rail_and_narrow_hides_it() {
            let mut state = TuiState::new("/workspace", "ollama", "coder-model");
            let narrow = render(&mut state, 80, 24);
            assert!(narrow.contains("SYNTHCODE"));
            assert!(narrow.contains("What are we making?"));
            assert!(!narrow.contains("INDEX"));

            let wide = render(&mut state, 120, 36);
            assert!(wide.contains("INDEX"));
            assert!(wide.contains("01 SESSION"));
            assert!(wide.contains("02 PROOFS"));
            assert!(wide.contains("03 MAKERS"));
            assert!(wide.contains("04 VOICES"));
        }

        #[test]
        fn approval_band_is_pinned_and_visible() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.pending_approval = Some(super::super::PendingApproval {
                call_id: "c1".to_string(),
                reason: "run shell command".to_string(),
                preview: "rm -rf /tmp/example\nsecond line".to_string(),
            });
            let screen = render(&mut state, 100, 28);
            assert!(screen.contains("SIGN-OFF REQUIRED"));
            assert!(screen.contains("run shell command"));
            assert!(screen.contains("rm -rf /tmp/example"));
            assert!(screen.contains("Allow once"));
            assert!(screen.contains("Allow session"));
            assert!(screen.contains("Deny"));
            assert!(screen.contains("WAITING FOR APPROVAL") || screen.contains("SIGN-OFF"));
        }

        #[test]
        fn proofs_page_renders_file_and_diff() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.page = super::super::Page::Proofs;
            state.show_diff = true;
            state.diffs.insert("src/lib.rs".to_string(), "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n".to_string());
            state.sync_diff_selection();
            let screen = render(&mut state, 120, 32);
            assert!(screen.contains("PROOFS"));
            assert!(screen.contains("src/lib.rs"));
            assert!(screen.contains("+1"));
            assert!(screen.contains("-1"));
        }

        #[test]
        fn makers_and_voices_and_keybook_render() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.page = super::super::Page::Makers;
            state.subagents.insert("sub-1".to_string(), super::super::SubagentSummary { id: "sub-1".to_string(), role: "explorer".to_string(), status: "running".to_string(), summary: "searching".to_string(), touched_files: vec!["src/lib.rs".to_string()] });
            let screen = render(&mut state, 120, 30);
            assert!(screen.contains("MAKERS"));
            assert!(screen.contains("sub-1"));
            assert!(screen.contains("RUNNING"));
            assert!(screen.contains("src/lib.rs"));

            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.page = super::super::Page::Voices;
            let screen = render(&mut state, 120, 30);
            assert!(screen.contains("VOICES"));
            assert!(screen.contains("LOCAL") || screen.contains("REMOTE"));

            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.page = super::super::Page::Keybook;
            let screen = render(&mut state, 120, 30);
            assert!(screen.contains("KEYBOOK"));
            assert!(screen.contains("Ctrl+P"));
            assert!(screen.contains("Allow once"));
        }

        #[test]
        fn small_sizes_do_not_panic() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.pending_approval = Some(super::super::PendingApproval { call_id: "c1".to_string(), reason: "reason".to_string(), preview: "preview".to_string() });
            let _ = render(&mut state, 60, 18);
            let _ = render(&mut state, 40, 12);
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.page = super::super::Page::Proofs;
            state.diffs.insert("a.rs".to_string(), "+hi\n-hi\n".to_string());
            let _ = render(&mut state, 40, 12);
        }

        #[test]
        fn command_palette_renders() {
            let mut state = TuiState::new("/workspace", "ollama", "coder-model");
            state.open_command_palette();
            state.command_palette.query = "provider".to_string();
            let screen = render(&mut state, 120, 32);
            assert!(screen.contains("COMMAND INDEX"));
            assert!(screen.contains("Set provider/model"));
        }

        #[test]
        fn approval_keys_visible_at_small_sizes() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.pending_approval = Some(super::super::PendingApproval {
                call_id: "call-very-long-id-123456".to_string(),
                reason: "run shell command with a very long reason that should be truncated".to_string(),
                preview: "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8".to_string(),
            });
            let screen60 = render(&mut state, 60, 18);
            assert!(screen60.contains("Allow once"));
            assert!(screen60.contains("Allow session"));
            assert!(screen60.contains("Deny"));
            assert!(screen60.contains("SIGN-OFF REQUIRED"));

            let screen40 = render(&mut state, 40, 12);
            assert!(screen40.contains("Allow once"));
            assert!(screen40.contains("Allow session"));
            assert!(screen40.contains("Deny"));
            assert!(screen40.contains("SIGN-OFF REQUIRED"));
        }

        #[test]
        fn prompt_long_line_and_multiline_cursor_visible() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.input = "this is a very long single line prompt that should wrap and keep the caret visible at the end ".repeat(2);
            state.input_cursor = state.input.len();
            let screen = render(&mut state, 60, 18);
            // caret/line wrapped: tail of the long line must be visible (no clipping away from cursor)
            assert!(screen.contains("visible at the end") || screen.contains("the end"));

            let mut state2 = TuiState::new(".", "ollama", "coder-model");
            state2.input = (1..=12).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
            state2.input_cursor = state2.input.len();
            let screen2 = render(&mut state2, 60, 18);
            assert!(screen2.contains("line 12"));
        }

        #[test]
        fn footer_narrow_shows_status_and_voice_stt() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.status_line = "WAITING FOR APPROVAL: run shell command".to_string();
            let screen = render(&mut state, 60, 18);
            assert!(screen.contains("WAITING FOR APPROVAL"));
            assert!(screen.contains("STT IDLE"));
            assert!(screen.contains("VOICE IDLE") || screen.contains("SESSION"));
        }

        #[test]
        fn error_status_not_shown_as_ready() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.status_line = "ERROR: invalid provider/model (use provider_id/model)".to_string();
            let screen = render(&mut state, 80, 24);
            assert!(screen.contains("ERROR"));
            assert!(!screen.contains("READY  ERROR"));
        }

        #[test]
        fn diff_has_single_markers() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.page = super::super::Page::Proofs;
            state.show_diff = true;
            state.diffs.insert("a.rs".to_string(), "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n ctx\n".to_string());
            state.sync_diff_selection();
            let screen = render(&mut state, 100, 24);
            assert!(screen.contains("+ new"));
            assert!(screen.contains("- old"));
            assert!(!screen.contains("+ +new"));
            assert!(!screen.contains("- -old"));
            assert!(!screen.contains("@ @@"));
        }

        #[test]
        fn palette_window_keeps_selection_visible() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.open_command_palette();
            // select last action
            let n = state.filtered_commands().len();
            state.command_palette.selected = n.saturating_sub(1);
            let screen = render(&mut state, 80, 24);
            // selected action should be visible (keybook is last)
            assert!(screen.contains("Open keybook") || screen.contains("keybook"));
        }

        #[test]
        fn ready_status_style_is_not_success() {
            let theme = Theme::detect();
            let ready = theme.status_style("READY");
            let ok = theme.status_style("TOOL OK");
            let err = theme.status_style("ERROR");
            let warn = theme.status_style("WAITING FOR APPROVAL");
            assert_ne!(ready.fg, Some(theme.success));
            assert_eq!(ready.fg, Some(theme.ink_muted));
            assert_eq!(ok.fg, Some(theme.success));
            assert_eq!(err.fg, Some(theme.error));
            assert_eq!(warn.fg, Some(theme.warning));
            let ns = theme.status_style("NEW SESSION REQUESTED");
            assert_eq!(ns.fg, Some(theme.ink_muted));
        }

        #[test]
        fn canonical_status_token_maps_real_states() {
            assert_eq!(canonical_status_token("NEW SESSION REQUESTED: requested new session"), "NEW SESSION REQUESTED");
            assert_eq!(canonical_status_token("voice_error: boom"), "VOICE ERROR");
            assert_eq!(canonical_status_token("stt_error: boom"), "STT ERROR");
            assert_eq!(canonical_status_token("voice_downloading: m"), "DOWNLOADING");
            assert_eq!(canonical_status_token("voice_synthesizing"), "SYNTHESIZING");
            assert_eq!(canonical_status_token("voice_speaking"), "SPEAKING");
            assert_eq!(canonical_status_token("stt_listening"), "LISTENING");
            assert_eq!(canonical_status_token("stt_transcribing"), "TRANSCRIBING");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthcode_channels::{HarnessCommand, TurnStats};

    #[test]
    fn reducer_tracks_tokens_diffs_subagents_and_stt() {
        let mut st = TuiState::new(".", "ollama", "qwen2.5-coder:14b");
        st.apply_event(&HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "Hello ".into(),
        });
        st.apply_event(&HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "world".into(),
        });
        assert_eq!(st.timeline.len(), 1);
        assert_eq!(st.timeline[0].text, "Hello world");

        st.apply_event(&HarnessEvent::DiffUpdated {
            path: "src/lib.rs".into(),
            unified_diff: "+line".into(),
        });
        assert!(st.show_diff);
        assert!(st.diffs.contains_key("src/lib.rs"));

        st.apply_event(&HarnessEvent::SubagentEvent {
            subagent_id: "sub-1".into(),
            role: "explorer".into(),
            status: "running".into(),
            summary: "searching".into(),
            touched_files: vec!["src/lib.rs".into()],
        });
        assert_eq!(st.subagents.len(), 1);
        assert_eq!(st.subagents.get("sub-1").unwrap().touched_files, vec!["src/lib.rs".to_string()]);

        st.apply_event(&HarnessEvent::SttState {
            status: SttStatus::Idle,
            partial_text: None,
            final_text: Some("fix the bug".into()),
        });
        assert_eq!(st.input, "fix the bug");

        st.apply_event(&HarnessEvent::TurnFinished {
            turn_id: 1,
            summary: "ok".into(),
            stats: TurnStats::default(),
        });
        assert!(st.status_line.to_lowercase().contains("done"));
    }

    #[test]
    fn token_delta_appends_only_to_assistant_item() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.timeline.push(TimelineItem::new("tool_result", "[ok] done"));
        st.apply_event(&HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "hello".into(),
        });
        assert_eq!(st.timeline.len(), 2);
        assert_eq!(st.timeline[1].kind, "assistant");
        assert_eq!(st.timeline[1].text, "hello");
    }

    #[test]
    fn stt_partial_is_transient_and_not_appended_to_input() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::SttState {
            status: SttStatus::Listening,
            partial_text: Some("hello wor".into()),
            final_text: None,
        });
        assert_eq!(st.stt_partial.as_deref(), Some("hello wor"));
        assert_eq!(st.input, "");

        st.apply_event(&HarnessEvent::SttState {
            status: SttStatus::Idle,
            partial_text: None,
            final_text: Some("hello world".into()),
        });
        assert_eq!(st.input, "hello world");
        assert_eq!(st.stt_partial, None);
    }

    #[test]
    fn mode_cycle_and_command_emission() {
        let mut st = TuiState::new(".", "ollama", "m");
        assert_eq!(st.mode, PermissionMode::Ask);
        let mode = st.cycle_mode();
        assert_eq!(mode, PermissionMode::AutoEdit);
        assert_eq!(st.mode, PermissionMode::AutoEdit);
        let cmds = commands_for_action(&st, "cycle_mode");
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            HarnessCommand::SetMode { mode } => assert_eq!(*mode, synthcode_channels::Mode::Trusted),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn provider_and_session_command_emission() {
        let mut st = TuiState::new(".", "ollama", "qwen");
        st.provider = "openai".to_string();
        st.model = "gpt-5".to_string();
        let cmds = commands_for_action(&st, "set_provider");
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            HarnessCommand::SetProvider { provider_id, model, api_key } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model.as_deref(), Some("gpt-5"));
                assert!(api_key.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        st.session_input = "ses_123".to_string();
        let cmds = commands_for_action(&st, "load_session");
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            HarnessCommand::LoadSession { session_id } => assert_eq!(session_id, "ses_123"),
            other => panic!("unexpected command: {other:?}"),
        }

        let cmds = commands_for_action(&st, "new_session");
        assert_eq!(cmds.len(), 1);
        assert!(matches!(cmds[0], HarnessCommand::NewSession));
    }

    #[test]
    fn voice_selection_and_download_commands() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.voice_catalog = vec![
            synthcode_voice::catalog::VoiceEntry {
                id: "en_US-cached-medium".to_string(),
                lang: "en".to_string(),
                group: synthcode_voice::catalog::VoiceGroup::Us,
                gender: synthcode_voice::catalog::VoiceGender::Female,
                cached: true,
                safetensors_file: Some("en_US-cached-medium.safetensors".to_string()),
            },
            synthcode_voice::catalog::VoiceEntry {
                id: "en_GB-remote-medium".to_string(),
                lang: "en".to_string(),
                group: synthcode_voice::catalog::VoiceGroup::Uk,
                gender: synthcode_voice::catalog::VoiceGender::Male,
                cached: false,
                safetensors_file: Some("en_GB-remote-medium.safetensors".to_string()),
            },
        ];
        st.voice_selected = 1;
        st.active_voice = "en_GB-remote-medium".to_string();
        let select = commands_for_action(&st, "select_voice");
        assert_eq!(select.len(), 1);
        match &select[0] {
            HarnessCommand::SelectVoice { voice_id } => assert_eq!(voice_id, "en_GB-remote-medium"),
            other => panic!("unexpected command: {other:?}"),
        }
        let download = commands_for_action(&st, "download_voice");
        assert_eq!(download.len(), 1);
        match &download[0] {
            HarnessCommand::DownloadVoice { voice_id } => assert_eq!(voice_id, "en_GB-remote-medium"),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn command_palette_filters_actions() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.open_command_palette();
        st.command_palette.query = "provider".to_string();
        let filtered = st.filtered_commands();
        assert!(filtered.iter().any(|a| a.id == "set_provider"));
        assert!(filtered.iter().all(|a| {
            a.label.to_lowercase().contains("provider")
                || a.id.contains("provider")
                || a.shortcut.to_lowercase().contains("provider")
        }));
    }

    #[test]
    fn speak_listen_and_stop_subagent_commands() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.speak_input = "hello there".to_string();
        let cmds = commands_for_action(&st, "speak_text");
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            HarnessCommand::SpeakText { text } => assert_eq!(text, "hello there"),
            other => panic!("unexpected: {other:?}"),
        }

        st.stt_status = synthcode_channels::SttStatus::Idle;
        let cmds = commands_for_action(&st, "toggle_listening");
        assert!(matches!(cmds.as_slice(), [HarnessCommand::StartListening]));
        st.stt_status = synthcode_channels::SttStatus::Listening;
        let cmds = commands_for_action(&st, "toggle_listening");
        assert!(matches!(cmds.as_slice(), [HarnessCommand::StopListening]));

        st.subagents.insert(
            "sub-1".to_string(),
            SubagentSummary {
                id: "sub-1".to_string(),
                role: "explorer".to_string(),
                status: "running".to_string(),
                summary: "searching".to_string(),
                touched_files: vec![],
            },
        );
        st.subagent_selected = 0;
        let cmds = commands_for_action(&st, "stop_subagent");
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            HarnessCommand::StopSubagent { subagent_id } => assert_eq!(subagent_id, "sub-1"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn history_navigation_round_trips() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.push_history("first");
        st.push_history("second");
        st.input = "draft".to_string();
        st.history_prev();
        assert_eq!(st.input, "second");
        st.history_prev();
        assert_eq!(st.input, "first");
        st.history_next();
        assert_eq!(st.input, "second");
        st.history_next();
        assert_eq!(st.input, "draft");
    }

    #[test]
    fn error_and_turn_finish_clear_pending_state() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.turn_active = true;
        st.pending_approval = Some(PendingApproval {
            call_id: "c1".to_string(),
            reason: "r".to_string(),
            preview: "p".to_string(),
        });
        st.apply_event(&HarnessEvent::Error {
            code: "x".to_string(),
            message: "boom".to_string(),
            recoverable: true,
        });
        assert!(!st.turn_active);
        assert!(st.pending_approval.is_none());
        assert!(st.status_line.to_lowercase().contains("recoverable"));
    }

    #[test]
    fn tool_requested_completed_updates_in_place_by_call_id() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::ToolRequested { call_id: "c1".into(), tool: "shell".into(), summary: "ls".into(), diff_preview: None });
        st.apply_event(&HarnessEvent::ToolRequested { call_id: "c2".into(), tool: "read".into(), summary: "a.txt".into(), diff_preview: None });
        assert_eq!(st.timeline.len(), 2);
        st.apply_event(&HarnessEvent::ToolCompleted { call_id: "c1".into(), ok: true, output_summary: "done".into(), changed_files: vec![] });
        assert_eq!(st.timeline[0].kind, "tool_result");
        assert!(st.timeline[0].text.contains("tool_ok"));
        assert!(st.timeline[0].text.contains("ls"));
        assert_eq!(st.timeline[1].kind, "tool");
        assert!(st.timeline[1].text.contains("tool_running"));
    }

    #[test]
    fn cursor_editing_and_paste_helpers() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.input_insert_text("hello");
        assert_eq!(st.input, "hello");
        assert_eq!(st.input_cursor, 5);
        st.input_move_left();
        st.input_move_left();
        st.input_insert_text("XX");
        assert_eq!(st.input, "helXXlo");
        st.input_backspace();
        assert_eq!(st.input, "helXlo");
        st.input_move_home();
        st.input_delete();
        assert_eq!(st.input, "elXlo");
        st.input_move_end();
        st.input_insert_newline();
        st.input_insert_text("two");
        assert!(st.input.contains("elXlo\ntwo"));
    }

    #[test]
    fn diff_selection_and_counts() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.diffs.insert("a.rs".into(), "--- a\n+++ b\n-old\n+new\n+new2\n".into());
        st.diffs.insert("b.rs".into(), "+x\n".into());
        st.sync_diff_selection();
        assert_eq!(st.diff_paths().len(), 2);
        let (add, del) = TuiState::diff_counts("--- a\n+++ b\n-old\n+new\n+new2\n");
        assert_eq!((add, del), (2, 1));
        st.diff_selected = 10;
        st.sync_diff_selection();
        assert_eq!(st.diff_selected, 1);
    }

    #[test]
    fn new_session_cleanup_preserves_prompt() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.input = "keep me".into();
        st.input_cursor = 7;
        st.timeline.push(TimelineItem::new("user", "> hi"));
        st.diffs.insert("a.rs".into(), "+x\n".into());
        st.subagents.insert("s1".into(), SubagentSummary { id:"s1".into(), role:"r".into(), status:"running".into(), summary:"s".into(), touched_files:vec!["a.rs".into()] });
        st.pending_approval = Some(PendingApproval { call_id:"c".into(), reason:"r".into(), preview:"p".into() });
        st.follow_output = false;
        st.scroll_offset = 9;
        st.reset_session_view();
        assert_eq!(st.input, "keep me");
        assert!(st.timeline.is_empty());
        assert!(st.diffs.is_empty());
        assert!(st.subagents.is_empty());
        assert!(st.pending_approval.is_none());
        assert!(st.follow_output);
        assert_eq!(st.scroll_offset, 0);
    }

    #[test]
    fn overlay_close_returns_to_conversation() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.page = Page::Proofs;
        st.show_diff = true;
        st.open_provider_input();
        assert!(matches!(st.input_mode, InputMode::ProviderInput));
        st.close_overlay();
        assert!(matches!(st.input_mode, InputMode::Normal));
        assert_eq!(st.page, Page::Conversation);
        assert!(!st.show_diff);
    }

    #[test]
    fn error_and_stt_voice_status_map_to_canonical_tags() {
        // status mapping via terminal_ui renderer check done in renderer tests; ensure reducer stores error line.
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Error, voice_id: None, progress: None });
        assert_eq!(st.voice_status, VoiceStatus::Error);
        st.apply_event(&HarnessEvent::SttState { status: SttStatus::Error, partial_text: None, final_text: None });
        assert_eq!(st.stt_status, SttStatus::Error);
        st.status_line = "ERROR: invalid provider/model (use provider_id/model)".to_string();
        // canonical token function is in terminal_ui; this asserts the stored line is honest (non-ready)
        assert!(st.status_line.starts_with("ERROR"));
    }

    #[test]
    fn orphan_tool_completion_does_not_hijack_running_tool() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::ToolRequested { call_id: "call-1".into(), tool: "shell".into(), summary: "ls".into(), diff_preview: None });
        st.apply_event(&HarnessEvent::ToolCompleted { call_id: "call-2".into(), ok: false, output_summary: "orphan".into(), changed_files: vec![] });
        assert_eq!(st.timeline.len(), 2);
        assert_eq!(st.timeline[0].kind, "tool");
        assert!(st.timeline[0].text.contains("[tool_running]"));
        assert!(st.timeline[0].text.contains("call-1") == false); // text doesn't include id, but should still be running
        assert_eq!(st.timeline[1].kind, "tool_result");
        assert!(st.timeline[1].text.contains("orphan"));
        // now complete the real one in place
        st.apply_event(&HarnessEvent::ToolCompleted { call_id: "call-1".into(), ok: true, output_summary: "ok".into(), changed_files: vec![] });
        assert_eq!(st.timeline[0].kind, "tool_result");
        assert!(st.timeline[0].text.contains("[tool_ok]"));
        assert!(st.timeline[0].text.contains("ls"));
    }

    #[test]
    fn turn_finished_reconciles_running_tools() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::ToolRequested { call_id: "call-1".into(), tool: "shell".into(), summary: "sleep".into(), diff_preview: None });
        st.apply_event(&HarnessEvent::TurnFinished { turn_id: 1, summary: "done".into(), stats: TurnStats::default() });
        assert!(st.timeline.iter().all(|i| !(i.kind == "tool" && i.text.contains("[tool_running]"))));
        assert!(st.timeline.iter().any(|i| i.kind == "tool_result" && i.text.contains("interrupted before completion")));
        assert!(st.active_tool.is_none());
    }

    #[test]
    fn error_reconciles_running_tools() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::ToolRequested { call_id: "call-1".into(), tool: "shell".into(), summary: "sleep".into(), diff_preview: None });
        st.apply_event(&HarnessEvent::Error { code: "x".into(), message: "boom".into(), recoverable: false });
        assert!(st.timeline.iter().all(|i| !(i.kind == "tool" && i.text.contains("[tool_running]"))));
        assert!(st.timeline.iter().any(|i| i.kind == "tool_result" && i.text.contains("interrupted before completion")));
        assert!(st.active_tool.is_none());
    }

    #[test]
    fn stt_idle_error_clear_partial() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::SttState { status: SttStatus::Listening, partial_text: Some("he".into()), final_text: None });
        assert_eq!(st.stt_partial.as_deref(), Some("he"));
        st.apply_event(&HarnessEvent::SttState { status: SttStatus::Error, partial_text: Some("he".into()), final_text: None });
        assert_eq!(st.stt_partial, None);
        st.apply_event(&HarnessEvent::SttState { status: SttStatus::Listening, partial_text: Some("again".into()), final_text: None });
        assert_eq!(st.stt_partial.as_deref(), Some("again"));
        st.apply_event(&HarnessEvent::SttState { status: SttStatus::Idle, partial_text: Some("again".into()), final_text: None });
        assert_eq!(st.stt_partial, None);
        st.apply_event(&HarnessEvent::SttState { status: SttStatus::Idle, partial_text: None, final_text: Some("final words".into()) });
        assert!(st.input.contains("final words"));
        assert_eq!(st.stt_partial, None);
    }

    #[test]
    fn mixed_case_subagent_status_is_normalized() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.subagents.insert("s1".into(), SubagentSummary { id:"s1".into(), role:"r".into(), status:"Running".into(), summary:"s".into(), touched_files:vec![] });
        st.sync_subagent_selection();
        // stop command should be available for mixed-case running
        let cmds = commands_for_action(&st, "stop_subagent");
        assert_eq!(cmds.len(), 1);
        st.subagents.insert("s2".into(), SubagentSummary { id:"s2".into(), role:"r".into(), status:"COMPLETED".into(), summary:"s".into(), touched_files:vec![] });
        // rendering normalization is covered by renderer tests indirectly; normalize helper is case-insensitive.
        assert!(super::subagent_is_running("Running"));
        assert!(super::subagent_is_running("pending"));
        assert!(!super::subagent_is_running("Completed"));
        assert_eq!(super::normalize_subagent_status("Running"), ("RUNNING", "running"));
        assert_eq!(super::normalize_subagent_status("pending"), ("RUNNING", "running"));
        assert_eq!(super::normalize_subagent_status("done"), ("COMPLETED", "completed"));
        assert_eq!(super::normalize_subagent_status("failed"), ("FAILED", "failed"));
        assert_eq!(super::normalize_subagent_status("CANCELLED"), ("STOPPED", "stopped"));
        assert_eq!(super::normalize_subagent_status("mystery"), ("NOTE", "note"));
    }

    #[test]
    fn turn_active_guards_block_new_load_undo() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.turn_active = true;
        st.timeline.push(TimelineItem::new("user", "keep"));
        st.diffs.insert("a.rs".into(), "+x\n".into());
        st.subagents.insert("s1".into(), SubagentSummary { id:"s1".into(), role:"r".into(), status:"running".into(), summary:"s".into(), touched_files:vec![] });
        assert!(!action_available(&st, "new_session"));
        assert!(!action_available(&st, "load_session"));
        assert!(!action_available(&st, "undo_last_edit"));
        assert!(action_blocked_message(&st, "new_session").contains("unavailable"));
        // simulate guarded direct action (no handle): state must remain intact
        if action_available(&st, "new_session") { st.reset_session_view(); }
        if action_available(&st, "load_session") { st.open_session_load_input(); }
        assert_eq!(st.timeline.len(), 1);
        assert_eq!(st.diffs.len(), 1);
        assert_eq!(st.subagents.len(), 1);
        assert!(matches!(st.input_mode, InputMode::Normal));

        st.turn_active = false;
        assert!(action_available(&st, "new_session"));
        assert!(action_available(&st, "load_session"));
        assert!(action_available(&st, "undo_last_edit"));
    }

    #[test]
    fn paste_and_approval_key_guards() {
        let mut st = TuiState::new(".", "ollama", "m");
        assert!(paste_allowed(&st));
        st.page = Page::Proofs;
        assert!(!paste_allowed(&st));
        st.page = Page::Conversation;
        st.pending_approval = Some(PendingApproval { call_id:"c".into(), reason:"r".into(), preview:"p".into() });
        assert!(!paste_allowed(&st));

        assert_eq!(approval_key_decision('y', false, false), Some("allow_once"));
        assert_eq!(approval_key_decision('A', false, false), Some("allow_session"));
        assert_eq!(approval_key_decision('n', false, false), Some("deny"));
        assert_eq!(approval_key_decision('y', true, false), None);
        assert_eq!(approval_key_decision('n', false, true), None);
    }

    #[test]
    fn esc_precedence_helpers() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.open_provider_input();
        assert!(esc_closes_overlay_only(&st));
        st.close_overlay();
        assert!(!esc_closes_overlay_only(&st));
        assert_eq!(st.page, Page::Conversation);

        st.pending_approval = Some(PendingApproval { call_id:"c".into(), reason:"r".into(), preview:"p".into() });
        assert!(!esc_closes_overlay_only(&st));
        // pending approval must remain until real event (Esc path does not clear it)
        assert!(st.pending_approval.is_some());
    }

    #[test]
    fn diff_scroll_clamp_helper() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.diffs.insert("a.rs".into(), "l1\nl2\nl3\nl4\nl5\n".into());
        st.sync_diff_selection();
        st.diff_scroll = 999;
        st.clamp_diff_scroll(3);
        let total = 5usize; // lines()
        assert_eq!(st.diff_scroll, TuiState::diff_max_scroll(total, 3));
        st.diff_scroll = 1;
        st.clamp_diff_scroll(3);
        assert_eq!(st.diff_scroll, 1);
    }

    #[test]
    fn toggle_mute_command_payload_matches_key_handler_semantics() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.active_voice = "Zoey".into();
        assert!(!st.voice_muted);
        // simulate key handler: toggle local state first, then send command using resulting state
        st.toggle_mute();
        assert!(st.voice_muted);
        let cmds = commands_for_action(&st, "toggle_mute");
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            HarnessCommand::SetVoice { enabled, voice_id, muted, rate } => {
                assert_eq!(*enabled, false, "enabled must be !muted after toggle");
                assert_eq!(*muted, true, "muted must reflect current state");
                assert_eq!(voice_id.as_deref(), Some("Zoey"));
                assert_eq!(*rate, None);
            }
            other => panic!("unexpected: {other:?}"),
        }

        // toggle back
        st.toggle_mute();
        assert!(!st.voice_muted);
        let cmds = commands_for_action(&st, "toggle_mute");
        match &cmds[0] {
            HarnessCommand::SetVoice { enabled, muted, .. } => {
                assert_eq!(*enabled, true);
                assert_eq!(*muted, false);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn session_loaded_mode_changed_provider_changed_update_tui_state() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::TurnStarted { turn_id: 1 });
        st.timeline.push(TimelineItem::new("user", "old"));
        st.diffs.insert("x.rs".into(), "+x".into());
        st.pending_approval = Some(PendingApproval { call_id: "c".into(), reason: "r".into(), preview: "p".into() });
        st.subagents.insert("s1".into(), SubagentSummary { id:"s1".into(), role:"r".into(), status:"running".into(), summary:"s".into(), touched_files:vec![] });

        st.apply_event(&HarnessEvent::SessionLoaded {
            session_id: "session-abc".into(),
            entries: vec![
                synthcode_channels::SessionEntryPayload { timestamp_secs: 1, kind: "user".into(), text: "hi".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 2, kind: "assistant".into(), text: "hello".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 3, kind: "tool_call".into(), text: "read a.rs".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 4, kind: "tool_result".into(), text: "ok".into() },
                synthcode_channels::SessionEntryPayload { timestamp_secs: 5, kind: "assistant".into(), text: "".into() },
            ],
        });
        assert!(!st.turn_active);
        assert!(st.pending_approval.is_none());
        assert!(st.diffs.is_empty());
        assert!(st.subagents.is_empty());
        assert!(st.timeline.iter().any(|i| i.kind == "user" && i.text == "hi"));
        assert!(st.timeline.iter().any(|i| i.kind == "assistant" && i.text == "hello"));
        assert!(st.timeline.iter().any(|i| i.kind == "tool" && i.text.contains("tool_call")));
        assert!(st.timeline.iter().any(|i| i.kind == "tool_result" && i.text.contains("tool_result")));
        assert!(!st.timeline.iter().any(|i| i.kind == "assistant" && i.text.trim().is_empty()));
        assert!(st.status_line.contains("session-abc"));

        st.apply_event(&HarnessEvent::ModeChanged { mode: synthcode_channels::Mode::Trusted });
        assert_eq!(st.mode, PermissionMode::Trusted);
        st.apply_event(&HarnessEvent::ProviderChanged { provider_id: "anthropic".into(), model: "claude".into(), has_api_key: None });
        assert_eq!(st.provider, "anthropic");
        assert_eq!(st.model, "claude");
    }

    #[test]
    fn provider_input_with_key_parses_api_key() {
        let (provider, model, api_key) = parse_provider_input("openai/gpt-5/sk-test-key").expect("parse");
        assert_eq!(provider, "openai");
        assert_eq!(model, "gpt-5");
        assert_eq!(api_key.as_deref(), Some("sk-test-key"));
    }

    #[test]
    fn provider_input_without_key_has_none_api_key() {
        let (provider, model, api_key) = parse_provider_input("openai/gpt-5").expect("parse");
        assert_eq!(provider, "openai");
        assert_eq!(model, "gpt-5");
        assert_eq!(api_key, None);
    }

    #[test]
    fn recoverable_voice_stt_errors_are_contextual_and_non_disruptive_tui() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.apply_event(&HarnessEvent::TurnStarted { turn_id: 1 });
        st.apply_event(&HarnessEvent::ToolRequested { call_id: "c1".into(), tool: "sh".into(), summary: "ls".into(), diff_preview: None });
        st.pending_approval = Some(PendingApproval { call_id: "ap".into(), reason: "r".into(), preview: "p".into() });

        st.apply_event(&HarnessEvent::Error { code: "tts_engine_missing".into(), message: "no tts".into(), recoverable: true });
        assert!(st.turn_active, "turn should remain active");
        assert!(st.pending_approval.is_some(), "approval should remain");
        assert!(st.timeline.iter().any(|i| i.kind == "tool" && i.text.contains("[tool_running]")), "running tool should not be reconciled");
        assert!(st.status_line.starts_with("VOICE · ERROR:"), "status: {}", st.status_line);
        assert!(st.timeline.last().unwrap().text.contains("[recoverable_error]"));

        st.apply_event(&HarnessEvent::Error { code: "stt_timeout".into(), message: "timeout".into(), recoverable: true });
        assert!(st.turn_active);
        assert!(st.pending_approval.is_some());
        assert!(st.status_line.starts_with("STT · ERROR:"), "status: {}", st.status_line);
    }

    #[test]
    fn voice_state_updates_active_voice_authoritatively_tui() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.active_voice = "Old".into();
        st.apply_event(&HarnessEvent::VoiceState { status: VoiceStatus::Speaking, voice_id: Some("NewVoice".into()), progress: None });
        assert_eq!(st.active_voice, "NewVoice");
        assert_eq!(st.voice_status, VoiceStatus::Speaking);
    }
}
