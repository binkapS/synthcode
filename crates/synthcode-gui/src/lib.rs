//! Native desktop GUI built on GPUI (and planned `gpui-kit` integration). Apache-2.0.
//!
//! `GuiWorkbenchState` holds the dockable workbench state and applies `HarnessEvent`
//! updates identically to CLI/TUI/WebUI. Enable `--features gpui-native` to link GPUI.

#[cfg(feature = "gpui-kit")]
pub mod gpui_app;

use std::collections::BTreeMap;
use std::time::Instant;
use synthcode_channels::{HarnessEvent, SttStatus, VoiceStatus};
use synthcode_config::PermissionMode;
use synthcode_voice::catalog::{self, VoiceEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CenterTab {
    Timeline,
    DiffReviewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLayout {
    Unified,
    Split,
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

#[derive(Debug, Clone)]
pub struct GuiWorkbenchState {
    pub workspace: String,
    pub provider: String,
    pub model: String,
    pub mode: PermissionMode,
    pub sidebar_open: bool,
    pub bottom_drawer_open: bool,
    pub command_palette_open: bool,
    pub voice_modal_open: bool,
    pub center_tab: CenterTab,
    pub diff_layout: DiffLayout,
    pub active_voice: String,
    pub stt_model: String,
    pub voice_status: VoiceStatus,
    pub stt_status: SttStatus,
    pub voice_muted: bool,
    pub waveform_rms: f32,
    pub prompt_text: String,
    pub timeline: Vec<String>,
    pub diffs: BTreeMap<String, String>,
    pub subagents: BTreeMap<String, GuiSubagentNode>,
    pub voice_catalog: Vec<VoiceEntry>,
    pub pending_approval: Option<GuiPendingApproval>,
    pub turn_active: bool,
    pub turn_id: Option<u64>,
    pub turn_started_at: Option<Instant>,
    pub status_line: String,
}

fn is_assistant_timeline_item(item: &str) -> bool {
    !item.starts_with('[') && !item.starts_with("> ")
}

impl GuiWorkbenchState {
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
            sidebar_open: true,
            bottom_drawer_open: false,
            command_palette_open: false,
            voice_modal_open: false,
            center_tab: CenterTab::Timeline,
            diff_layout: DiffLayout::Split,
            active_voice: catalog::DEFAULT_VOICE_ID.to_string(),
            stt_model: "moonshine-base".to_string(),
            voice_status: VoiceStatus::Idle,
            stt_status: SttStatus::Idle,
            voice_muted: false,
            waveform_rms: 0.0,
            prompt_text: String::new(),
            timeline: Vec::new(),
            diffs: BTreeMap::new(),
            subagents: BTreeMap::new(),
            voice_catalog: catalog::builtin_voices(),
            pending_approval: None,
            turn_active: false,
            turn_id: None,
            turn_started_at: None,
            status_line: String::new(),
        }
    }

    /// Real elapsed seconds for the active turn (no fabricated progress).
    pub fn turn_elapsed_secs(&self) -> Option<u64> {
        self.turn_started_at.map(|t| t.elapsed().as_secs())
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { turn_id } => {
                self.turn_active = true;
                self.turn_id = Some(*turn_id);
                self.turn_started_at = Some(Instant::now());
                self.pending_approval = None;
                self.status_line = format!("running (turn {turn_id})");
            }
            HarnessEvent::TurnFinished { summary, .. } => {
                self.turn_active = false;
                self.turn_id = None;
                self.turn_started_at = None;
                self.pending_approval = None;
                self.status_line.clear();
                if !summary.is_empty() {
                    self.timeline.push(format!("[done] {summary}"));
                }
            }
            HarnessEvent::ApprovalRequired {
                call_id,
                reason,
                preview,
            } => {
                self.pending_approval = Some(GuiPendingApproval {
                    call_id: call_id.clone(),
                    reason: reason.clone(),
                    preview: preview.clone(),
                });
                self.status_line = format!("waiting_for_approval: {reason}");
                self.timeline.push(format!("[approval] {reason}"));
            }
            HarnessEvent::TokenDelta { text, .. } => {
                if let Some(last) = self.timeline.last_mut() {
                    if is_assistant_timeline_item(last) {
                        last.push_str(text);
                        return;
                    }
                }
                self.timeline.push(text.clone());
            }
            HarnessEvent::ToolRequested { tool, summary, .. } => {
                self.timeline.push(format!("[tool] {tool}: {summary}"));
            }
            HarnessEvent::ToolCompleted {
                ok, output_summary, ..
            } => {
                let tag = if *ok { "ok" } else { "err" };
                self.timeline.push(format!("[{tag}] {output_summary}"));
            }
            HarnessEvent::DiffUpdated { path, unified_diff } => {
                self.diffs.insert(path.clone(), unified_diff.clone());
                self.center_tab = CenterTab::DiffReviewer;
            }
            HarnessEvent::SubagentEvent {
                subagent_id,
                role,
                status,
                summary,
                touched_files,
            } => {
                self.subagents.insert(
                    subagent_id.clone(),
                    GuiSubagentNode {
                        id: subagent_id.clone(),
                        role: role.clone(),
                        status: status.clone(),
                        summary: summary.clone(),
                        touched_files: touched_files.clone(),
                    },
                );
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
                    self.status_line = format!("stt: {partial}");
                }
                if let Some(t) = final_text {
                    if !t.trim().is_empty() {
                        if !self.prompt_text.is_empty() {
                            self.prompt_text.push(' ');
                        }
                        self.prompt_text.push_str(t);
                    }
                    self.status_line.clear();
                }
            }
            HarnessEvent::AudioChunk { pcm_i16, .. } => {
                let floats: Vec<f32> = pcm_i16.iter().map(|s| *s as f32 / 32768.0).collect();
                self.waveform_rms = synthcode_voice::audio::rms_amplitude(&floats);
            }
            HarnessEvent::Error { message, .. } => {
                self.timeline.push(format!("[error] {message}"));
                self.status_line = format!("error: {message}");
                self.turn_active = false;
                self.turn_id = None;
                self.turn_started_at = None;
                self.pending_approval = None;
            }
        }
    }

    pub fn toggle_command_palette(&mut self) {
        self.command_palette_open = !self.command_palette_open;
    }

    pub fn toggle_voice_modal(&mut self) {
        self.voice_modal_open = !self.voice_modal_open;
    }

    pub fn toggle_diff_layout(&mut self) {
        self.diff_layout = match self.diff_layout {
            DiffLayout::Unified => DiffLayout::Split,
            DiffLayout::Split => DiffLayout::Unified,
        };
    }

    /// Mark the pending approval as resolved by a user decision (real UI action).
    pub fn resolve_approval(&mut self, label: &str) {
        self.pending_approval = None;
        self.timeline.push(format!("[approval] {label}"));
        self.status_line = format!("approval_resolved: {label}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synthcode_channels::HarnessEvent;

    #[test]
    fn workbench_reducer_and_waveform_work() {
        let mut gui = GuiWorkbenchState::new(".", "anthropic", "claude-sonnet-4");
        assert_eq!(gui.active_voice, "Zoey");
        assert_eq!(gui.stt_model, "moonshine-base");

        gui.apply_event(&HarnessEvent::DiffUpdated {
            path: "src/main.rs".into(),
            unified_diff: "+ok".into(),
        });
        assert_eq!(gui.center_tab, CenterTab::DiffReviewer);

        gui.apply_event(&HarnessEvent::AudioChunk {
            seq: 1,
            sample_rate: 24_000,
            pcm_i16: vec![16384, -16384],
        });
        assert!(gui.waveform_rms > 0.4);

        gui.toggle_diff_layout();
        assert_eq!(gui.diff_layout, DiffLayout::Unified);
    }

    #[test]
    fn approval_required_sets_pending_approval() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::ApprovalRequired {
            call_id: "call-1".into(),
            reason: "shell command".into(),
            preview: "rm -rf /tmp/x".into(),
        });
        let pending = gui.pending_approval.as_ref().expect("pending approval");
        assert_eq!(pending.call_id, "call-1");
        assert_eq!(pending.reason, "shell command");
        assert_eq!(pending.preview, "rm -rf /tmp/x");
        assert!(gui.timeline.iter().any(|l| l.contains("[approval]")));
    }

    #[test]
    fn token_delta_after_tool_item_starts_new_assistant_item() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "Hello".into(),
        });
        gui.apply_event(&HarnessEvent::ToolCompleted {
            call_id: "c1".into(),
            ok: true,
            output_summary: "done".into(),
            changed_files: vec![],
        });
        gui.apply_event(&HarnessEvent::TokenDelta {
            turn_id: 1,
            text: " world".into(),
        });
        assert_eq!(gui.timeline[0], "Hello");
        assert_eq!(gui.timeline[1], "[ok] done");
        assert_eq!(gui.timeline[2], " world");
    }

    #[test]
    fn stt_final_text_appends_to_prompt_text() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.prompt_text = "fix".into();
        gui.apply_event(&HarnessEvent::SttState {
            status: synthcode_channels::SttStatus::Idle,
            partial_text: None,
            final_text: Some("the bug".into()),
        });
        assert_eq!(gui.prompt_text, "fix the bug");
    }

    #[test]
    fn turn_started_and_finished_clear_turn_state() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::ApprovalRequired {
            call_id: "c1".into(),
            reason: "r".into(),
            preview: "p".into(),
        });
        assert!(gui.pending_approval.is_some());
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 7 });
        assert!(gui.turn_active);
        assert!(gui.pending_approval.is_none());

        gui.pending_approval = Some(GuiPendingApproval {
            call_id: "c2".into(),
            reason: "r".into(),
            preview: "p".into(),
        });
        gui.apply_event(&HarnessEvent::TurnFinished {
            turn_id: 7,
            summary: "ok".into(),
            stats: synthcode_channels::TurnStats {
                prompt_tokens: 0,
                completion_tokens: 0,
                tool_calls: 1,
                duration_ms: 10,
            },
        });
        assert!(!gui.turn_active);
        assert!(gui.pending_approval.is_none());
    }

    #[test]
    fn approval_required_then_resolved_clears_pending_and_records_state() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        gui.apply_event(&HarnessEvent::ApprovalRequired {
            call_id: "call-9".into(),
            reason: "write file".into(),
            preview: "diff preview".into(),
        });
        assert!(gui.pending_approval.is_some());
        assert!(gui.status_line.contains("waiting_for_approval"));

        // Simulates the view dispatching ApproveToolCall + resolving local state.
        gui.resolve_approval("allowed once");
        assert!(gui.pending_approval.is_none());
        assert!(gui.status_line.contains("approval_resolved"));
        assert!(gui.timeline.iter().any(|l| l == "[approval] allowed once"));
    }

    #[test]
    fn turn_timer_is_real_elapsed_time() {
        let mut gui = GuiWorkbenchState::new(".", "p", "m");
        assert!(gui.turn_elapsed_secs().is_none());
        gui.apply_event(&HarnessEvent::TurnStarted { turn_id: 1 });
        let elapsed = gui.turn_elapsed_secs().expect("elapsed");
        assert!(elapsed < 5);
        gui.apply_event(&HarnessEvent::TurnFinished {
            turn_id: 1,
            summary: String::new(),
            stats: synthcode_channels::TurnStats {
                prompt_tokens: 0,
                completion_tokens: 0,
                tool_calls: 0,
                duration_ms: 0,
            },
        });
        assert!(gui.turn_elapsed_secs().is_none());
    }
}
