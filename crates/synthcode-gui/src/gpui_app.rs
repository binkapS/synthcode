//! Native desktop workbench rendered with `gpui-kit` (`gpui` + `gpui-base` + `gpui-component`).
//! Connected to a live `FrontendHandle` for prompt submission, mode switching, diff toggling,
//! undo, cancel, and Phonon voice selection.

use crate::{CenterTab, GuiWorkbenchState};
use gpui_kit::prelude::FluentBuilder;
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
                        if view.drain_events() {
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

    fn drain_events(&mut self) -> bool {
        let mut changed = false;
        if let Some(h) = &self.handle {
            while let Ok(evt) = h.event_rx.try_recv() {
                self.state.apply_event(&evt);
                changed = true;
            }
        }
        changed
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

        let workspace = self.state.workspace.clone();
        let model_line = format!("{}  /  {}", self.state.provider, self.state.model);
        let voice_name = self.state.active_voice.clone();
        let input_level = format!("MIC  {:>3.0}%", self.state.waveform_rms * 100.0);
        let mut available_voices = self.state.voice_catalog.iter().collect::<Vec<_>>();
        available_voices.sort_by_key(|voice| voice.id != voice_name);
        let voice_rows = available_voices
            .into_iter()
            .take(6)
            .map(|voice| {
                let voice_id = voice.id.clone();
                let selected = voice_id == voice_name;
                let label = if selected {
                    format!("●  {}", voice_id)
                } else {
                    format!("   {}", voice_id)
                };
                div()
                    .id(SharedString::from(format!("voice-{}", voice_id)))
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .child(Label::new(label).text_color(rgb(if selected {
                        0x55e7ff
                    } else {
                        0x9db5c4
                    })))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.state.active_voice = voice_id.clone();
                        view.send(HarnessCommand::SelectVoice {
                            voice_id: voice_id.clone(),
                        });
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        let agent_rows = self.state.subagents.values().map(|agent| {
            let id = SharedString::from(format!("agent-{}", agent.id));
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .bg(rgb(0x081521))
                .child(Label::new(format!("{}  ·  {}", agent.role, agent.status)))
                .child(Label::new(agent.summary.clone()))
        });
        let diff_rows = self
            .state
            .diffs
            .iter()
            .map(|(path, patch)| {
                (
                    path.clone(),
                    patch.lines().take(7).collect::<Vec<_>>().join("\n"),
                )
            })
            .collect::<Vec<_>>();
        let timeline_rows = self.state.timeline.iter().map(|item| {
            let (mark, tint) = if item.starts_with("[tool]") {
                ("⌘", 0xa988ff)
            } else if item.starts_with("[error]") {
                ("!", 0xff6683)
            } else if item.starts_with("[ok]") {
                ("✓", 0x63ffc4)
            } else if item.starts_with("> ") {
                ("◉", 0xff63cf)
            } else {
                ("✳", 0xd7e2d6)
            };
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap_3()
                .p_3()
                .bg(rgb(0x081521))
                .child(Label::new(mark).text_color(rgb(tint)))
                .child(Label::new(item.clone()))
        });
        let center_title = match self.state.center_tab {
            CenterTab::Timeline => "Activity",
            CenterTab::DiffReviewer => "Change review",
        };
        let mode_name = format!("{:?}", self.state.mode);
        let subagent_count = self.state.subagents.len();
        let diff_count = self.state.diffs.len();
        let voice_count = self.state.voice_catalog.len();
        let latest_activity = self
            .state
            .timeline
            .last()
            .map(|item| item.chars().take(110).collect::<String>())
            .unwrap_or_else(|| "Workspace initialized. Awaiting a task.".to_string());
        let voice_status = format!("{:?}", self.state.voice_status).to_uppercase();
        let is_timeline = self.state.center_tab == CenterTab::Timeline;
        let is_empty = if is_timeline {
            self.state.timeline.is_empty()
        } else {
            self.state.diffs.is_empty()
        };
        let prompt_line = if let Some(p) = &self.state.pending_approval {
            format!("APPROVAL: {} — {} [y=once a=session n=deny]", p.reason, p.preview.chars().take(120).collect::<String>())
        } else if self.state.prompt_text.is_empty() {
            "Describe the change you want to make…".to_string()
        } else {
            format!("{}_", self.state.prompt_text)
        };
        let welcome = is_empty && is_timeline;

        div()
            .id("workbench-root")
            .track_focus(&self.focus_handle)
            .bg(rgb(0x03070c))
            .text_color(rgb(0xd9f6ff))
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control;
                if let Some(pending) = view.state.pending_approval.clone() {
                    match key {
                        "y" | "Y" => {
                            view.send(HarnessCommand::ApproveToolCall {
                                call_id: pending.call_id,
                                decision: synthcode_channels::ApprovalDecision::AllowOnce,
                            });
                            view.state.pending_approval = None;
                            view.state.timeline.push("[approval] allowed once".to_string());
                        }
                        "a" | "A" => {
                            view.send(HarnessCommand::ApproveToolCall {
                                call_id: pending.call_id,
                                decision: synthcode_channels::ApprovalDecision::AllowSession,
                            });
                            view.state.pending_approval = None;
                            view.state.timeline.push("[approval] allowed for session".to_string());
                        }
                        "n" | "N" | "escape" => {
                            view.send(HarnessCommand::ApproveToolCall {
                                call_id: pending.call_id,
                                decision: synthcode_channels::ApprovalDecision::Deny {
                                    reason: "denied by user".to_string(),
                                },
                            });
                            view.state.pending_approval = None;
                            view.state.timeline.push("[approval] denied".to_string());
                        }
                        _ => {}
                    }
                    cx.notify();
                    return;
                }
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
            .gap_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .bg(rgb(0x07121d))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .bg(rgb(0x55e7ff))
                            .rounded_md()
                            .child(Label::new("✳").text_color(rgb(0x03131b))),
                    )
                    .child(Label::new("SYNTHCODE").text_color(rgb(0xf2fdff)).text_size(px(14.0)))
                    .child(Label::new(" / ").text_color(rgb(0x5c6674)))
                    .child(Label::new(workspace.clone()).text_color(rgb(0xa4f4ff)))
                    .child(Label::new(model_line).text_color(rgb(0x7e9db1)))
                    .child(div().flex_1())
                    .child(Label::new(format!("●  {}", mode_name)).text_color(rgb(0xa4f4ff)))
                    .child(
                        div()
                            .id("btn-tab")
                            .cursor_pointer()
                            .px_3()
                            .py_2()
                            .bg(rgb(0x0b1c29))
                            .child(Label::new(format!("Review  ·  {}", diff_count)))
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
                            .px_3()
                            .py_2()
                            .bg(rgb(0x0b1c29))
                            .child(Label::new(format!("Mode · {}", mode_name)))
                            .on_click(cx.listener(|view, _, _, cx| {
                                let (new_mode, proto_mode) = match view.state.mode {
                                    PermissionMode::ReadOnly => {
                                        (PermissionMode::Ask, synthcode_channels::Mode::Ask)
                                    }
                                    PermissionMode::Ask => (
                                        PermissionMode::AutoEdit,
                                        synthcode_channels::Mode::AutoEdit,
                                    ),
                                    PermissionMode::AutoEdit => {
                                        (PermissionMode::Trusted, synthcode_channels::Mode::Trusted)
                                    }
                                    PermissionMode::Trusted => (
                                        PermissionMode::ReadOnly,
                                        synthcode_channels::Mode::ReadOnly,
                                    ),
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
                            .px_3()
                            .py_2()
                            .bg(rgb(0x0b1c29))
                            .child(Label::new("↶"))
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
                            .px_3()
                            .py_2()
                            .bg(rgb(0x35252a))
                            .child(Label::new("Stop").text_color(rgb(0xff6683)))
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
                    .min_h_0()
                    .gap_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(224.0))
                            .gap_3()
                            .p_3()
                            .bg(rgb(0x07121d))
                            .child(Label::new("WORKSPACE").text_color(rgb(0x466477)))
                            .child(
                                div().flex().flex_col().gap_1().child(
                                    div()
                                        .p_2()
                                        .bg(rgb(0x0b1c29))
                                        .child(Label::new(format!("⌂  {}", workspace))),
                                )
                                .child(
                                    div()
                                        .p_2()
                                        .child(Label::new(format!("◷  Current session  ·  {}", mode_name))),
                                ),
                            )
                            .child(Label::new("VOICE").text_color(rgb(0x466477)))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .p_3()
                                    .bg(rgb(0x081521))
                                    .child(Label::new(format!("OUTPUT  ·  {}", voice_status)).text_color(rgb(0x63ffc4)))
                                    .child(Label::new(voice_name.clone()))
                                    .child(Label::new(format!("{}  /  {}", self.state.stt_model, input_level)).text_color(rgb(0x7e9db1))),
                            )
                            .children(voice_rows)
                            .child(Label::new(format!("DELEGATED WORK  ·  {}", subagent_count)).text_color(rgb(0x466477)))
                            .children(agent_rows)
                            .when(subagent_count == 0, |this| {
                                this.child(
                                    div()
                                        .p_3()
                                        .bg(rgb(0x081521))
                                        .child(Label::new("No active agents").text_color(rgb(0x7e9db1))),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_0()
                            .p_4()
                            .bg(rgb(0x050b12))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .pb_3()
                                    .child(Label::new(center_title).text_color(rgb(0xd9f6ff)))
                                    .child(Label::new(if is_timeline { "LIVE SESSION" } else { "PATCH SET" }).text_color(rgb(0x7e9db1)))
                                    .child(div().flex_1())
                                    .child(Label::new(format!("{} changes", diff_count)).text_color(rgb(0x9db5c4))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .px_3()
                                    .py_2()
                                    .bg(rgb(0x06131e))
                                    .child(Label::new("LATEST ACTIVITY").text_color(rgb(0x55e7ff)))
                                    .child(Label::new(latest_activity.clone()).text_color(rgb(0x7e9db1))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap_2()
                                    .p_3()
                                    .bg(rgb(0x081520))
                                    .when(welcome, |this| {
                                        this.child(Label::new("SYNTHCODE  /  LOCAL CODE INTELLIGENCE").text_color(rgb(0x55e7ff)))
                                        .child(Label::new("What should we make real?").text_color(rgb(0xf2fdff)).text_size(px(28.0)))
                                        .child(Label::new("A focused coding partner for exploring, editing, and reviewing your workspace. Describe the outcome; Synthcode will show its work as it goes.").text_color(rgb(0x9db5c4)).text_size(px(13.0)))
                                            .child(Label::new(format!("{}  /  {}  /  {} voices  /  {} changes  /  {} agents", workspace, self.state.provider, voice_count, diff_count, subagent_count)).text_color(rgb(0x55e7ff)))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_row()
                                                .gap_2()
                                                .mt_3()
                                                .child(
                                                    div()
                                                        .id("starter-map")
                                                        .cursor_pointer()
                                                        .flex_1()
                                                        .p_3()
                                                        .bg(rgb(0x0b1c29))
                                                        .rounded_lg()
                                                        .child(Label::new("⌕  Explore codebase").text_color(rgb(0xd9f6ff)))
                                                        .child(Label::new("Map key modules").text_color(rgb(0x7e9db1)))
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.state.prompt_text = "Explore this repository and map its key modules.".to_string();
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(
                                                    div()
                                                        .id("starter-bug")
                                                        .cursor_pointer()
                                                        .flex_1()
                                                        .p_3()
                                                        .bg(rgb(0x0b1c29))
                                                        .rounded_lg()
                                                        .child(Label::new("⌁  Trace a bug").text_color(rgb(0xd9f6ff)))
                                                        .child(Label::new("Find root cause").text_color(rgb(0x7e9db1)))
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.state.prompt_text = "Investigate a likely bug in this workspace and explain the root cause.".to_string();
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(
                                                    div()
                                                        .id("starter-review")
                                                        .cursor_pointer()
                                                        .flex_1()
                                                        .p_3()
                                                        .bg(rgb(0x0b1c29))
                                                        .rounded_lg()
                                                        .child(Label::new("◫  Review changes").text_color(rgb(0xd9f6ff)))
                                                        .child(Label::new("Check risks").text_color(rgb(0x7e9db1)))
                                                        .on_click(cx.listener(|view, _, _, cx| {
                                                            view.state.prompt_text = "Review current changes for correctness and edge cases.".to_string();
                                                            cx.notify();
                                                        })),
                                                ),
                                        )
                                    })
                                    .when(!is_empty && is_timeline, |this| this.children(timeline_rows))
                                    .when(!is_empty && !is_timeline, |this| {
                                        this.children(diff_rows.iter().map(|(path, preview)| {
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_1()
                                                .p_2()
                                                .bg(rgb(0x081521))
                                                .child(Label::new(format!("↳  {}", path)))
                                                .child(Label::new(preview.clone()))
                                        }))
                                    })
                                    .when(!is_timeline && is_empty, |this| {
                                        this.child(Label::new("No changes to review yet.").text_color(rgb(0x9db5c4)))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .mt_3()
                                    .p_3()
                                    .bg(rgb(0x06101a))
                                    .rounded_lg()
                                    .child(Label::new(prompt_line).text_color(rgb(0xcbd3dd)))
                                    .child(Label::new("↵  Send request                         ⌘U  Undo                         ESC  Stop").text_color(rgb(0x466477))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(266.0))
                            .gap_3()
                            .p_3()
                            .bg(rgb(0x07121d))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .child(Label::new("CHANGE REVIEW").text_color(rgb(0x466477)))
                                    .child(div().flex_1())
                                    .child(Label::new(format!("{}", diff_count)).text_color(rgb(0x55e7ff))),
                            )
                            .children(diff_rows.iter().map(|(path, preview)| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .p_2()
                                    .bg(rgb(0x081521))
                                    .child(Label::new(format!("↳  {}", path)))
                                    .child(Label::new(preview.clone()))
                            }))
                            .when(diff_count == 0, |this| {
                                this.child(
                                    div()
                                        .p_3()
                                        .bg(rgb(0x081521))
                                        .child(Label::new("No files changed").text_color(rgb(0x7e9db1))),
                                )
                            })
                            .child(Label::new("SESSION SETTINGS").text_color(rgb(0x466477)))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .p_3()
                                    .bg(rgb(0x081521))
                                    .child(Label::new(format!("Provider  ·  {}", self.state.provider)))
                                    .child(Label::new(format!("Model  ·  {}", self.state.model)).text_color(rgb(0x9db5c4)))
                                    .child(Label::new(format!("Permission  ·  {}", mode_name)).text_color(rgb(0x55e7ff))),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .bg(rgb(0x07121d))
                    .child(Label::new("●  Connected").text_color(rgb(0x63ffc4)))
                    .child(Label::new(format!("{}  /  {}", self.state.provider, self.state.model)).text_color(rgb(0x7e9db1)))
                    .child(div().flex_1())
                    .child(Label::new(format!("Voice: {}", voice_name)).text_color(rgb(0x7e9db1))),
            )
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
