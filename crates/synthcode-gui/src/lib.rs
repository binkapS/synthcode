//! Native desktop GUI built on GPUI (and planned `gpui-kit` integration). Apache-2.0.
//!
//! `GuiWorkbenchState` holds the dockable workbench state and applies `HarnessEvent`
//! updates identically to CLI/TUI/WebUI. Enable `--features gpui-native` to link GPUI.

#[cfg(feature = "gpui-kit")]
pub mod gpui_app;

use std::collections::BTreeMap;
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
        }
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { .. } => {
                self.turn_active = true;
                self.pending_approval = None;
            }
            HarnessEvent::TurnFinished { summary, .. } => {
                self.turn_active = false;
                self.pending_approval = None;
                if !summary.is_empty() {
                    self.timeline.push(format!("[done] {summary}"));
                }
            }
            HarnessEvent::ApprovalRequired { call_id, reason, preview } => {
                self.pending_approval = Some(GuiPendingApproval {
                    call_id: call_id.clone(),
                    reason: reason.clone(),
                    preview: preview.clone(),
                });
                self.timeline.push(format!("[approval] {reason}"));
            }
            HarnessEvent::TokenDelta { text, .. } => {
                if let Some(last) = self.timeline.last_mut()
                    && !last.starts_with('[')
                {
                    last.push_str(text);
                } else {
                    self.timeline.push(text.clone());
                }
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
                status, final_text, ..
            } => {
                self.stt_status = *status;
                if let Some(t) = final_text {
                    if !self.prompt_text.is_empty() {
                        self.prompt_text.push(' ');
                    }
                    self.prompt_text.push_str(t);
                }
            }
            HarnessEvent::AudioChunk { pcm_i16, .. } => {
                let floats: Vec<f32> = pcm_i16.iter().map(|s| *s as f32 / 32768.0).collect();
                self.waveform_rms = synthcode_voice::audio::rms_amplitude(&floats);
            }
            HarnessEvent::Error { message, .. } => {
                self.timeline.push(format!("[error] {message}"));
                self.turn_active = false;
                self.pending_approval = None;
            }
            _ => {}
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
