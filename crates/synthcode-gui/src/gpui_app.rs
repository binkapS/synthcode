//! Native desktop workbench rendered with `gpui-kit` (`gpui` + `gpui-base` + `gpui-component`).
//! Connected to a live `FrontendHandle` for prompt submission, mode switching, diff toggling,
//! undo, cancel, and Phonon voice selection.

use crate::{CenterTab, GuiWorkbenchState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{component::label::Label, *};
use synthcode_channels::{ApprovalDecision, FrontendHandle, HarnessCommand, UndoScope};
use synthcode_config::PermissionMode;

// Semantic palette (spec §2.3). Color literals live only inside this module.
#[allow(dead_code)]
mod theme {
    use gpui_kit::{rgb, Rgba};
    // Core tokens (spec names): CANVAS, SURFACE, SURFACE_ELEVATED, BORDER,
    // TEXT_PRIMARY, TEXT_MUTED, ACCENT, INFO, SUCCESS, WARNING, ERROR, FOCUS.
    #[inline] pub fn canvas() -> Rgba { rgb(0x03070c) }
    #[inline] pub fn canvas_alt() -> Rgba { rgb(0x07121d) }
    #[inline] pub fn surface() -> Rgba { rgb(0x081521) }
    #[inline] pub fn surface_alt() -> Rgba { rgb(0x050b12) }
    #[inline] pub fn surface_elevated() -> Rgba { rgb(0x0b1c29) }
    #[inline] pub fn surface_deep() -> Rgba { rgb(0x06101a) }
    #[inline] pub fn surface_focus() -> Rgba { rgb(0x0a1a28) }
    #[inline] pub fn surface_info() -> Rgba { rgb(0x06131e) }
    #[inline] pub fn border() -> Rgba { rgb(0x1d2f3b) }
    #[inline] pub fn border_strong() -> Rgba { rgb(0x2a3a46) }
    #[inline] pub fn text_primary() -> Rgba { rgb(0xd9f6ff) }
    #[inline] pub fn text_muted() -> Rgba { rgb(0x7e9db1) }
    #[inline] pub fn text_secondary() -> Rgba { rgb(0x9db5c4) }
    #[inline] pub fn text_faint() -> Rgba { rgb(0x466477) }
    #[inline] pub fn text_inverse() -> Rgba { rgb(0x03131b) }
    #[inline] pub fn accent() -> Rgba { rgb(0x55e7ff) }
    #[inline] pub fn accent_soft() -> Rgba { rgb(0xa4f4ff) }
    #[inline] pub fn info() -> Rgba { rgb(0x9ab7ff) }
    #[inline] pub fn success() -> Rgba { rgb(0x63ffc4) }
    #[inline] pub fn warning() -> Rgba { rgb(0xffd166) }
    #[inline] pub fn error() -> Rgba { rgb(0xff6683) }
    #[inline] pub fn focus() -> Rgba { rgb(0x55e7ff) }
    #[inline] pub fn danger_bg() -> Rgba { rgb(0x35252a) }
    #[inline] pub fn success_bg() -> Rgba { rgb(0x1d3b2a) }
    #[inline] pub fn warn_bg() -> Rgba { rgb(0x2a1f08) }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveInput {
    Prompt,
    Speak,
    SessionId,
}

pub struct WorkbenchView {
    pub state: GuiWorkbenchState,
    handle: Option<FrontendHandle>,
    focus_handle: FocusHandle,
    editor_focus: FocusHandle,
    editor_cursor: usize,
    editor_anchor: usize,
    active_input: ActiveInput,
    speak_text: String,
    speak_cursor: usize,
    speak_anchor: usize,
    session_id_input: String,
    session_cursor: usize,
    session_anchor: usize,
    // Internal clipboard fallback (GPUI clipboard integration is platform-dependent;
    // this keeps copy/cut/paste reliable inside the workbench).
    clipboard: String,
}

impl WorkbenchView {
    pub fn new(
        state: GuiWorkbenchState,
        handle: Option<FrontendHandle>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let editor_focus = cx.focus_handle();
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
            editor_focus,
            editor_cursor: 0,
            editor_anchor: 0,
            active_input: ActiveInput::Prompt,
            speak_text: String::new(),
            speak_cursor: 0,
            speak_anchor: 0,
            session_id_input: String::new(),
            session_cursor: 0,
            session_anchor: 0,
            clipboard: String::new(),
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
        if changed {
            self.clamp_cursor();
        }
        changed
    }

    fn send(&self, cmd: HarnessCommand) {
        if let Some(h) = &self.handle {
            let _ = h.cmd_tx.send(cmd);
        }
    }

    fn clamp_cursor(&mut self) {
        Self::clamp_cursor_pair(&self.state.prompt_text, &mut self.editor_cursor, &mut self.editor_anchor);
        Self::clamp_cursor_pair(&self.speak_text, &mut self.speak_cursor, &mut self.speak_anchor);
        Self::clamp_cursor_pair(&self.session_id_input, &mut self.session_cursor, &mut self.session_anchor);
    }

    fn clamp_cursor_pair(text: &str, cursor: &mut usize, anchor: &mut usize) {
        let len = text.len();
        if *cursor > len { *cursor = len; }
        if *anchor > len { *anchor = len; }
        while *cursor > 0 && !text.is_char_boundary(*cursor) { *cursor -= 1; }
        while *anchor > 0 && !text.is_char_boundary(*anchor) { *anchor -= 1; }
    }

    fn active_text_mut(&mut self) -> (&mut String, &mut usize, &mut usize) {
        match self.active_input {
            ActiveInput::Prompt => (&mut self.state.prompt_text, &mut self.editor_cursor, &mut self.editor_anchor),
            ActiveInput::Speak => (&mut self.speak_text, &mut self.speak_cursor, &mut self.speak_anchor),
            ActiveInput::SessionId => (&mut self.session_id_input, &mut self.session_cursor, &mut self.session_anchor),
        }
    }

    fn selection_range(cursor: usize, anchor: usize) -> Option<(usize, usize)> {
        if cursor == anchor { None } else { Some((cursor.min(anchor), cursor.max(anchor))) }
    }

    fn delete_selection(&mut self) -> bool {
        self.clamp_cursor();
        let (buf, cursor, anchor) = self.active_text_mut();
        let Some((start, end)) = Self::selection_range(*cursor, *anchor) else { return false; };
        buf.drain(start..end);
        *cursor = start;
        *anchor = start;
        true
    }

    fn insert_text(&mut self, text: &str) {
        self.clamp_cursor();
        self.delete_selection();
        let (buf, cursor, anchor) = self.active_text_mut();
        buf.insert_str(*cursor, text);
        *cursor += text.len();
        *anchor = *cursor;
    }

    fn backspace(&mut self) {
        self.clamp_cursor();
        if self.delete_selection() { return; }
        let (buf, cursor, anchor) = self.active_text_mut();
        if *cursor == 0 { return; }
        let mut prev = *cursor - 1;
        while prev > 0 && !buf.is_char_boundary(prev) { prev -= 1; }
        buf.drain(prev..*cursor);
        *cursor = prev;
        *anchor = prev;
    }

    fn delete_forward(&mut self) {
        self.clamp_cursor();
        if self.delete_selection() { return; }
        let (buf, cursor, anchor) = self.active_text_mut();
        let len = buf.len();
        if *cursor >= len { return; }
        let mut next = *cursor + 1;
        while next < len && !buf.is_char_boundary(next) { next += 1; }
        buf.drain(*cursor..next);
        *anchor = *cursor;
    }

    fn move_left(&mut self, select: bool) {
        self.clamp_cursor();
        let (buf, cursor, anchor) = self.active_text_mut();
        if !select {
            if let Some((start, _)) = Self::selection_range(*cursor, *anchor) {
                *cursor = start; *anchor = start; return;
            }
        }
        if *cursor == 0 { if !select { *anchor = 0; } return; }
        let mut prev = *cursor - 1;
        while prev > 0 && !buf.is_char_boundary(prev) { prev -= 1; }
        *cursor = prev;
        if !select { *anchor = *cursor; }
    }

    fn move_right(&mut self, select: bool) {
        self.clamp_cursor();
        let (buf, cursor, anchor) = self.active_text_mut();
        let len = buf.len();
        if !select {
            if let Some((_, end)) = Self::selection_range(*cursor, *anchor) {
                *cursor = end; *anchor = end; return;
            }
        }
        if *cursor >= len { if !select { *anchor = len; } return; }
        let mut next = *cursor + 1;
        while next < len && !buf.is_char_boundary(next) { next += 1; }
        *cursor = next;
        if !select { *anchor = *cursor; }
    }

    fn move_home(&mut self, select: bool) {
        let (_buf, cursor, anchor) = self.active_text_mut();
        *cursor = 0;
        if !select { *anchor = 0; }
    }

    fn move_end(&mut self, select: bool) {
        let (buf, cursor, anchor) = self.active_text_mut();
        *cursor = buf.len();
        if !select { *anchor = *cursor; }
    }

    fn select_all(&mut self) {
        let (buf, cursor, anchor) = self.active_text_mut();
        *anchor = 0;
        *cursor = buf.len();
    }

    fn selected_text(&mut self) -> Option<String> {
        self.clamp_cursor();
        let (buf, cursor, anchor) = self.active_text_mut();
        let (start, end) = Self::selection_range(*cursor, *anchor)?;
        Some(buf[start..end].to_string())
    }

    fn submit_prompt(&mut self) {
        let text = self.state.prompt_text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.state.timeline.push(format!("> {text}"));
        self.state.prompt_text.clear();
        self.editor_cursor = 0;
        self.editor_anchor = 0;
        self.send(HarnessCommand::SubmitPrompt {
            text,
            attachments: Vec::new(),
            mode: None,
        });
    }

    fn submit_speak(&mut self) {
        let text = self.speak_text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.send(HarnessCommand::SpeakText { text: text.clone() });
        self.state.status_line = format!("speaking: {}", text.chars().take(60).collect::<String>());
        self.speak_text.clear();
        self.speak_cursor = 0;
        self.speak_anchor = 0;
    }

    fn submit_load_session(&mut self) {
        let session_id = self.session_id_input.trim().to_string();
        if session_id.is_empty() {
            return;
        }
        self.send(HarnessCommand::LoadSession {
            session_id: session_id.clone(),
        });
        self.state.status_line = format!("loading session {session_id}");
        self.session_id_input.clear();
        self.session_cursor = 0;
        self.session_anchor = 0;
    }

    fn approve(&mut self, decision: ApprovalDecision) {
        let Some(pending) = self.state.pending_approval.clone() else {
            return;
        };
        let label = match &decision {
            ApprovalDecision::AllowOnce => "allowed once",
            ApprovalDecision::AllowSession => "allowed for session",
            ApprovalDecision::Deny { .. } => "denied",
        };
        self.send(HarnessCommand::ApproveToolCall {
            call_id: pending.call_id,
            decision,
        });
        self.state.resolve_approval(label);
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drain_events();
        self.clamp_cursor();

        let workspace = self.state.workspace.clone();
        let model_line = format!("{}  /  {}", self.state.provider, self.state.model);
        let voice_name = self.state.active_voice.clone();
        let output_level = format!("VOICE  {:>3.0}%", self.state.waveform_rms * 100.0);
        let mut available_voices = self.state.voice_catalog.iter().cloned().collect::<Vec<_>>();
        available_voices.sort_by(|a, b| (a.id != voice_name).cmp(&(b.id != voice_name)).then(a.id.cmp(&b.id)));
        let voice_rows = available_voices
            .into_iter()
            .map(|voice| {
                let voice_id = voice.id.clone();
                let selected = voice_id == voice_name;
                let cached = voice.cached;
                let label = if selected {
                    format!("●  {}", voice_id)
                } else {
                    format!("   {}", voice_id)
                };
                let mut row = div()
                    .id(SharedString::from(format!("voice-{}", voice_id)))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("voice-select-{}", voice_id)))
                        .cursor_pointer()
                        .flex_1()
                        .child(Label::new(label).text_color(rgb(if selected { 0x55e7ff } else { 0x9db5c4 })))
                        .on_click(cx.listener({
                            let voice_id = voice_id.clone();
                            move |view, _, _, cx| {
                                view.state.active_voice = voice_id.clone();
                                view.send(HarnessCommand::SelectVoice {
                                    voice_id: voice_id.clone(),
                                });
                                cx.notify();
                            }
                        })),
                );
                if !cached {
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("voice-dl-{}", voice_id)))
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .bg(theme::surface_elevated())
                            .child(Label::new("Download").text_color(theme::text_secondary()))
                            .on_click(cx.listener({
                                let voice_id = voice_id.clone();
                                move |view, _, _, cx| {
                                    view.send(HarnessCommand::DownloadVoice {
                                        voice_id: voice_id.clone(),
                                    });
                                    view.state.status_line = format!("downloading voice {voice_id}");
                                    cx.notify();
                                }
                            })),
                    );
                } else {
                    row = row.child(Label::new("cached").text_color(theme::text_faint()));
                }
                row
            })
            .collect::<Vec<_>>();

        let agent_rows = self
            .state
            .subagents
            .values()
            .cloned()
            .map(|agent| {
                let id = SharedString::from(format!("agent-{}", agent.id));
                let mut row = div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_2()
                    .bg(theme::surface())
                    .child(Label::new(format!("{}  ·  {}", agent.role, agent.status)))
                    .child(Label::new(agent.summary.clone()));
                if agent.status == "running" {
                    let subagent_id = agent.id.clone();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("stop-{}", subagent_id)))
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .bg(theme::danger_bg())
                            .child(Label::new("Stop agent").text_color(theme::error()))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.send(HarnessCommand::StopSubagent {
                                    subagent_id: subagent_id.clone(),
                                });
                                view.state.status_line = format!("stopping subagent {subagent_id}");
                                cx.notify();
                            })),
                    );
                }
                row
            })
            .collect::<Vec<_>>();

        let diff_rows = self
            .state
            .diffs
            .iter()
            .map(|(path, patch)| (path.clone(), patch.lines().take(7).collect::<Vec<_>>().join("\n")))
            .collect::<Vec<_>>();

        let timeline_rows = self
            .state
            .timeline
            .iter()
            .map(|item| {
                let (mark, tint) = if item.starts_with("[tool]") {
                    ("⌘", 0xa988ff)
                } else if item.starts_with("[error]") {
                    ("!", 0xff6683)
                } else if item.starts_with("[ok]") {
                    ("✓", 0x63ffc4)
                } else if item.starts_with("> ") {
                    ("◉", 0xff63cf)
                } else if item.starts_with("[approval]") {
                    ("?", 0xffd166)
                } else if item.starts_with("[done]") {
                    ("●", 0x63ffc4)
                } else {
                    ("✳", 0xd7e2d6)
                };
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap_3()
                    .p_3()
                    .bg(theme::surface())
                    .child(Label::new(mark).text_color(rgb(tint)))
                    .child(Label::new(item.clone()))
            })
            .collect::<Vec<_>>();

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
            .cloned()
            .or_else(|| {
                if self.state.status_line.is_empty() {
                    None
                } else {
                    Some(self.state.status_line.clone())
                }
            })
            .unwrap_or_else(|| "Workspace initialized. Awaiting a task.".to_string());
        let voice_status = format!("{:?}", self.state.voice_status).to_uppercase();
        let is_timeline = self.state.center_tab == CenterTab::Timeline;
        let is_empty = if is_timeline { self.state.timeline.is_empty() } else { self.state.diffs.is_empty() };
        let welcome = is_empty && is_timeline;

        let prompt_text = self.state.prompt_text.clone();
        let cursor = self.editor_cursor.min(prompt_text.len());
        let anchor = self.editor_anchor.min(prompt_text.len());
        let editor_display = if prompt_text.is_empty() {
            "Describe the change you want to make…".to_string()
        } else if let Some((start, end)) = Self::selection_range(cursor, anchor) {
            let (a, rest) = prompt_text.split_at(start);
            let (sel, b) = rest.split_at(end - start);
            format!("{a}[{sel}]|{b}")
        } else {
            let (before, after) = prompt_text.split_at(cursor);
            format!("{before}|{after}")
        };
        let editor_empty = prompt_text.is_empty();
        let editor_focused = self.editor_focus.is_focused(window);

        let turn_elapsed = self.state.turn_elapsed_secs();
        let running_label = match (self.state.turn_active, self.state.turn_id, turn_elapsed) {
            (true, Some(id), Some(secs)) => format!("●  running  ·  turn {id}  ·  {secs}s"),
            (true, Some(id), None) => format!("●  running  ·  turn {id}"),
            (true, _, _) => "●  running".to_string(),
            (false, _, _) => "●  ready".to_string(),
        };

        let pending = self.state.pending_approval.clone();

        let bottom_drawer_open = self.state.bottom_drawer_open;
        let bottom_lines = self.state.timeline.iter().rev().take(8).cloned().collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>();

        div()
            .id("workbench-root")
            .track_focus(&self.focus_handle)
            .bg(theme::canvas())
            .text_color(theme::text_primary())
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                let key = event.keystroke.key.as_str();
                let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                // Global approval keys work regardless of editor focus.
                if view.state.pending_approval.is_some() {
                    match key {
                        "y" | "Y" => view.approve(ApprovalDecision::AllowOnce),
                        "a" | "A" => view.approve(ApprovalDecision::AllowSession),
                        "n" | "N" | "escape" => view.approve(ApprovalDecision::Deny {
                            reason: "denied by user".to_string(),
                        }),
                        _ => {}
                    }
                    cx.notify();
                    return;
                }
                match key {
                    "escape" => {
                        view.send(HarnessCommand::CancelTurn);
                        view.send(HarnessCommand::StopSpeech);
                        view.state.status_line = "cancel_requested".to_string();
                        cx.notify();
                    }
                    "u" if ctrl => {
                        view.send(HarnessCommand::Undo {
                            scope: UndoScope::LastEdit,
                        });
                        cx.notify();
                    }
                    _ => {}
                }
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
                    .bg(theme::canvas_alt())
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .bg(theme::accent())
                            .rounded_md()
                            .child(Label::new("✳").text_color(theme::text_inverse())),
                    )
                    .child(Label::new("SYNTHCODE").text_color(theme::text_primary()).text_size(px(14.0)))
                    .child(Label::new(" / ").text_color(theme::text_faint()))
                    .child(Label::new(workspace.clone()).text_color(theme::accent_soft()))
                    .child(Label::new(model_line.clone()).text_color(theme::text_muted()))
                    .child(div().flex_1())
                    .child(Label::new(format!("●  {}", mode_name)).text_color(theme::accent_soft()))
                    .child(
                        div()
                            .id("btn-tab")
                            .cursor_pointer()
                            .px_3()
                            .py_2()
                            .bg(theme::surface_elevated())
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
                            .bg(theme::surface_elevated())
                            .child(Label::new(format!("Mode · {}", mode_name)))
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
                            .px_3()
                            .py_2()
                            .bg(theme::surface_elevated())
                            .child(Label::new("↶"))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.send(HarnessCommand::Undo { scope: UndoScope::LastEdit });
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("btn-stop")
                            .cursor_pointer()
                            .px_3()
                            .py_2()
                            .bg(theme::danger_bg())
                            .child(Label::new("Stop").text_color(theme::error()))
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.send(HarnessCommand::CancelTurn);
                                view.send(HarnessCommand::StopSpeech);
                                view.state.status_line = "cancel_requested".to_string();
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
                            .w(px(260.0))
                            .gap_3()
                            .p_3()
                            .bg(theme::canvas_alt())
                            .child(Label::new("WORKSPACE").text_color(theme::text_faint()))
                            .child(
                                div().flex().flex_col().gap_1()
                                    .child(div().p_2().bg(theme::surface_elevated()).child(Label::new(format!("⌂  {}", workspace))))
                                    .child(div().p_2().child(Label::new(format!("◷  Current session  ·  {}", mode_name)))),
                            )
                            .child(Label::new("VOICE").text_color(theme::text_faint()))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .p_3()
                                    .bg(theme::surface())
                                    .child(Label::new(format!("OUTPUT  ·  {}", voice_status)).text_color(theme::success()))
                                    .child(Label::new(voice_name.clone()))
                                    .child(Label::new(format!("{}  /  {}", self.state.stt_model, output_level)).text_color(theme::text_muted()))
                                    .child(
                                        div().flex().flex_row().gap_2()
                                            .child(div().id("btn-listen-start").cursor_pointer().px_2().py_1().bg(theme::success_bg()).rounded_md()
                                                .child(Label::new("Start mic").text_color(theme::success()))
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.send(HarnessCommand::StartListening);
                                                    view.state.status_line = "start listening requested".to_string();
                                                    cx.notify();
                                                })))
                                            .child(div().id("btn-listen-stop").cursor_pointer().px_2().py_1().bg(theme::danger_bg()).rounded_md()
                                                .child(Label::new("Stop mic").text_color(theme::error()))
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.send(HarnessCommand::StopListening);
                                                    view.state.status_line = "stop listening requested".to_string();
                                                    cx.notify();
                                                })))
                                    )
                                    .child(Label::new(format!("STT  ·  {:?}", self.state.stt_status)).text_color(theme::text_muted()))
                                    .child(
                                        div().flex().flex_col().gap_1()
                                            .child(Label::new("Speak text").text_color(theme::text_faint()))
                                            .child(
                                                div().id("speak-input").cursor_text().p_2().bg(theme::surface_elevated()).rounded_md()
                                                    .border_1().border_color(rgb(if self.active_input == ActiveInput::Speak { 0x55e7ff } else { 0x1d2f3b }))
                                                    .child(Label::new(if self.speak_text.is_empty() { "Text to speak…".to_string() } else {
                                                        let c = self.speak_cursor.min(self.speak_text.len());
                                                        let (b,a)=self.speak_text.split_at(c); format!("{b}|{a}")
                                                    }).text_color(rgb(if self.speak_text.is_empty() { 0x7e9db1 } else { 0xcbd3dd })))
                                                    .on_mouse_down(MouseButton::Left, cx.listener(|view, _, window, cx| {
                                                        view.active_input = ActiveInput::Speak;
                                                        window.focus(&view.editor_focus, cx);
                                                        cx.notify();
                                                    }))
                                            )
                                            .child(
                                                div().flex().flex_row().gap_2()
                                                    .child(div().id("btn-speak").cursor_pointer().px_2().py_1().bg(theme::surface_elevated()).rounded_md()
                                                        .child(Label::new("Speak").text_color(theme::accent()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.submit_speak(); cx.notify(); })))
                                                    .child(div().id("btn-stop-speech").cursor_pointer().px_2().py_1().bg(theme::danger_bg()).rounded_md()
                                                        .child(Label::new("Stop speech").text_color(theme::error()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.send(HarnessCommand::StopSpeech); cx.notify(); })))
                                            )
                                    ),
                            )
                            .children(voice_rows)
                            .child(Label::new(format!("DELEGATED WORK  ·  {}", subagent_count)).text_color(theme::text_faint()))
                            .children(agent_rows)
                            .when(subagent_count == 0, |this| {
                                this.child(div().p_3().bg(theme::surface()).child(Label::new("No active agents").text_color(theme::text_muted())))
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
                            .bg(theme::surface_alt())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .pb_3()
                                    .child(Label::new(center_title).text_color(theme::text_primary()))
                                    .child(Label::new(if is_timeline { "LIVE SESSION" } else { "PATCH SET" }).text_color(theme::text_muted()))
                                    .child(div().flex_1())
                                    .child(Label::new(format!("{} changes", diff_count)).text_color(theme::text_secondary())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .px_3()
                                    .py_2()
                                    .bg(theme::surface_info())
                                    .child(Label::new("LATEST ACTIVITY").text_color(theme::accent()))
                                    .child(Label::new(latest_activity.clone()).text_color(theme::text_muted())),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .gap_2()
                                    .p_3()
                                    .bg(theme::surface())
                                    .when(welcome, |this| {
                                        this.child(Label::new("SYNTHCODE  /  LOCAL CODE INTELLIGENCE").text_color(theme::accent()))
                                            .child(Label::new("What should we make real?").text_color(theme::text_primary()).text_size(px(28.0)))
                                            .child(Label::new("A focused coding partner for exploring, editing, and reviewing your workspace. Describe the outcome; Synthcode will show its work as it goes.").text_color(theme::text_secondary()).text_size(px(13.0)))
                                            .child(Label::new(format!("{}  /  {}  /  {} voices  /  {} changes  /  {} agents", workspace, self.state.provider, voice_count, diff_count, subagent_count)).text_color(theme::accent()))
                                            .child(
                                                div().flex().flex_row().gap_2().mt_3()
                                                    .child(div().id("starter-map").cursor_pointer().flex_1().p_3().bg(theme::surface_elevated()).rounded_lg()
                                                        .child(Label::new("⌕  Explore codebase").text_color(theme::text_primary()))
                                                        .child(Label::new("Map key modules").text_color(theme::text_muted()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.state.prompt_text = "Explore this repository and map its key modules.".to_string(); view.editor_cursor = view.state.prompt_text.len(); cx.notify(); })))
                                                    .child(div().id("starter-bug").cursor_pointer().flex_1().p_3().bg(theme::surface_elevated()).rounded_lg()
                                                        .child(Label::new("⌁  Trace a bug").text_color(theme::text_primary()))
                                                        .child(Label::new("Find root cause").text_color(theme::text_muted()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.state.prompt_text = "Investigate a likely bug in this workspace and explain the root cause.".to_string(); view.editor_cursor = view.state.prompt_text.len(); cx.notify(); })))
                                                    .child(div().id("starter-review").cursor_pointer().flex_1().p_3().bg(theme::surface_elevated()).rounded_lg()
                                                        .child(Label::new("◫  Review changes").text_color(theme::text_primary()))
                                                        .child(Label::new("Check risks").text_color(theme::text_muted()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.state.prompt_text = "Review current changes for correctness and edge cases.".to_string(); view.editor_cursor = view.state.prompt_text.len(); cx.notify(); }))),
                                            )
                                    })
                                    .when(!is_empty && is_timeline, |this| this.children(timeline_rows))
                                    .when(!is_empty && !is_timeline, |this| {
                                        this.children(diff_rows.iter().map(|(path, preview)| {
                                            div().flex().flex_col().gap_1().p_2().bg(theme::surface())
                                                .child(Label::new(format!("↳  {}", path)))
                                                .child(Label::new(preview.clone()))
                                        }))
                                    })
                                    .when(!is_timeline && is_empty, |this| {
                                        this.child(Label::new("No changes to review yet.").text_color(theme::text_secondary()))
                                    }),
                            )
                            .when_some(pending.clone(), |this, p| {
                                this.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_2()
                                        .mt_3()
                                        .p_3()
                                        .bg(theme::warn_bg())
                                        .border_1()
                                        .border_color(theme::warning())
                                        .rounded_lg()
                                        .child(Label::new("Approval required").text_color(theme::warning()))
                                        .child(Label::new(p.reason.clone()).text_color(theme::text_primary()))
                                        .child(Label::new(p.preview.chars().take(240).collect::<String>()).text_color(theme::text_secondary()))
                                        .child(
                                            div().flex().flex_row().gap_2()
                                                .child(
                                                    div().id("approve-once").cursor_pointer().px_3().py_2().bg(theme::success_bg()).rounded_md()
                                                        .child(Label::new("Allow once (y)").text_color(theme::success()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.approve(ApprovalDecision::AllowOnce); cx.notify(); })),
                                                )
                                                .child(
                                                    div().id("approve-session").cursor_pointer().px_3().py_2().bg(theme::border()).rounded_md()
                                                        .child(Label::new("Allow session (a)").text_color(theme::accent()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.approve(ApprovalDecision::AllowSession); cx.notify(); })),
                                                )
                                                .child(
                                                    div().id("approve-deny").cursor_pointer().px_3().py_2().bg(theme::danger_bg()).rounded_md()
                                                        .child(Label::new("Deny (n)").text_color(theme::error()))
                                                        .on_click(cx.listener(|view, _, _, cx| { view.approve(ApprovalDecision::Deny { reason: "denied by user".to_string() }); cx.notify(); })),
                                                ),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .mt_3()
                                    .p_3()
                                    .bg(rgb(if editor_focused { 0x0a1a28 } else { 0x06101a }))
                                    .border_1()
                                    .border_color(rgb(if editor_focused { 0x55e7ff } else { 0x1d2f3b }))
                                    .rounded_lg()
                                    .child(Label::new("PROMPT").text_color(theme::text_faint()))
                                    .child(
                                        div()
                                            .id("prompt-editor")
                                            .track_focus(&self.editor_focus)
                                            .cursor_text()
                                            .min_h(px(72.0))
                                            .p_2()
                                            .bg(theme::surface())
                                            .rounded_md()
                                            .child(Label::new(editor_display).text_color(rgb(if editor_empty { 0x7e9db1 } else { 0xcbd3dd })))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|view, _, window, cx| {
                                                view.active_input = ActiveInput::Prompt;
                                                window.focus(&view.editor_focus, cx);
                                                cx.notify();
                                            }))
                                            .on_key_down(cx.listener(|view, event: &KeyDownEvent, _, cx| {
                                                // Manual focused editor: uses GPUI key events (not root-level char capture).
                                                // Ctrl is used on Linux/Windows; platform modifier maps Cmd on macOS.
                                                // IME: printable text comes via key_char when available; this is a best-effort
                                                // editor (no native IME composition API wired here).
                                                let key = event.keystroke.key.as_str();
                                                let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                                                let shift = event.keystroke.modifiers.shift;
                                                if view.state.pending_approval.is_some() {
                                                    // approval handled by root handler
                                                    return;
                                                }
                                                match key {
                                                    "escape" => {
                                                        view.send(HarnessCommand::CancelTurn);
                                                        view.send(HarnessCommand::StopSpeech);
                                                        view.state.status_line = "cancel_requested".to_string();
                                                    }
                                                    "enter" if shift && view.active_input == ActiveInput::Prompt => {
                                                        view.insert_text("\n");
                                                    }
                                                    "enter" => {
                                                        match view.active_input {
                                                            ActiveInput::Prompt => view.submit_prompt(),
                                                            ActiveInput::Speak => view.submit_speak(),
                                                            ActiveInput::SessionId => view.submit_load_session(),
                                                        }
                                                    }
                                                    "backspace" => view.backspace(),
                                                    "delete" => view.delete_forward(),
                                                    "left" => view.move_left(shift),
                                                    "right" => view.move_right(shift),
                                                    "home" => view.move_home(shift),
                                                    "end" => view.move_end(shift),
                                                    "a" if ctrl => view.select_all(),
                                                    "c" if ctrl => {
                                                        if let Some(sel) = view.selected_text() { view.clipboard = sel; }
                                                    }
                                                    "x" if ctrl => {
                                                        if let Some(sel) = view.selected_text() {
                                                            view.clipboard = sel;
                                                            view.delete_selection();
                                                        }
                                                    }
                                                    "v" if ctrl => {
                                                        let text = view.clipboard.clone();
                                                        if !text.is_empty() { view.insert_text(&text); }
                                                    }
                                                    // Ctrl/Cmd+U = undo (global shortcut; documented in hint).
                                                    "u" if ctrl => {
                                                        view.send(HarnessCommand::Undo { scope: UndoScope::LastEdit });
                                                    }
                                                    "space" => view.insert_text(" "),
                                                    "tab" if view.active_input == ActiveInput::Prompt => view.insert_text("  "),
                                                    _ if !ctrl => {
                                                        if let Some(ch) = &event.keystroke.key_char {
                                                            if !ch.is_empty() {
                                                                view.insert_text(ch);
                                                            }
                                                        } else if key.len() == 1 {
                                                            view.insert_text(key);
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div().flex().flex_row().items_center().gap_2()
                                            .child(
                                                div()
                                                    .id("btn-send")
                                                    .cursor_pointer()
                                                    .px_3()
                                                    .py_2()
                                                    .bg(theme::accent())
                                                    .rounded_md()
                                                    .child(Label::new("Send").text_color(theme::text_inverse()))
                                                    .on_click(cx.listener(|view, _, _, cx| {
                                                        view.submit_prompt();
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(Label::new("Enter send  ·  Shift+Enter newline  ·  Ctrl/Cmd+U undo  ·  Ctrl/Cmd+A/C/X/V select/copy/cut/paste  ·  Esc stop").text_color(theme::text_faint())),
                                    ),
                            )
                            .child(
                                div()
                                    .id("btn-drawer")
                                    .cursor_pointer()
                                    .mt_2()
                                    .px_2()
                                    .py_1()
                                    .child(Label::new(if bottom_drawer_open { "▾ Output log" } else { "▸ Output log" }).text_color(theme::text_muted()))
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.state.bottom_drawer_open = !view.state.bottom_drawer_open;
                                        cx.notify();
                                    })),
                            )
                            .when(bottom_drawer_open, |this| {
                                this.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .p_2()
                                        .bg(theme::surface_deep())
                                        .border_1()
                                        .border_color(theme::border())
                                        .children(bottom_lines.into_iter().map(|line| {
                                            Label::new(line).text_color(theme::text_secondary())
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(266.0))
                            .gap_3()
                            .p_3()
                            .bg(theme::canvas_alt())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .child(Label::new("CHANGE REVIEW").text_color(theme::text_faint()))
                                    .child(div().flex_1())
                                    .child(Label::new(format!("{}", diff_count)).text_color(theme::accent())),
                            )
                            .children(diff_rows.iter().map(|(path, preview)| {
                                div().flex().flex_col().gap_1().p_2().bg(theme::surface())
                                    .child(Label::new(format!("↳  {}", path)))
                                    .child(Label::new(preview.clone()))
                            }))
                            .when(diff_count == 0, |this| {
                                this.child(div().p_3().bg(theme::surface()).child(Label::new("No files changed").text_color(theme::text_muted())))
                            })
                            .child(Label::new("SESSION SETTINGS").text_color(theme::text_faint()))
                            .child(
                                div().flex().flex_col().gap_2().p_3().bg(theme::surface())
                                    .child(Label::new(format!("Provider  ·  {}", self.state.provider)))
                                    .child(Label::new(format!("Model  ·  {}", self.state.model)).text_color(theme::text_secondary()))
                                    .child(Label::new(format!("Permission  ·  {}", mode_name)).text_color(theme::accent()))
                                    .child(
                                        div().id("btn-new-session").cursor_pointer().mt_2().px_2().py_1().bg(theme::surface_elevated()).rounded_md()
                                            .child(Label::new("New session").text_color(theme::text_primary()))
                                            .on_click(cx.listener(|view, _, _, cx| {
                                                view.send(HarnessCommand::NewSession);
                                                view.state.status_line = "new session requested".to_string();
                                                cx.notify();
                                            }))
                                    )
                                    .child(Label::new("Load session").text_color(theme::text_faint()))
                                    .child(
                                        div().id("session-id-input").cursor_text().p_2().bg(theme::surface_elevated()).rounded_md()
                                            .border_1().border_color(rgb(if self.active_input == ActiveInput::SessionId { 0x55e7ff } else { 0x1d2f3b }))
                                            .child(Label::new(if self.session_id_input.is_empty() { "session id…".to_string() } else {
                                                let c = self.session_cursor.min(self.session_id_input.len());
                                                let (b,a)=self.session_id_input.split_at(c); format!("{b}|{a}")
                                            }).text_color(rgb(if self.session_id_input.is_empty() { 0x7e9db1 } else { 0xcbd3dd })))
                                            .on_mouse_down(MouseButton::Left, cx.listener(|view, _, window, cx| {
                                                view.active_input = ActiveInput::SessionId;
                                                window.focus(&view.editor_focus, cx);
                                                cx.notify();
                                            }))
                                    )
                                    .child(
                                        div().id("btn-load-session").cursor_pointer().px_2().py_1().bg(theme::surface_elevated()).rounded_md()
                                            .child(Label::new("Load session").text_color(theme::accent()))
                                            .on_click(cx.listener(|view, _, _, cx| { view.submit_load_session(); cx.notify(); }))
                                    ),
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
                    .bg(theme::canvas_alt())
                    .child(Label::new(running_label).text_color(if self.state.turn_active { theme::warning() } else { theme::success() }))
                    .child(Label::new(if self.state.pending_approval.is_some() { "waiting_for_approval" } else { "" }).text_color(theme::warning()))
                    .child(Label::new(format!("{}  /  {}", self.state.provider, self.state.model)).text_color(theme::text_muted()))
                    .child(Label::new(self.state.status_line.clone()).text_color(theme::text_secondary()))
                    .child(div().flex_1())
                    .child(Label::new(format!("Voice: {}", voice_name)).text_color(theme::text_muted())),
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
