//! Keyboard-first terminal UI over `synthcode-channels` (Apache-2.0).
//!
//! `TuiState` is a pure state reducer that works everywhere (including protocol parity tests).
//! Enable `--features terminal` for the live `ratatui` + `crossterm` renderer.

use std::collections::BTreeMap;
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

#[derive(Debug, Clone)]
pub struct TuiState {
    pub workspace: String,
    pub provider: String,
    pub model: String,
    pub mode: PermissionMode,
    pub show_diff: bool,
    pub show_voices: bool,
    pub voice_muted: bool,
    pub active_voice: String,
    pub voice_status: VoiceStatus,
    pub stt_status: SttStatus,
    pub input: String,
    pub timeline: Vec<TimelineItem>,
    pub diffs: BTreeMap<String, String>,
    pub subagents: BTreeMap<String, SubagentSummary>,
    pub pending_approval: Option<PendingApproval>,
    pub voice_catalog: Vec<VoiceEntry>,
    pub status_line: String,
}

impl TuiState {
    pub fn new(workspace: impl Into<String>, provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            workspace: workspace.into(),
            provider: provider.into(),
            model: model.into(),
            mode: PermissionMode::Ask,
            show_diff: false,
            show_voices: false,
            voice_muted: false,
            active_voice: catalog::DEFAULT_VOICE_ID.to_string(),
            voice_status: VoiceStatus::Idle,
            stt_status: SttStatus::Idle,
            input: String::new(),
            timeline: Vec::new(),
            diffs: BTreeMap::new(),
            subagents: BTreeMap::new(),
            pending_approval: None,
            voice_catalog: catalog::builtin_voices(),
            status_line: "Ctrl+D diff | Ctrl+M mute | Ctrl+U undo | Esc stop".to_string(),
        }
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { turn_id } => {
                self.status_line = format!("turn {turn_id} running...");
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
                self.timeline.push(TimelineItem {
                    kind: "tool".to_string(),
                    text: format!("[tool] {tool}: {summary}"),
                });
            }
            HarnessEvent::ToolCompleted {
                ok, output_summary, ..
            } => {
                let tag = if *ok { "ok" } else { "err" };
                self.timeline.push(TimelineItem {
                    kind: "tool_result".to_string(),
                    text: format!("[{tag}] {output_summary}"),
                });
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
                status, final_text, ..
            } => {
                self.stt_status = *status;
                if let Some(t) = final_text {
                    if !self.input.is_empty() {
                        self.input.push(' ');
                    }
                    self.input.push_str(t);
                }
            }
            HarnessEvent::TurnFinished { stats, .. } => {
                self.status_line = format!(
                    "done: {} tool call(s), {} ms",
                    stats.tool_calls, stats.duration_ms
                );
            }
            HarnessEvent::Error { message, .. } => {
                self.timeline.push(TimelineItem {
                    kind: "error".to_string(),
                    text: format!("[error] {message}"),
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
}

#[cfg(feature = "terminal")]
pub mod terminal_ui {
    use super::TuiState;
    use crossterm::event::{self, Event, KeyCode, KeyModifiers};
    use crossterm::execute;
    use crossterm::terminal::{
        EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    };
    use ratatui::Terminal;
    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::{Constraint, Direction, Layout};
    use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
    use std::io;
    use std::time::Duration;
    use synthcode_channels::{ApprovalDecision, FrontendHandle, HarnessCommand, UndoScope};

    /// Runs the interactive TUI loop over a `FrontendHandle`, draining core events
    /// and dispatching keyboard commands (`Enter`, `Ctrl+D`, `Ctrl+M`, `Ctrl+U`, `y/n/a`, `Esc`).
    pub fn run_interactive(state: &mut TuiState, handle: &FrontendHandle) -> io::Result<()> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        loop {
            while let Ok(evt) = handle.event_rx.try_recv() {
                state.apply_event(&evt);
            }

            terminal.draw(|f| {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Length(3),
                        Constraint::Min(8),
                        Constraint::Length(3),
                        Constraint::Length(2),
                    ])
                    .split(f.area());

                let header = format!(
                    " synthcode | {} | {}:{} | {:?} | voice: {} ({}) ",
                    state.workspace,
                    state.provider,
                    state.model,
                    state.mode,
                    state.active_voice,
                    if state.voice_muted { "muted" } else { "on" }
                );
                f.render_widget(
                    Paragraph::new(header).block(Block::default().borders(Borders::ALL)),
                    chunks[0],
                );

                let body_text = if let Some(pending) = &state.pending_approval {
                    format!(
                        "APPROVAL REQUIRED\nReason: {}\nPreview: {}\n\n[y] Allow once   [a] Allow session   [n] Deny",
                        pending.reason, pending.preview
                    )
                } else if state.show_voices {
                    state
                        .voice_catalog
                        .iter()
                        .map(|v| {
                            let mark = if v.id == state.active_voice { "*" } else { " " };
                            let cache = if v.cached { "cached" } else { "remote" };
                            format!("{mark} {:<26} {:?} ({cache})", v.id, v.group)
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                } else if state.show_diff && !state.diffs.is_empty() {
                    state
                        .diffs
                        .iter()
                        .map(|(p, d)| format!("--- {p} ---\n{d}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    state
                        .timeline
                        .iter()
                        .map(|item| item.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let title = if state.pending_approval.is_some() {
                    "Approval"
                } else if state.show_voices {
                    "Phonon Voices (Ctrl+V)"
                } else if state.show_diff {
                    "Diffs (Ctrl+D)"
                } else {
                    "Timeline"
                };
                f.render_widget(
                    Paragraph::new(body_text)
                        .wrap(Wrap { trim: false })
                        .block(Block::default().title(title).borders(Borders::ALL)),
                    chunks[1],
                );

                f.render_widget(
                    Paragraph::new(state.input.as_str())
                        .block(Block::default().title("Prompt").borders(Borders::ALL)),
                    chunks[2],
                );

                f.render_widget(Paragraph::new(state.status_line.as_str()), chunks[3]);
            })?;

            if event::poll(Duration::from_millis(50))?
                && let Event::Key(key) = event::read()?
                && key.kind == crossterm::event::KeyEventKind::Press
            {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => {
                        let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                        let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                        state.status_line = "cancelled turn (press Ctrl+C to quit)".to_string();
                    }
                    KeyCode::Char('c') if ctrl => {
                        let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                        let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                        break;
                    }
                    KeyCode::Char('d') if ctrl => state.toggle_diff(),
                    KeyCode::Char('v') if ctrl => state.show_voices = !state.show_voices,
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
                    KeyCode::Char('y') if state.pending_approval.is_some() => {
                        if let Some(p) = state.clear_approval() {
                            let _ = handle.cmd_tx.send(HarnessCommand::ApproveToolCall {
                                call_id: p.call_id,
                                decision: ApprovalDecision::AllowOnce,
                            });
                        }
                    }
                    KeyCode::Char('a') if state.pending_approval.is_some() => {
                        if let Some(p) = state.clear_approval() {
                            let _ = handle.cmd_tx.send(HarnessCommand::ApproveToolCall {
                                call_id: p.call_id,
                                decision: ApprovalDecision::AllowSession,
                            });
                        }
                    }
                    KeyCode::Char('n') if state.pending_approval.is_some() => {
                        if let Some(p) = state.clear_approval() {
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
                    }
                    KeyCode::Enter => {
                        let text = std::mem::take(&mut state.input);
                        if !text.trim().is_empty() {
                            state.timeline.push(super::TimelineItem {
                                kind: "user".to_string(),
                                text: format!("> {text}"),
                            });
                            let _ = handle.cmd_tx.send(HarnessCommand::SubmitPrompt {
                                text,
                                attachments: Vec::new(),
                                mode: None,
                            });
                        }
                    }
                    KeyCode::Char(ch) if !ctrl => state.input.push(ch),
                    _ => {}
                }
            }
        }

        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
        terminal.show_cursor()?;
        Ok(())
    }

    pub fn render_once(state: &mut TuiState) -> io::Result<()> {
        let (fe, _core) = synthcode_channels::in_proc_channel();
        run_interactive(state, &fe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthcode_channels::TurnStats;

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
}
