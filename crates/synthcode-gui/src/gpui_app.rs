//! Native desktop workbench rendered with `gpui-kit` (`gpui` + `gpui-base` + `gpui-component`).

use crate::{CenterTab, GuiWorkbenchState};
use gpui_kit::{component::label::Label, *};

pub struct WorkbenchView {
    pub state: GuiWorkbenchState,
}

impl WorkbenchView {
    pub fn new(state: GuiWorkbenchState) -> Self {
        Self { state }
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let header = format!(
            "synthcode | {} | {}:{} | {:?} | voice: {} | stt: {} | rms: {:.2}",
            self.state.workspace,
            self.state.provider,
            self.state.model,
            self.state.mode,
            self.state.active_voice,
            self.state.stt_model,
            self.state.waveform_rms
        );

        let voice_summary = self
            .state
            .voice_catalog
            .iter()
            .take(8)
            .map(|v| {
                if v.id == self.state.active_voice {
                    format!("* {}", v.id)
                } else {
                    format!("  {}", v.id)
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let subagents_summary = if self.state.subagents.is_empty() {
            "(none)".to_string()
        } else {
            self.state
                .subagents
                .values()
                .map(|s| format!("{} [{}] {}", s.role, s.status, s.summary))
                .collect::<Vec<_>>()
                .join("\n")
        };

        let center_title = match self.state.center_tab {
            CenterTab::Timeline => "Timeline",
            CenterTab::DiffReviewer => "Diff Reviewer",
        };

        let center_body = match self.state.center_tab {
            CenterTab::Timeline => {
                if self.state.timeline.is_empty() {
                    "Ready. Enter a prompt or press Ctrl+Space for Moonshine STT.".to_string()
                } else {
                    self.state.timeline.join("\n")
                }
            }
            CenterTab::DiffReviewer => {
                if self.state.diffs.is_empty() {
                    "No diffs yet.".to_string()
                } else {
                    self.state
                        .diffs
                        .iter()
                        .map(|(p, d)| format!("--- {p} ---\n{d}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
        };

        let prompt_line = if self.state.prompt_text.is_empty() {
            "Prompt: (empty)".to_string()
        } else {
            format!("Prompt: {}", self.state.prompt_text)
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .p_3()
            .gap_2()
            .child(div().p_2().child(Label::new(header)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(220.0))
                            .gap_2()
                            .child(Label::new("Phonon Voices"))
                            .child(Label::new(voice_summary))
                            .child(Label::new("Subagents"))
                            .child(Label::new(subagents_summary)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_2()
                            .child(Label::new(center_title))
                            .child(Label::new(center_body)),
                    ),
            )
            .child(div().p_2().child(Label::new(prompt_line)))
    }
}

/// Opens the native `gpui-kit` desktop workbench window.
pub fn launch_workbench(state: GuiWorkbenchState) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let initial = state.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| WorkbenchView::new(initial))
            })
            .detach_and_log_err(cx);
        });
}
