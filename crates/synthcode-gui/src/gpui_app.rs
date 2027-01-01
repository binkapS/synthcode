//! Native desktop workbench rendered with `gpui-kit` (`gpui` + `gpui-base` + `gpui-component`).
//! Connected to a live `FrontendHandle` for prompt submission, mode switching, diff toggling,
//! undo, cancel, and Phonon voice selection.

use crate::{CenterTab, GuiWorkbenchState};
use gpui_kit::{component::label::Label, *};
use synthcode_channels::{FrontendHandle, HarnessCommand, UndoScope};
use synthcode_config::PermissionMode;

pub struct WorkbenchView {
    pub state: GuiWorkbenchState,
    handle: Option<FrontendHandle>,
    focus_handle: FocusHandle,
}

impl WorkbenchView {
    pub fn new(
        state: GuiWorkbenchState,
        handle: Option<FrontendHandle>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        // Poll worker events periodically so live tokens/diffs/subagents repaint automatically.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        let before_len = view.state.timeline.len() + view.state.diffs.len() + view.state.subagents.len();
                        view.drain_events();
                        let after_len = view.state.timeline.len() + view.state.diffs.len() + view.state.subagents.len();
                        if after_len != before_len {
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
        Self {
            state,
            handle,
            focus_handle,
        }
    }

    fn drain_events(&mut self) {
        if let Some(h) = &self.handle {
            while let Ok(evt) = h.event_rx.try_recv() {
                self.state.apply_event(&evt);
            }
        }
    }

    fn send(&self, cmd: HarnessCommand) {
        if let Some(h) = &self.handle {
            let _ = h.cmd_tx.send(cmd);
        }
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drain_events();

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

        let voice_rows = self
            .state
            .voice_catalog
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>();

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
                    "Ready. Use the toolbar buttons to toggle diffs, switch mode, pick a voice, or undo."
                        .to_string()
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
            "Prompt: (click window and type, Enter to send, Esc to stop)".to_string()
        } else {
            format!("Prompt: {}_", self.state.prompt_text)
        };

        div()
            .id("workbench-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control;
                match key {
                    "escape" => {
                        view.send(HarnessCommand::CancelTurn);
                        view.send(HarnessCommand::StopSpeech);
                    }
                    "backspace" => {
                        view.state.prompt_text.pop();
                    }
                    "enter" => {
                        let text = std::mem::take(&mut view.state.prompt_text);
                        if !text.trim().is_empty() {
                            view.state.timeline.push(format!("> {text}"));
                            view.send(HarnessCommand::SubmitPrompt {
                                text,
                                attachments: Vec::new(),
                                mode: None,
                            });
                        }
                    }
                    "u" if ctrl => {
                        view.send(HarnessCommand::Undo {
                            scope: UndoScope::LastEdit,
                        });
                    }
                    "space" => {
                        view.state.prompt_text.push(' ');
                    }
                    _ if !ctrl => {
                        if let Some(ch) = &event.keystroke.key_char {
                            view.state.prompt_text.push_str(ch);
                        } else if key.len() == 1 {
                            view.state.prompt_text.push_str(key);
                        }
                    }
                    _ => {}
                }
                cx.notify();
            }))
            .flex()
            .flex_col()
            .size_full()
            .p_3()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .p_2()
                    .child(Label::new(header))
                    .child(
                        div()
                            .id("btn-tab")
                            .cursor_pointer()
                            .px_2()
                            .child(Label::new("[Toggle Diff]"))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.state.center_tab = match view.state.center_tab {
                                    CenterTab::Timeline => CenterTab::DiffReviewer,
                                    CenterTab::DiffReviewer => CenterTab::Timeline,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("btn-mode")
                            .cursor_pointer()
                            .px_2()
                            .child(Label::new("[Cycle Mode]"))
                            .on_click(cx.listener(|view, _, _, cx| {
                                let (new_mode, proto_mode) = match view.state.mode {
                                    PermissionMode::ReadOnly => (PermissionMode::Ask, synthcode_channels::Mode::Ask),
                                    PermissionMode::Ask => (PermissionMode::AutoEdit, synthcode_channels::Mode::AutoEdit),
                                    PermissionMode::AutoEdit => (PermissionMode::Trusted, synthcode_channels::Mode::Trusted),
                                    PermissionMode::Trusted => (PermissionMode::ReadOnly, synthcode_channels::Mode::ReadOnly),
                                };
                                view.state.mode = new_mode;
                                view.send(HarnessCommand::SetMode { mode: proto_mode });
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("btn-undo")
                            .cursor_pointer()
                            .px_2()
                            .child(Label::new("[Undo]"))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.send(HarnessCommand::Undo {
                                    scope: UndoScope::LastEdit,
                                });
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("btn-stop")
                            .cursor_pointer()
                            .px_2()
                            .child(Label::new("[Stop]"))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.send(HarnessCommand::CancelTurn);
                                view.send(HarnessCommand::StopSpeech);
                                cx.notify();
                            })),
                    ),
            )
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
                            .gap_1()
                            .child(Label::new("Phonon Voices"))
                            .children(voice_rows.into_iter().map(|v| {
                                let vid = v.id.clone();
                                let label = if v.id == self.state.active_voice {
                                    format!("* {}", v.id)
                                } else {
                                    format!("  {}", v.id)
                                };
                                let elem_id = SharedString::from(format!("voice-{vid}"));
                                div()
                                    .id(elem_id)
                                    .cursor_pointer()
                                    .child(Label::new(label))
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        view.state.active_voice = vid.clone();
                                        view.send(HarnessCommand::SelectVoice {
                                            voice_id: vid.clone(),
                                        });
                                        cx.notify();
                                    }))
                            }))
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

/// Opens the native `gpui-kit` desktop workbench window wired to `handle`.
pub fn launch_workbench(state: GuiWorkbenchState, handle: Option<FrontendHandle>) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let initial = state.clone();
            let fe = handle;
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|cx| WorkbenchView::new(initial, fe, cx))
            })
            .detach_and_log_err(cx);
        });
}
