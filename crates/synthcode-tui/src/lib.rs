//! Keyboard-first terminal UI over `synthcode-channels` (Apache-2.0).
//!
//! `TuiState` is a pure state reducer that works everywhere (including protocol parity tests).
//! Enable `--features terminal` for the live `ratatui` + `crossterm` renderer.

use std::collections::BTreeMap;
use std::time::Instant;
use synthcode_channels::{HarnessEvent, SttStatus, VoiceStatus};
use synthcode_config::PermissionMode;
use synthcode_voice::catalog::{self, VoiceEntry};

#[derive(Debug, Clone)]
pub struct TimelineItem {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct SubagentSummary {
    pub id: String,
    pub role: String,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone)]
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
pub fn command_actions_for_state(state: Option<&TuiState>) -> Vec<CommandAction> {
    let pending = state.and_then(|s| s.pending_approval.as_ref()).is_some();
    let turn_active = state.map(|s| s.turn_active).unwrap_or(false);
    let listening = state.map(|s| matches!(s.stt_status, SttStatus::Listening | SttStatus::Transcribing)).unwrap_or(false);
    let has_subagent = state.map(|s| s.selected_subagent().is_some()).unwrap_or(false);
    let actions = vec![
        CommandAction { id: "toggle_diff", label: "Toggle diff review", shortcut: "Ctrl+D", key: "Ctrl+D", available: true },
        CommandAction { id: "toggle_voices", label: "Toggle voice list", shortcut: "Ctrl+V", key: "Ctrl+V", available: true },
        CommandAction { id: "toggle_subagents", label: "Toggle subagent list / stop", shortcut: "Ctrl+B", key: "Ctrl+B", available: true },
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
        CommandAction { id: "stop_subagent", label: "Stop selected running subagent", shortcut: "Enter (subagent list)", key: "Enter", available: has_subagent },
    ];
    // Keep stable ordering; availability is surfaced by UI.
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
pub fn commands_for_action(state: &TuiState, action_id: &str) -> Vec<synthcode_channels::HarnessCommand> {
    use synthcode_channels::{HarnessCommand, UndoScope};
    match action_id {
        "cycle_mode" => vec![HarnessCommand::SetMode {
            mode: to_channel_mode(next_mode(state.mode)),
        }],
        "set_provider" => {
            // The interactive control opens an input; when submitted it emits SetProvider.
            // Expose a deterministic example based on current state.
            vec![HarnessCommand::SetProvider {
                provider_id: state.provider.clone(),
                model: Some(state.model.clone()),
            }]
        }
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
            muted: !state.voice_muted,
            rate: None,
        }],
        "cancel_turn" => vec![HarnessCommand::CancelTurn, HarnessCommand::StopSpeech],
        "select_voice" => vec![HarnessCommand::SelectVoice {
            voice_id: state.active_voice.clone(),
        }],
        "download_voice" => {
            state
                .voice_catalog
                .get(state.voice_selected)
                .map(|v| {
                    vec![HarnessCommand::DownloadVoice {
                        voice_id: v.id.clone(),
                    }]
                })
                .unwrap_or_default()
        }
        "speak_text" => {
            let text = state.speak_input.trim().to_string();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![HarnessCommand::SpeakText { text }]
            }
        }
        "toggle_listening" => {
            if matches!(state.stt_status, synthcode_channels::SttStatus::Listening | synthcode_channels::SttStatus::Transcribing) {
                vec![HarnessCommand::StopListening]
            } else {
                vec![HarnessCommand::StartListening]
            }
        }
        "stop_subagent" => state
            .selected_subagent()
            .map(|s| vec![HarnessCommand::StopSubagent { subagent_id: s.id.clone() }])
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
    pub timeline: Vec<TimelineItem>,
    pub diffs: BTreeMap<String, String>,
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
    pub session_input: String,
    pub speak_input: String,
    pub input_history: Vec<String>,
    pub history_index: Option<usize>,
    pub history_draft: String,
}

impl TuiState {
    pub fn new(
        workspace: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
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
            timeline: Vec::new(),
            diffs: BTreeMap::new(),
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
            status_line: "ready: Ready for a task".to_string(),
            input_mode: InputMode::Normal,
            command_palette: CommandPaletteState::default(),
            provider_input: String::new(),
            session_input: String::new(),
            speak_input: String::new(),
            input_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
        }
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { turn_id } => {
                self.status_line = format!("running: turn {turn_id} in progress");
                self.turn_active = true;
                self.active_tool = None;
                self.turn_started_at = Some(Instant::now());
            }
            HarnessEvent::TokenDelta { text, .. } => {
                if let Some(last) = self.timeline.last_mut()
                    && last.kind == "assistant"
                {
                    last.text.push_str(text);
                } else {
                    self.timeline.push(TimelineItem {
                        kind: "assistant".to_string(),
                        text: text.clone(),
                    });
                }
            }
            HarnessEvent::ToolRequested { tool, summary, .. } => {
                self.active_tool = Some(tool.clone());
                self.status_line = format!("tool_running: {tool}");
                self.timeline.push(TimelineItem {
                    kind: "tool".to_string(),
                    text: format!("[tool_running] {tool}: {summary}"),
                });
            }
            HarnessEvent::ToolCompleted {
                ok, output_summary, ..
            } => {
                self.active_tool = None;
                let tag = if *ok { "tool_ok" } else { "tool_error" };
                // Update the most recent tool_running item in place when present.
                if let Some(item) = self.timeline.iter_mut().rev().find(|i| i.kind == "tool" && i.text.starts_with("[tool_running]")) {
                    let base = item.text.replacen("[tool_running]", &format!("[{tag}]"), 1);
                    item.kind = "tool_result".to_string();
                    item.text = format!("{base} -> {output_summary}");
                } else {
                    self.timeline.push(TimelineItem {
                        kind: "tool_result".to_string(),
                        text: format!("[{tag}] {output_summary}"),
                    });
                }
                self.status_line = if *ok {
                    format!("tool_ok: {output_summary}")
                } else {
                    format!("tool_error: {output_summary}")
                };
            }
            HarnessEvent::SubagentEvent {
                subagent_id,
                role,
                status,
                summary,
                ..
            } => {
                self.subagents.insert(
                    subagent_id.clone(),
                    SubagentSummary {
                        id: subagent_id.clone(),
                        role: role.clone(),
                        status: status.clone(),
                        summary: summary.clone(),
                    },
                );
            }
            HarnessEvent::DiffUpdated { path, unified_diff } => {
                self.diffs.insert(path.clone(), unified_diff.clone());
                self.show_diff = true;
            }
            HarnessEvent::ApprovalRequired {
                call_id,
                reason,
                preview,
            } => {
                self.status_line = format!("waiting_for_approval: {reason}");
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
            }
            HarnessEvent::SttState {
                status,
                partial_text,
                final_text,
            } => {
                self.stt_status = *status;
                if let Some(partial) = partial_text {
                    let trimmed = partial.trim();
                    self.stt_partial = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                } else if !matches!(status, SttStatus::Listening | SttStatus::Transcribing) {
                    self.stt_partial = None;
                }
                if let Some(t) = final_text {
                    if !t.trim().is_empty() {
                        if !self.input.is_empty() {
                            self.input.push(' ');
                        }
                        self.input.push_str(t);
                    }
                    self.stt_partial = None;
                }
            }
            HarnessEvent::TurnFinished { stats, summary, .. } => {
                self.turn_active = false;
                self.active_tool = None;
                self.pending_approval = None;
                let done = format!(
                    "ready: done: {} tool call(s), {} ms",
                    stats.tool_calls, stats.duration_ms
                );
                self.status_line = if summary.trim().is_empty() {
                    done
                } else {
                    format!("{done} · {}", summary.trim())
                };
            }
            HarnessEvent::Error { message, recoverable, .. } => {
                self.turn_active = false;
                self.active_tool = None;
                self.pending_approval = None;
                let word = if *recoverable { "recoverable_error" } else { "failed" };
                self.status_line = format!("{word}: {message}");
                self.timeline.push(TimelineItem {
                    kind: "error".to_string(),
                    text: format!("[{word}] {message}"),
                });
            }
            HarnessEvent::AudioChunk { .. } => {}
        }
    }

    pub fn toggle_diff(&mut self) {
        self.show_diff = !self.show_diff;
    }

    pub fn toggle_mute(&mut self) {
        self.voice_muted = !self.voice_muted;
    }

    pub fn clear_approval(&mut self) -> Option<PendingApproval> {
        self.pending_approval.take()
    }

    pub fn cycle_mode(&mut self) -> PermissionMode {
        self.mode = match self.mode {
            PermissionMode::ReadOnly => PermissionMode::Ask,
            PermissionMode::Ask => PermissionMode::AutoEdit,
            PermissionMode::AutoEdit => PermissionMode::Trusted,
            PermissionMode::Trusted => PermissionMode::ReadOnly,
        };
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
        self.status_line = "Set provider/model as provider_id/model".to_string();
    }

    pub fn open_session_load_input(&mut self) {
        self.input_mode = InputMode::SessionLoadInput;
        self.session_input.clear();
        self.status_line = "Load session: enter session id".to_string();
    }

    pub fn open_speak_input(&mut self) {
        self.input_mode = InputMode::SpeakTextInput;
        self.speak_input.clear();
        self.status_line = "Speak text: enter text to synthesize".to_string();
    }

    pub fn open_command_palette(&mut self) {
        self.input_mode = InputMode::CommandPalette;
        self.command_palette.query.clear();
        self.command_palette.selected = 0;
    }

    pub fn close_overlay(&mut self) {
        self.input_mode = InputMode::Normal;
        self.command_palette.query.clear();
        self.command_palette.selected = 0;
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
        }
    }

    pub fn history_next(&mut self) {
        let Some(i) = self.history_index else {
            return;
        };
        if i + 1 >= self.input_history.len() {
            self.history_index = None;
            self.input = std::mem::take(&mut self.history_draft);
            return;
        }
        let next = i + 1;
        self.history_index = Some(next);
        if let Some(value) = self.input_history.get(next) {
            self.input = value.clone();
        }
    }

    pub fn reset_history_nav(&mut self) {
        self.history_index = None;
        self.history_draft.clear();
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
}

#[cfg(feature = "terminal")]
pub mod terminal_ui {
    use super::{InputMode, TuiState};
    use crossterm::event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers, MouseEventKind,
    };
    use crossterm::execute;
    use crossterm::terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    };
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::{Constraint, Direction, Layout};
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};
    use std::io;
    use std::time::Duration;
    use synthcode_channels::{ApprovalDecision, FrontendHandle, HarnessCommand, UndoScope};
    use unicode_width::UnicodeWidthStr;

    /// Central semantic theme (spec §2.2). All render colors derive from this.
    /// Derived/extra tokens (heading/assistant/user/tool/border_subtle) alias the
    /// semantic set and are documented here to avoid ad-hoc literals in render code.
    #[derive(Clone, Copy)]
    struct Theme {
        canvas: Color,
        surface: Color,
        surface_elevated: Color,
        border: Color,
        border_subtle: Color,
        text_primary: Color,
        text_muted: Color,
        accent: Color,
        info: Color,
        success: Color,
        warning: Color,
        error: Color,
        focus: Color,
        // derived aliases
        heading: Color,
        assistant: Color,
        user: Color,
        tool: Color,
    }

    impl Theme {
        fn detect() -> Self {
            let light = std::env::var("COLORFGBG")
                .ok()
                .and_then(|value| value.rsplit(';').next()?.parse::<u8>().ok())
                .is_some_and(|background| background >= 8);
            if light {
                Self {
                    canvas: Color::Indexed(255),
                    surface: Color::Indexed(254),
                    surface_elevated: Color::Indexed(253),
                    border: Color::Indexed(248),
                    border_subtle: Color::Indexed(251),
                    text_primary: Color::Indexed(234),
                    text_muted: Color::Indexed(241),
                    accent: Color::Indexed(25),
                    info: Color::Indexed(26),
                    success: Color::Indexed(28),
                    warning: Color::Indexed(130),
                    error: Color::Indexed(160),
                    focus: Color::Indexed(25),
                    heading: Color::Indexed(24),
                    assistant: Color::Indexed(233),
                    user: Color::Indexed(130),
                    tool: Color::Indexed(90),
                }
            } else {
                Self {
                    canvas: Color::Indexed(232),
                    surface: Color::Indexed(234),
                    surface_elevated: Color::Indexed(236),
                    border: Color::Indexed(238),
                    border_subtle: Color::Indexed(236),
                    text_primary: Color::Indexed(252),
                    text_muted: Color::Indexed(243),
                    accent: Color::Indexed(39),
                    info: Color::Indexed(75),
                    success: Color::Indexed(114),
                    warning: Color::Indexed(214),
                    error: Color::Indexed(203),
                    focus: Color::Indexed(39),
                    heading: Color::Indexed(81),
                    assistant: Color::Indexed(255),
                    user: Color::Indexed(222),
                    tool: Color::Indexed(141),
                }
            }
        }
        fn style_status(&self, status: &str) -> Style {
            let color = match status {
                "ready" | "tool_ok" | "subagent_completed" | "approval_allowed" | "voice_idle" | "stt_idle" => self.success,
                "running" | "streaming" | "tool_running" | "subagent_running" | "connecting" => self.info,
                "waiting_for_approval" | "cancel_requested" | "stt_listening" | "stt_transcribing" | "stt_downloading" | "voice_downloading" | "voice_synthesizing" | "voice_speaking" => self.warning,
                "failed" | "tool_error" | "subagent_failed" | "subagent_stopped" | "disconnected" | "recoverable_error" | "stt_error" | "voice_error" | "approval_denied" | "stopped" | "cancelled" => self.error,
                _ => self.text_muted,
            };
            Style::default().fg(color)
        }
    }


    fn input_height(input: &str, width: u16) -> u16 {
        let text_width = width.saturating_sub(7).max(1) as usize;
        let rows = input
            .split('\n')
            .map(|line| UnicodeWidthStr::width(line).max(1).div_ceil(text_width))
            .sum::<usize>()
            .clamp(1, 7);
        rows as u16 + 2
    }

    fn dispatch_palette_action(state: &mut TuiState, handle: &FrontendHandle, id: &str) {
        match id {
            "toggle_diff" => state.toggle_diff(),
            "toggle_voices" => {
                state.show_voices = !state.show_voices;
                state.show_subagents = false;
                state.sync_voice_selection();
            }
            "toggle_subagents" => {
                state.show_subagents = !state.show_subagents;
                state.show_voices = false;
                state.sync_subagent_selection();
            }
            "cycle_mode" => {
                let mode = state.cycle_mode();
                let _ = handle.cmd_tx.send(HarnessCommand::SetMode {
                    mode: super::to_channel_mode(mode),
                });
                state.status_line = format!("mode set: {:?}", state.mode);
            }
            "set_provider" => state.open_provider_input(),
            "new_session" => {
                let _ = handle.cmd_tx.send(HarnessCommand::NewSession);
                state.status_line = "requested new session".to_string();
                state.timeline.clear();
                state.diffs.clear();
                state.pending_approval = None;
            }
            "load_session" => state.open_session_load_input(),
            "undo_last_edit" => {
                let _ = handle.cmd_tx.send(HarnessCommand::Undo {
                    scope: UndoScope::LastEdit,
                });
            }
            "toggle_mute" => {
                state.toggle_mute();
                let _ = handle.cmd_tx.send(HarnessCommand::SetVoice {
                    enabled: !state.voice_muted,
                    voice_id: Some(state.active_voice.clone()),
                    muted: state.voice_muted,
                    rate: None,
                });
            }
            "speak_text" => state.open_speak_input(),
            "toggle_listening" => {
                if matches!(state.stt_status, synthcode_channels::SttStatus::Listening | synthcode_channels::SttStatus::Transcribing) {
                    let _ = handle.cmd_tx.send(HarnessCommand::StopListening);
                    state.status_line = "requested stop listening".to_string();
                } else {
                    let _ = handle.cmd_tx.send(HarnessCommand::StartListening);
                    state.status_line = "requested start listening".to_string();
                }
            }
            "cancel_turn" => {
                let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                state.status_line = "cancel_requested: turn cancel + speech stop requested (Ctrl+C to quit)".to_string();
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

    fn draw_screen(frame: &mut ratatui::Frame, state: &mut TuiState) {
        let theme = Theme::detect();
        let area = frame.area();
        frame.render_widget(
            Block::default().style(Style::default().bg(theme.canvas)),
            area,
        );

        let wide = area.width >= 106;
        let has_activity = state.turn_active;
        let mut constraints = vec![Constraint::Length(1), Constraint::Min(6)];
        if has_activity {
            constraints.push(Constraint::Length(1));
        }
        constraints.push(Constraint::Length(input_height(&state.input, area.width)));
        constraints.push(Constraint::Length(1));
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(area);

        let header_columns = if area.width >= 86 {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(30), Constraint::Length(38)])
                .split(rows[0])
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Min(0), Constraint::Length(0)])
                .split(rows[0])
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ◆ ", Style::default().fg(theme.accent)),
                Span::styled(
                    "SYNTHCODE",
                    Style::default()
                        .fg(theme.heading)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("   /   WORKBENCH", Style::default().fg(theme.text_muted)),
                Span::styled(
                    format!("   {}", state.workspace),
                    Style::default().fg(theme.border),
                ),
            ]))
            .style(Style::default().bg(theme.surface)),
            header_columns[0],
        );
        if area.width >= 86 {
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        "● ",
                        Style::default().fg(if state.turn_active {
                            theme.accent
                        } else {
                            theme.success
                        }),
                    ),
                    Span::styled(
                        if state.turn_active {
                            "WORKING  "
                        } else {
                            "READY  "
                        },
                        Style::default()
                            .fg(theme.text_primary)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{} · {}", state.provider, state.model),
                        Style::default().fg(theme.text_muted),
                    ),
                ]))
                .alignment(ratatui::layout::Alignment::Right)
                .style(Style::default().bg(theme.surface)),
                header_columns[1],
            );
        }

        if wide {
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(29), Constraint::Min(0)])
                .split(rows[1]);
            draw_inspector(frame, columns[0], state, theme);
            draw_transcript(frame, columns[1], state, theme);
        } else {
            draw_transcript(frame, rows[1], state, theme);
        }

        let mut next = 2;
        if has_activity {
            draw_activity(frame, rows[next], state, theme);
            next += 1;
        }
        draw_prompt(frame, rows[next], state, theme);
        draw_footer(frame, rows[next + 1], state, theme);
    }

    fn draw_inspector(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        theme: Theme,
    ) {
        let mut lines = vec![
            Line::from(Span::styled(
                " RUNTIME",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(" {}", state.provider),
                Style::default().fg(theme.text_primary),
            )),
            Line::from(Span::styled(
                format!(" {}", state.model),
                Style::default().fg(theme.text_muted),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " SAFETY MODE",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(" {:?}  (Ctrl+O cycle)", state.mode),
                Style::default().fg(theme.accent),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " PROVIDER / MODEL",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(" {} / {}", state.provider, state.model),
                Style::default().fg(theme.text_primary),
            )),
            Line::from(Span::styled(
                " Ctrl+L set provider/model",
                Style::default().fg(theme.border),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " VOICE",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(
                    " {} · {}",
                    state.active_voice,
                    if state.voice_muted { "voice_muted" } else { canonical_voice_status(state.voice_status) }
                ),
                Style::default().fg(theme.text_primary),
            )),
            Line::from(Span::styled(
                format!(" STT · {}", canonical_stt_status(state.stt_status)),
                Style::default().fg(theme.text_muted),
            )),
            Line::from(Span::styled(
                if let Some(partial) = &state.stt_partial {
                    format!(" partial (provisional): {}", partial)
                } else {
                    " partial: (none)".to_string()
                },
                Style::default().fg(theme.info),
            )),
            Line::from(""),
            Line::from(Span::styled(
                format!(" AGENTS · {}", state.subagents.len()),
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )),
        ];
        if state.subagents.is_empty() {
            lines.push(Line::from(Span::styled(
                " none active",
                Style::default().fg(theme.border),
            )));
        } else {
            for agent in state.subagents.values() {
                lines.push(Line::from(vec![
                    Span::styled(" ◉ ", Style::default().fg(theme.success)),
                    Span::styled(agent.role.clone(), Style::default().fg(theme.text_primary)),
                ]));
                lines.push(Line::from(Span::styled(
                    format!("   {}", agent.status),
                    Style::default().fg(theme.info),
                )));
                lines.push(Line::from(Span::styled(
                    format!("   {}", agent.summary),
                    Style::default().fg(theme.text_muted),
                )));
                lines.push(Line::from(""));
            }
        }
        lines.extend([
            Line::from(""),
            Line::from(Span::styled(
                " KEYBOARD",
                Style::default()
                    .fg(theme.text_muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(" Ctrl+P  command palette", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+O  cycle mode", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+L  provider/model", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+N  new session", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+G  load session", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+B  subagents/stop", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+T  speak text", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+Y  mic start/stop", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+D  review diff", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+U  undo edit", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" Ctrl+V  voice list", Style::default().fg(theme.text_muted))),
            Line::from(Span::styled(" ↑/↓     history / pick", Style::default().fg(theme.text_muted))),
        ]);
        let block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::default().fg(theme.border_subtle))
            .style(Style::default().bg(theme.surface));
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_transcript(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &mut TuiState,
        theme: Theme,
    ) {
        let mut lines = Vec::new();
        if let Some(pending) = &state.pending_approval {
            lines.extend([
                Line::from(""),
                Line::from(Span::styled(
                    "  PERMISSION REQUIRED",
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    format!("  {}", pending.reason),
                    Style::default().fg(theme.text_primary),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  ACTION PREVIEW",
                    Style::default().fg(theme.text_muted),
                )),
            ]);
            lines.extend(
                pending
                    .preview
                    .lines()
                    .map(|line| Line::from(format!("  {line}"))),
            );
            lines.extend([
                Line::from(""),
                Line::from(vec![
                    Span::styled("  Y ", Style::default().fg(theme.success)),
                    Span::styled("Allow once   ", Style::default().fg(theme.text_primary)),
                    Span::styled("A ", Style::default().fg(theme.success)),
                    Span::styled("Allow session   ", Style::default().fg(theme.text_primary)),
                    Span::styled("N ", Style::default().fg(theme.error)),
                    Span::styled("Deny", Style::default().fg(theme.text_primary)),
                ]),
            ]);
        } else if state.input_mode == InputMode::CommandPalette {
            lines.push(Line::from(Span::styled(
                "  Type to filter actions · Enter run · Esc close",
                Style::default().fg(theme.text_muted),
            )));
            lines.push(Line::from(Span::styled(
                format!("  > {}", state.command_palette.query),
                Style::default().fg(theme.accent),
            )));
            lines.push(Line::from(""));
            let actions = state.filtered_commands();
            if actions.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No matching commands.",
                    Style::default().fg(theme.warning),
                )));
            } else {
                for (idx, action) in actions.iter().enumerate() {
                    let selected = idx == state.command_palette.selected;
                    let avail = if action.available { "" } else { " (unavailable)" };
                    lines.push(Line::from(vec![
                        Span::styled(
                            if selected { "  ▸ " } else { "    " },
                            Style::default().fg(if selected { theme.focus } else { theme.border_subtle }),
                        ),
                        Span::styled(
                            format!("{:<44}", format!("{}{}", action.label, avail)),
                            Style::default()
                                .fg(if selected { theme.text_primary } else if action.available { theme.text_muted } else { theme.border })
                                .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                        ),
                        Span::styled(action.shortcut, Style::default().fg(theme.info)),
                    ]));
                }
            }
        } else if state.show_voices {
            lines.push(Line::from(Span::styled(
                "  ↑/↓ select · Enter choose · d download remote · Ctrl+V close",
                Style::default().fg(theme.text_muted),
            )));
            lines.push(Line::from(""));
            for (idx, voice) in state.voice_catalog.iter().enumerate() {
                let active = voice.id == state.active_voice;
                let selected = idx == state.voice_selected;
                let cache = if voice.cached { "LOCAL" } else { "REMOTE" };
                let marker = if selected { " ▸ " } else if active { " ◆ " } else { "   " };
                lines.push(Line::from(vec![
                    Span::styled(
                        marker,
                        Style::default().fg(if selected {
                            theme.accent
                        } else if active {
                            theme.success
                        } else {
                            theme.border_subtle
                        }),
                    ),
                    Span::styled(
                        format!("{:<23}", voice.id),
                        Style::default().fg(theme.text_primary).add_modifier(if selected || active {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                    ),
                    Span::styled(
                        format!(" {:<12}", format!("{:?}", voice.group)),
                        Style::default().fg(theme.text_muted),
                    ),
                    Span::styled(
                        format!("{cache:<8}"),
                        Style::default().fg(if voice.cached {
                            theme.success
                        } else {
                            theme.warning
                        }),
                    ),
                    Span::styled(
                        if !voice.cached { " [d] download" } else { "" },
                        Style::default().fg(theme.info),
                    ),
                ]));
            }
        } else if state.show_subagents {
            lines.push(Line::from(Span::styled(
                "  ↑/↓ select · Enter stop running subagent · Ctrl+B close",
                Style::default().fg(theme.text_muted),
            )));
            lines.push(Line::from(""));
            if state.subagents.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No subagents.",
                    Style::default().fg(theme.text_muted),
                )));
            } else {
                for (idx, agent) in state.subagents.values().enumerate() {
                    let selected = idx == state.subagent_selected;
                    let running = agent.status == "running" || agent.status == "pending";
                    lines.push(Line::from(vec![
                        Span::styled(
                            if selected { " ▸ " } else { "   " },
                            Style::default().fg(if selected { theme.accent } else { theme.border_subtle }),
                        ),
                        Span::styled(
                            format!("{:<18}", agent.id),
                            Style::default().fg(theme.text_primary).add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                        ),
                        Span::styled(
                            format!(" {:<10}", agent.role),
                            Style::default().fg(theme.text_muted),
                        ),
                        Span::styled(
                            format!(" {:<10}", agent.status),
                            Style::default().fg(if running { theme.warning } else { theme.success }),
                        ),
                        Span::styled(
                            if running { " [Enter] stop" } else { "" },
                            Style::default().fg(theme.error),
                        ),
                    ]));
                    lines.push(Line::from(Span::styled(
                        format!("     {}", agent.summary),
                        Style::default().fg(theme.border),
                    )));
                }
            }
        } else if state.show_diff {
            if state.diffs.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No changes to review yet.",
                    Style::default().fg(theme.text_muted),
                )));
            } else {
                let max_lines_per_diff = 80usize;
                for (path, diff) in &state.diffs {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", path),
                        Style::default()
                            .fg(theme.heading)
                            .add_modifier(Modifier::BOLD),
                    )));
                    let all: Vec<&str> = diff.lines().collect();
                    let shown = all.len().min(max_lines_per_diff);
                    lines.extend(all.iter().take(shown).map(|line| {
                        let color = if line.starts_with('+') {
                            theme.success
                        } else if line.starts_with('-') {
                            theme.error
                        } else if line.starts_with("@@") {
                            theme.info
                        } else {
                            theme.text_primary
                        };
                        Line::from(Span::styled(
                            format!("  {line}"),
                            Style::default().fg(color),
                        ))
                    }));
                    if all.len() > shown {
                        lines.push(Line::from(Span::styled(
                            format!("  … {} more line(s) (bounded preview; full diff stored in state)", all.len() - shown),
                            Style::default().fg(theme.text_muted),
                        )));
                    }
                    lines.push(Line::from(""));
                }
            }
        } else if state.timeline.is_empty() {
            lines.extend([
                Line::from(""),
                Line::from(Span::styled(
                    "                    ◆",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "         A clear view of the work. A careful hand on the code.",
                    Style::default()
                        .fg(theme.heading)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "              Tell Synthcode what you want to make.",
                    Style::default().fg(theme.text_muted),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "          Ctrl+D review   ·   Ctrl+U undo   ·   Esc interrupt",
                    Style::default().fg(theme.border),
                )),
            ]);
        } else {
            for item in &state.timeline {
                let (mark, color, body_color, body) = match item.kind.as_str() {
                    "user" => (
                        "YOU",
                        theme.user,
                        theme.text_primary,
                        item.text.trim_start_matches("> "),
                    ),
                    "assistant" => ("SYN", theme.accent, theme.assistant, item.text.as_str()),
                    "tool" => ("RUN", theme.tool, theme.text_primary, item.text.as_str()),
                    "tool_result" if item.text.starts_with("[tool_ok]") || item.text.starts_with("[ok]") => {
                        (" OK", theme.success, theme.text_primary, item.text.as_str())
                    }
                    "tool_result" => ("ERR", theme.error, theme.text_primary, item.text.as_str()),
                    "approval" if item.text.contains("approval_allowed") => (" APR", theme.success, theme.text_primary, item.text.as_str()),
                    "approval" => (" APR", theme.error, theme.text_primary, item.text.as_str()),
                    "error" => ("ERR", theme.error, theme.text_primary, item.text.as_str()),
                    _ => ("SYS", theme.info, theme.text_muted, item.text.as_str()),
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {mark}  "),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(body.to_string(), Style::default().fg(body_color)),
                ]));
                lines.push(Line::from(""));
            }
        }

        let (title, title_color) = if state.pending_approval.is_some() {
            (" PERMISSION REQUEST ", theme.warning)
        } else if state.input_mode == InputMode::CommandPalette {
            (" COMMAND PALETTE · CTRL+P ", theme.accent)
        } else if state.show_voices {
            (" VOICE LIBRARY · ↑↓ SELECT · ENTER CHOOSE · D DOWNLOAD ", theme.accent)
        } else if state.show_subagents {
            (" SUBAGENTS · ↑↓ SELECT · ENTER STOP · CTRL+B ", theme.accent)
        } else if state.show_diff {
            (" CHANGE REVIEW · CTRL+D ", theme.heading)
        } else {
            (" CONVERSATION ", theme.accent)
        };
        let block = Block::default()
            .title(title)
            .title_style(
                Style::default()
                    .fg(title_color)
                    .add_modifier(Modifier::BOLD),
            )
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.border))
            .style(Style::default().bg(theme.surface));
        let inner = block.inner(area);
        let total_lines = wrapped_line_count(&lines, inner.width);
        let paragraph = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(theme.text_primary).bg(theme.surface));
        state.scroll_max = total_lines.saturating_sub(inner.height as usize);
        if state.follow_output {
            state.scroll_offset = state.scroll_max;
        } else {
            state.scroll_offset = state.scroll_offset.min(state.scroll_max);
        }
        let scroll = state.scroll_offset.min(u16::MAX as usize) as u16;
        frame.render_widget(paragraph.scroll((scroll, 0)).block(block), area);
    }

    fn draw_activity(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        theme: Theme,
    ) {
        let spinner = ["◐", "◓", "◑", "◒"][(state.tick as usize) % 4];
        let elapsed = state
            .turn_started_at
            .map(|started| started.elapsed().as_secs_f32())
            .unwrap_or_default();
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(" {spinner} WORKING "),
                    Style::default()
                        .fg(theme.canvas)
                        .bg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", state.active_tool.as_deref().unwrap_or("thinking")),
                    Style::default().fg(theme.text_primary),
                ),
                Span::styled(
                    format!("  ·  {}", state.status_line),
                    Style::default().fg(theme.text_muted),
                ),
                Span::styled(
                    format!("  {:02}:{:04.1}", (elapsed / 60.0) as u64, elapsed % 60.0),
                    Style::default().fg(theme.info),
                ),
            ]))
            .style(Style::default().bg(theme.surface)),
            area,
        );
    }

    fn draw_prompt(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        theme: Theme,
    ) {
        let (title, border_color, lines) = match state.input_mode {
            InputMode::ProviderInput => (
                " SET PROVIDER / MODEL · provider_id/model · ENTER SENDS · ESC CANCELS ",
                theme.info,
                vec![Line::from(vec![
                    Span::styled(" ›  ", Style::default().fg(theme.info)),
                    Span::styled(state.provider_input.clone(), Style::default().fg(theme.text_primary)),
                ])],
            ),
            InputMode::SessionLoadInput => (
                " LOAD SESSION · session_id · ENTER LOADS · ESC CANCELS ",
                theme.info,
                vec![Line::from(vec![
                    Span::styled(" ›  ", Style::default().fg(theme.info)),
                    Span::styled(state.session_input.clone(), Style::default().fg(theme.text_primary)),
                ])],
            ),
            InputMode::SpeakTextInput => (
                " SPEAK TEXT · ENTER SPEAKS · ESC CANCELS ",
                theme.info,
                vec![Line::from(vec![
                    Span::styled(" ›  ", Style::default().fg(theme.info)),
                    Span::styled(state.speak_input.clone(), Style::default().fg(theme.text_primary)),
                ])],
            ),
            InputMode::CommandPalette => (
                " COMMAND PALETTE · TYPE TO FILTER · ENTER RUN · ESC CLOSE ",
                theme.accent,
                vec![Line::from(Span::styled(
                    "  Use the command palette above.",
                    Style::default().fg(theme.text_muted),
                ))],
            ),
            InputMode::Normal => {
                let cursor = "▏";
                let lines = if state.input.is_empty() {
                    vec![Line::from(vec![
                        Span::styled("  ›  ", Style::default().fg(theme.accent)),
                        Span::styled(cursor, Style::default().fg(theme.focus)),
                        Span::styled(
                            " Describe a task, ask a question, or press Ctrl+P for commands",
                            Style::default().fg(theme.border),
                        ),
                    ])]
                } else {
                    let mut out: Vec<Line> = state
                        .input
                        .split('\n')
                        .enumerate()
                        .map(|(index, line)| {
                            if index == 0 {
                                Line::from(vec![
                                    Span::styled(" ›  ", Style::default().fg(theme.accent)),
                                    Span::styled(line.to_string(), Style::default().fg(theme.text_primary)),
                                ])
                            } else {
                                Line::from(format!("    {line}"))
                            }
                        })
                        .collect();
                    // Visible cursor at end of input (end-of-buffer cursor semantics).
                    if let Some(last) = out.last_mut() {
                        last.spans.push(Span::styled(cursor, Style::default().fg(theme.focus)));
                    }
                    out
                };
                (
                    " NEW TASK · ENTER SENDS · SHIFT+ENTER ADDS A LINE · ↑/↓ HISTORY · CTRL+P COMMANDS ",
                    theme.accent,
                    lines,
                )
            }
        };

        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .title(title)
                    .title_style(Style::default().fg(border_color))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(border_color))
                    .style(Style::default().bg(theme.surface_elevated)),
            ),
            area,
        );
    }

    fn canonical_stt_status(status: synthcode_channels::SttStatus) -> &'static str {
        match status {
            synthcode_channels::SttStatus::Idle => "stt_idle",
            synthcode_channels::SttStatus::Downloading => "stt_downloading",
            synthcode_channels::SttStatus::Listening => "stt_listening",
            synthcode_channels::SttStatus::Transcribing => "stt_transcribing",
            synthcode_channels::SttStatus::Error => "stt_error",
        }
    }

    fn canonical_voice_status(status: synthcode_channels::VoiceStatus) -> &'static str {
        match status {
            synthcode_channels::VoiceStatus::Idle => "voice_idle",
            synthcode_channels::VoiceStatus::Downloading => "voice_downloading",
            synthcode_channels::VoiceStatus::Synthesizing => "voice_synthesizing",
            synthcode_channels::VoiceStatus::Speaking => "voice_speaking",
            synthcode_channels::VoiceStatus::Error => "voice_error",
        }
    }

    fn draw_footer(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        theme: Theme,
    ) {
        let scroll_label = if state.follow_output { "FOLLOW" } else { "SCROLLBACK" };
        let stt = canonical_stt_status(state.stt_status);
        let voice = canonical_voice_status(state.voice_status);
        let status_style = theme.style_status(state.status_line.split(':').next().unwrap_or("ready"));
        let mut spans = vec![
            Span::styled(" ● ", status_style),
            Span::styled(format!("{}  ", state.status_line), status_style),
            Span::styled(format!("{}  ", scroll_label), Style::default().fg(theme.accent)),
            Span::styled(format!("{voice}  "), theme.style_status(voice)),
            Span::styled(format!("{stt}  "), theme.style_status(stt)),
        ];
        if let Some(partial) = &state.stt_partial {
            spans.push(Span::styled(
                format!("(provisional STT) {}  ", partial),
                Style::default().fg(theme.info),
            ));
        }
        if state.pending_approval.is_some() {
            spans.push(Span::styled(
                "APPROVAL: Y allow-once · A allow-session · N deny  ",
                Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
            ));
        } else {
            // Render available command registry entries (key + label) for discoverability.
            let commands = super::command_actions_for_state(Some(state));
            let mut hint = String::new();
            let mut shown = 0;
            for cmd in commands.iter().filter(|c| c.available) {
                if shown >= 7 { break; }
                if shown > 0 { hint.push_str(" · "); }
                hint.push_str(cmd.shortcut);
                hint.push(' ');
                hint.push_str(cmd.label);
                shown += 1;
            }
            hint.push_str(" · Ctrl+P all commands");
            spans.push(Span::styled(hint, Style::default().fg(theme.text_muted)));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.canvas)),
            area,
        );
    }

    /// Runs the interactive TUI loop over a `FrontendHandle`, draining core events
    /// and dispatching keyboard commands (`Enter`, `Ctrl+D`, `Ctrl+M`, `Ctrl+U`, `y/n/a`, `Esc`).
    pub fn run_interactive(state: &mut TuiState, handle: &FrontendHandle) -> io::Result<()> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        loop {
            state.tick = state.tick.wrapping_add(1);
            while let Ok(evt) = handle.event_rx.try_recv() {
                state.apply_event(&evt);
            }

            terminal.draw(|frame| draw_screen(frame, state))?;

            if event::poll(Duration::from_millis(80))? {
                match event::read()? {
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
                    Event::Key(key) if key.kind == crossterm::event::KeyEventKind::Press => {
                        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                        match state.input_mode {
                            InputMode::CommandPalette => match key.code {
                                KeyCode::Esc => state.close_overlay(),
                                KeyCode::Up => {
                                    let count = state.filtered_commands().len();
                                    if count > 0 {
                                        state.command_palette.selected =
                                            state.command_palette.selected.saturating_sub(1);
                                    }
                                }
                                KeyCode::Down => {
                                    let count = state.filtered_commands().len();
                                    if count > 0 {
                                        state.command_palette.selected =
                                            (state.command_palette.selected + 1).min(count - 1);
                                    }
                                }
                                KeyCode::Backspace => {
                                    state.command_palette.query.pop();
                                    state.clamp_palette_selection();
                                }
                                KeyCode::Enter => {
                                    let actions = state.filtered_commands();
                                    if let Some(action) = actions.get(state.command_palette.selected) {
                                        let id = action.id;
                                        state.close_overlay();
                                        dispatch_palette_action(state, handle, id);
                                    } else {
                                        state.close_overlay();
                                    }
                                }
                                KeyCode::Char(ch) if !ctrl => {
                                    state.command_palette.query.push(ch);
                                    state.command_palette.selected = 0;
                                    state.clamp_palette_selection();
                                }
                                KeyCode::Char('p') if ctrl => state.close_overlay(),
                                _ => {}
                            },
                            InputMode::ProviderInput => match key.code {
                                KeyCode::Esc => {
                                    state.close_overlay();
                                    state.status_line = "provider/model unchanged".to_string();
                                }
                                KeyCode::Backspace => {
                                    state.provider_input.pop();
                                }
                                KeyCode::Enter => {
                                    let raw = state.provider_input.trim().to_string();
                                    if let Some((provider_id, model)) = raw.split_once('/') {
                                        let provider_id = provider_id.trim().to_string();
                                        let model = model.trim().to_string();
                                        if !provider_id.is_empty() && !model.is_empty() {
                                            state.provider = provider_id.clone();
                                            state.model = model.clone();
                                            let _ = handle.cmd_tx.send(HarnessCommand::SetProvider {
                                                provider_id,
                                                model: Some(model),
                                            });
                                            state.status_line =
                                                format!("provider set: {}/{}", state.provider, state.model);
                                            state.close_overlay();
                                        } else {
                                            state.status_line =
                                                "invalid provider/model (use provider_id/model)".to_string();
                                        }
                                    } else {
                                        state.status_line =
                                            "invalid provider/model (use provider_id/model)".to_string();
                                    }
                                }
                                KeyCode::Char(ch) if !ctrl => state.provider_input.push(ch),
                                _ => {}
                            },
                            InputMode::SessionLoadInput => match key.code {
                                KeyCode::Esc => {
                                    state.close_overlay();
                                    state.status_line = "session load cancelled".to_string();
                                }
                                KeyCode::Backspace => {
                                    state.session_input.pop();
                                }
                                KeyCode::Enter => {
                                    let session_id = state.session_input.trim().to_string();
                                    if session_id.is_empty() {
                                        state.status_line = "session id required".to_string();
                                    } else {
                                        let _ = handle.cmd_tx.send(HarnessCommand::LoadSession {
                                            session_id: session_id.clone(),
                                        });
                                        state.status_line = format!("requested session load: {session_id}");
                                        state.close_overlay();
                                    }
                                }
                                KeyCode::Char(ch) if !ctrl => state.session_input.push(ch),
                                _ => {}
                            },
                            InputMode::SpeakTextInput => match key.code {
                                KeyCode::Esc => {
                                    state.close_overlay();
                                    state.status_line = "speak cancelled".to_string();
                                }
                                KeyCode::Backspace => {
                                    state.speak_input.pop();
                                }
                                KeyCode::Enter => {
                                    let text = state.speak_input.trim().to_string();
                                    if text.is_empty() {
                                        state.status_line = "speak text required".to_string();
                                    } else {
                                        let _ = handle.cmd_tx.send(HarnessCommand::SpeakText { text: text.clone() });
                                        state.status_line = "requested speech".to_string();
                                        state.speak_input.clear();
                                        state.close_overlay();
                                    }
                                }
                                KeyCode::Char(ch) if !ctrl => state.speak_input.push(ch),
                                _ => {}
                            },
                            InputMode::Normal => {
                                // Voice list navigation/selection has priority when visible.
                                if state.show_voices && !ctrl {
                                    match key.code {
                                        KeyCode::Up => {
                                            state.sync_voice_selection();
                                            state.voice_selected = state.voice_selected.saturating_sub(1);
                                            continue;
                                        }
                                        KeyCode::Down => {
                                            state.sync_voice_selection();
                                            let max = state.voice_catalog.len().saturating_sub(1);
                                            state.voice_selected = (state.voice_selected + 1).min(max);
                                            continue;
                                        }
                                        KeyCode::Enter => {
                                            state.sync_voice_selection();
                                            if let Some(v) = state.voice_catalog.get(state.voice_selected) {
                                                let voice_id = v.id.clone();
                                                state.active_voice = voice_id.clone();
                                                let _ = handle.cmd_tx.send(HarnessCommand::SelectVoice { voice_id: voice_id.clone() });
                                                state.status_line = format!("selected voice: {voice_id}");
                                            }
                                            continue;
                                        }
                                        KeyCode::Char('d') => {
                                            state.sync_voice_selection();
                                            if let Some(v) = state.voice_catalog.get(state.voice_selected) {
                                                if v.cached {
                                                    state.status_line = format!("voice already cached: {}", v.id);
                                                } else {
                                                    let voice_id = v.id.clone();
                                                    let _ = handle.cmd_tx.send(HarnessCommand::DownloadVoice { voice_id: voice_id.clone() });
                                                    state.status_line = format!("downloading voice: {voice_id}");
                                                }
                                            }
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }

                                // Subagent list navigation/stop when visible.
                                if state.show_subagents && !ctrl {
                                    match key.code {
                                        KeyCode::Up => {
                                            state.sync_subagent_selection();
                                            state.subagent_selected = state.subagent_selected.saturating_sub(1);
                                            continue;
                                        }
                                        KeyCode::Down => {
                                            state.sync_subagent_selection();
                                            let max = state.subagents.len().saturating_sub(1);
                                            state.subagent_selected = (state.subagent_selected + 1).min(max);
                                            continue;
                                        }
                                        KeyCode::Enter => {
                                            state.sync_subagent_selection();
                                            if let Some(agent) = state.selected_subagent().cloned() {
                                                if agent.status == "running" || agent.status == "pending" {
                                                    let _ = handle.cmd_tx.send(HarnessCommand::StopSubagent { subagent_id: agent.id.clone() });
                                                    state.status_line = format!("requested stop subagent: {}", agent.id);
                                                } else {
                                                    state.status_line = format!("subagent {} is not running ({})", agent.id, agent.status);
                                                }
                                            } else {
                                                state.status_line = "no subagent selected".to_string();
                                            }
                                            continue;
                                        }
                                        _ => {}
                                    }
                                }

                                match key.code {
                                    KeyCode::Esc => {
                                        let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                                        let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                                        state.status_line =
                                            "cancel_requested: turn cancel + speech stop requested (Ctrl+C to quit)".to_string();
                                    }
                                    KeyCode::Char('c') if ctrl => {
                                        let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                                        let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                                        state.status_line = "stopped: exiting TUI".to_string();
                                        break;
                                    }
                                    KeyCode::Char('d') if ctrl => state.toggle_diff(),
                                    KeyCode::Char('v') if ctrl => {
                                        state.show_voices = !state.show_voices;
                                        if state.show_voices { state.show_subagents = false; }
                                        state.sync_voice_selection();
                                    }
                                    KeyCode::Char('b') if ctrl => {
                                        state.show_subagents = !state.show_subagents;
                                        if state.show_subagents { state.show_voices = false; }
                                        state.sync_subagent_selection();
                                    }
                                    KeyCode::Char('t') if ctrl => {
                                        state.open_speak_input();
                                    }
                                    KeyCode::Char('y') if ctrl => {
                                        if matches!(state.stt_status, synthcode_channels::SttStatus::Listening | synthcode_channels::SttStatus::Transcribing) {
                                            let _ = handle.cmd_tx.send(HarnessCommand::StopListening);
                                            state.status_line = "requested stop listening".to_string();
                                        } else {
                                            let _ = handle.cmd_tx.send(HarnessCommand::StartListening);
                                            state.status_line = "requested start listening".to_string();
                                        }
                                    }
                                    KeyCode::Char('m') if ctrl => {
                                        state.toggle_mute();
                                        let _ = handle.cmd_tx.send(HarnessCommand::SetVoice {
                                            enabled: !state.voice_muted,
                                            voice_id: Some(state.active_voice.clone()),
                                            muted: state.voice_muted,
                                            rate: None,
                                        });
                                    }
                                    KeyCode::Char('u') if ctrl => {
                                        let _ = handle.cmd_tx.send(HarnessCommand::Undo {
                                            scope: UndoScope::LastEdit,
                                        });
                                    }
                                    KeyCode::Char('p') if ctrl => state.open_command_palette(),
                                    KeyCode::Char('o') if ctrl => {
                                        let mode = state.cycle_mode();
                                        let _ = handle.cmd_tx.send(HarnessCommand::SetMode {
                                            mode: super::to_channel_mode(mode),
                                        });
                                        state.status_line = format!("mode set: {:?}", state.mode);
                                    }
                                    KeyCode::Char('l') if ctrl => state.open_provider_input(),
                                    KeyCode::Char('n') if ctrl => {
                                        let _ = handle.cmd_tx.send(HarnessCommand::NewSession);
                                        state.status_line = "requested new session".to_string();
                                        state.timeline.clear();
                                        state.diffs.clear();
                                        state.pending_approval = None;
                                    }
                                    KeyCode::Char('g') if ctrl => state.open_session_load_input(),
                                    KeyCode::PageUp => {
                                        state.follow_output = false;
                                        state.scroll_offset = state.scroll_offset.saturating_sub(8);
                                    }
                                    KeyCode::PageDown => {
                                        state.scroll_offset =
                                            (state.scroll_offset + 8).min(state.scroll_max);
                                        state.follow_output = state.scroll_offset >= state.scroll_max;
                                    }
                                    KeyCode::Up => {
                                        state.history_prev();
                                    }
                                    KeyCode::Down => {
                                        state.history_next();
                                    }
                                    KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                                        state.input.push('\n');
                                        state.reset_history_nav();
                                    }
                                    KeyCode::Char('y') if state.pending_approval.is_some() => {
                                        if let Some(p) = state.clear_approval() {
                                            state.status_line = format!("approval_allowed: allow_once ({})", p.call_id);
                                            state.timeline.push(super::TimelineItem { kind: "approval".to_string(), text: format!("[approval_allowed] allow_once call_id={} reason={}", p.call_id, p.reason) });
                                            let _ = handle.cmd_tx.send(HarnessCommand::ApproveToolCall {
                                                call_id: p.call_id,
                                                decision: ApprovalDecision::AllowOnce,
                                            });
                                        }
                                    }
                                    KeyCode::Char('a') if state.pending_approval.is_some() => {
                                        if let Some(p) = state.clear_approval() {
                                            state.status_line = format!("approval_allowed: allow_session ({})", p.call_id);
                                            state.timeline.push(super::TimelineItem { kind: "approval".to_string(), text: format!("[approval_allowed] allow_session call_id={} reason={}", p.call_id, p.reason) });
                                            let _ = handle.cmd_tx.send(HarnessCommand::ApproveToolCall {
                                                call_id: p.call_id,
                                                decision: ApprovalDecision::AllowSession,
                                            });
                                        }
                                    }
                                    KeyCode::Char('n') if state.pending_approval.is_some() => {
                                        if let Some(p) = state.clear_approval() {
                                            state.status_line = format!("approval_denied: {} ({})", p.reason, p.call_id);
                                            state.timeline.push(super::TimelineItem { kind: "approval".to_string(), text: format!("[approval_denied] deny call_id={} reason={}", p.call_id, p.reason) });
                                            let _ = handle.cmd_tx.send(HarnessCommand::ApproveToolCall {
                                                call_id: p.call_id,
                                                decision: ApprovalDecision::Deny {
                                                    reason: "denied in TUI".to_string(),
                                                },
                                            });
                                        }
                                    }
                                    KeyCode::Backspace => {
                                        state.input.pop();
                                        state.reset_history_nav();
                                    }
                                    KeyCode::Enter => {
                                        let text = std::mem::take(&mut state.input);
                                        if !text.trim().is_empty() {
                                            state.push_history(&text);
                                            state.reset_history_nav();
                                            state.timeline.push(super::TimelineItem {
                                                kind: "user".to_string(),
                                                text: format!("> {text}"),
                                            });
                                            let _ = handle.cmd_tx.send(HarnessCommand::SubmitPrompt {
                                                text,
                                                attachments: Vec::new(),
                                                mode: None,
                                            });
                                            state.follow_output = true;
                                        }
                                    }
                                    KeyCode::Char(ch) if !ctrl => {
                                        state.input.push(ch);
                                        state.reset_history_nav();
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        disable_raw_mode()?;
        execute!(
            terminal.backend_mut(),
            DisableMouseCapture,
            LeaveAlternateScreen
        )?;
        terminal.show_cursor()?;
        Ok(())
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
        fn wide_layout_adds_runtime_inspector_and_narrow_layout_keeps_transcript() {
            let mut state = TuiState::new("/workspace", "ollama", "coder-model");
            let narrow = render(&mut state, 80, 24);
            assert!(narrow.contains("SYNTHCODE"));
            assert!(narrow.contains("A clear view of the work"));
            assert!(!narrow.contains("RUNTIME"));

            let wide = render(&mut state, 120, 32);
            assert!(wide.contains("RUNTIME"));
            assert!(wide.contains("VOICE"));
            assert!(wide.contains("KEYBOARD"));
        }

        #[test]
        fn scrollback_stays_anchored_when_new_messages_arrive() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state
                .timeline
                .extend((0..40).map(|index| super::super::TimelineItem {
                    kind: "assistant".to_string(),
                    text: format!("response line {index}"),
                }));
            let _ = render(&mut state, 80, 18);
            assert!(state.scroll_max > 0);
            assert_eq!(state.scroll_offset, state.scroll_max);

            state.follow_output = false;
            state.scroll_offset = 2;
            state.timeline.push(super::super::TimelineItem {
                kind: "assistant".to_string(),
                text: "new streamed response".to_string(),
            });
            let _ = render(&mut state, 80, 18);
            assert_eq!(state.scroll_offset, 2);
        }

        #[test]
        fn multiline_prompt_is_visible_in_the_growing_composer() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.input = "first line\nsecond line\nthird line".to_string();
            let screen = render(&mut state, 70, 18);
            assert!(screen.contains("first line"));
            assert!(screen.contains("second line"));
            assert!(screen.contains("third line"));
        }

        #[test]
        fn wide_layout_shows_mode_and_provider_controls() {
            let mut state = TuiState::new("/workspace", "ollama", "coder-model");
            let wide = render(&mut state, 120, 32);
            assert!(wide.contains("SAFETY MODE"));
            assert!(wide.contains("Ask"));
            assert!(wide.contains("Ctrl+O cycle"));
            assert!(wide.contains("PROVIDER / MODEL"));
            assert!(wide.contains("ollama / coder-model"));
            assert!(wide.contains("Ctrl+L set provider/model"));
        }

        #[test]
        fn voice_list_toggle_renders_selection_and_download() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.show_voices = true;
            state.voice_catalog = vec![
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
            state.voice_selected = 1;
            let screen = render(&mut state, 120, 32);
            assert!(screen.contains("VOICE LIBRARY"));
            assert!(screen.contains("en_GB-remote-medium"));
            assert!(screen.contains("[d] download"));
            assert!(screen.contains("Enter choose"));
        }

        #[test]
        fn approval_rendering_shows_reason_preview_and_actions() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.pending_approval = Some(super::super::PendingApproval {
                call_id: "c1".to_string(),
                reason: "run shell command".to_string(),
                preview: "rm -rf /tmp/example".to_string(),
            });
            let screen = render(&mut state, 100, 28);
            assert!(screen.contains("PERMISSION REQUIRED"));
            assert!(screen.contains("run shell command"));
            assert!(screen.contains("rm -rf /tmp/example"));
            assert!(screen.contains("Allow once"));
            assert!(screen.contains("Allow session"));
            assert!(screen.contains("Deny"));
        }

        #[test]
        fn subagent_list_renders_stop_action_for_running() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.show_subagents = true;
            state.subagents.insert(
                "sub-1".to_string(),
                super::super::SubagentSummary {
                    id: "sub-1".to_string(),
                    role: "explorer".to_string(),
                    status: "running".to_string(),
                    summary: "searching".to_string(),
                },
            );
            state.sync_subagent_selection();
            let screen = render(&mut state, 120, 30);
            assert!(screen.contains("SUBAGENTS"));
            assert!(screen.contains("sub-1"));
            assert!(screen.contains("[Enter] stop"));
        }

        #[test]
        fn render_once_requires_existing_handle() {
            // Signature/behavior check: render_once takes (&mut TuiState, &FrontendHandle)
            // and does not fabricate a dummy handle internally.
            let _f: fn(&mut TuiState, &FrontendHandle) -> std::io::Result<()> = render_once;
        }

        #[test]
        fn command_registry_palette_renders_keys_and_availability() {
            let mut state = TuiState::new("/workspace", "ollama", "coder-model");
            state.open_command_palette();
            state.command_palette.query = "provider".to_string();
            let screen = render(&mut state, 120, 32);
            assert!(screen.contains("COMMAND PALETTE"));
            assert!(screen.contains("Set provider/model"));
            assert!(screen.contains("Ctrl+L"));
            // unavailable marker is state-dependent; command exists and is discoverable
            let actions = super::super::command_actions_for_state(Some(&state));
            assert!(actions.iter().any(|a| a.id == "set_provider" && a.key == "Ctrl+L"));
        }

        #[test]
        fn narrow_width_defers_inspector_but_keeps_prompt_and_approval_usable() {
            let mut state = TuiState::new("/workspace", "ollama", "coder-model");
            state.pending_approval = Some(super::super::PendingApproval {
                call_id: "c1".to_string(),
                reason: "run shell command".to_string(),
                preview: "echo hi".to_string(),
            });
            // width 72 (< 80 / narrow) should not render side inspector but must keep approval + prompt.
            let screen = render(&mut state, 72, 24);
            assert!(!screen.contains("RUNTIME"));
            assert!(screen.contains("PERMISSION REQUIRED"));
            assert!(screen.contains("Allow once"));
            assert!(screen.contains("NEW TASK"));
        }

        #[test]
        fn approval_pending_footer_shows_decision_keys() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.apply_event(&synthcode_channels::HarnessEvent::ApprovalRequired {
                call_id: "c1".to_string(),
                reason: "write file".to_string(),
                preview: "diff".to_string(),
            });
            let screen = render(&mut state, 120, 28);
            assert!(screen.contains("APPROVAL: Y allow-once"));
            assert!(screen.contains("A allow-session"));
            assert!(screen.contains("N deny"));
            assert!(screen.contains("waiting_for_approval"));
        }

        #[test]
        fn stt_status_footer_shows_canonical_state_and_provisional_partial() {
            let mut state = TuiState::new(".", "ollama", "coder-model");
            state.stt_status = synthcode_channels::SttStatus::Listening;
            state.stt_partial = Some("fix bu".to_string());
            let screen = render(&mut state, 120, 24);
            assert!(screen.contains("stt_listening"));
            assert!(screen.contains("(provisional STT) fix bu"));
            assert!(screen.contains("voice_idle"));
        }
    }

    /// Runs the interactive TUI using an existing frontend handle.
    ///
    /// This does not fabricate a dummy core handle; callers provide the channel.
    pub fn render_once(state: &mut TuiState, handle: &FrontendHandle) -> io::Result<()> {
        run_interactive(state, handle)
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
            touched_files: vec![],
        });
        assert_eq!(st.subagents.len(), 1);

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
        assert!(st.status_line.contains("done:"));
    }

    #[test]
    fn token_delta_appends_only_to_assistant_item() {
        let mut st = TuiState::new(".", "ollama", "m");
        st.timeline.push(TimelineItem {
            kind: "tool_result".to_string(),
            text: "[ok] done".to_string(),
        });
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
            HarnessCommand::SetProvider { provider_id, model } => {
                assert_eq!(provider_id, "openai");
                assert_eq!(model.as_deref(), Some("gpt-5"));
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
        assert!(st.status_line.contains("recoverable"));
    }
}
