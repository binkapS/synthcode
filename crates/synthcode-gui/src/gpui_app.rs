//! Native "Atelier" desktop workbench rendered with `gpui-kit`.

use crate::{
    bounded_preview, diff_stats, filter_gui_actions, normalize_session_id, parse_provider_model,
    split_diff_rows, voice_status_label, DiffLayout, GuiCommandAction, GuiSection, GuiTimelineItem,
    GuiWorkbenchState, SplitDiffKind, TimelineKind, DIFF_PREVIEW_MAX_LINES,
};
use gpui_kit::prelude::*;
use gpui_kit::{component::label::Label, div, px, ClipboardItem, Context, Div, FocusHandle, IntoElement, KeyDownEvent, MouseButton, Render, Rgba, ScrollHandle, SharedString, Stateful, Window, WindowOptions};
use synthcode_channels::{ApprovalDecision, FrontendHandle, HarnessCommand, UndoScope};
use synthcode_config::PermissionMode;

#[allow(dead_code)]
mod theme {
    use gpui_kit::{rgb, rgba, Rgba};
    pub fn canvas() -> Rgba { rgb(0xEFE8DA) }
    pub fn paper() -> Rgba { rgb(0xFAF5EB) }
    pub fn paper_raised() -> Rgba { rgb(0xFFFDF7) }
    pub fn paper_sunk() -> Rgba { rgb(0xE5DCCA) }
    pub fn rail() -> Rgba { rgb(0x211F1B) }
    pub fn rail_text() -> Rgba { rgb(0xF3ECDD) }
    pub fn rail_muted() -> Rgba { rgb(0xA79C8A) }
    pub fn ink() -> Rgba { rgb(0x1D1A16) }
    pub fn ink_soft() -> Rgba { rgb(0x443E36) }
    pub fn ink_muted() -> Rgba { rgb(0x6B6257) }
    pub fn ink_faint() -> Rgba { rgb(0x8E8475) }
    pub fn rule() -> Rgba { rgb(0xD6CBB8) }
    pub fn rule_strong() -> Rgba { rgb(0xB3A58E) }
    pub fn accent() -> Rgba { rgb(0xAA3D21) }
    pub fn accent_bright() -> Rgba { rgb(0xC64B2C) }
    pub fn accent_tint() -> Rgba { rgb(0xF2D9CF) }
    pub fn info() -> Rgba { rgb(0x2F5874) }
    pub fn info_tint() -> Rgba { rgb(0xD9E4EC) }
    pub fn success() -> Rgba { rgb(0x2F6246) }
    pub fn success_tint() -> Rgba { rgb(0xD9E6DB) }
    pub fn warning() -> Rgba { rgb(0x855810) }
    pub fn warning_tint() -> Rgba { rgb(0xF2E4C7) }
    pub fn error() -> Rgba { rgb(0x922D25) }
    pub fn error_tint() -> Rgba { rgb(0xF1D7D2) }
    pub fn focus() -> Rgba { rgb(0x2F5874) }
    pub fn accent_text() -> Rgba { rgb(0xFFF8EE) }
    pub fn scrim() -> Rgba { rgba(0x1D1A1688) }
    pub fn rail_active() -> Rgba { rgb(0xFAF5EB) }
    pub fn rail_hover() -> Rgba { rgb(0x2C2924) }
    pub fn white() -> Rgba { rgb(0xFFFFFF) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveInput { None, Prompt, Speak, Session, Provider, ProviderKey, Palette }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modal { None, Approval, Palette, Provider, Session }

pub struct WorkbenchView {
    state: GuiWorkbenchState,
    handle: Option<FrontendHandle>,
    root_focus: FocusHandle,
    active_input: ActiveInput,
    modal: Modal,
    // prompt editor
    prompt_cursor: usize,
    prompt_anchor: usize,
    // speak
    speak_text: String,
    speak_cursor: usize,
    speak_anchor: usize,
    // session/provider
    session_input: String,
    session_cursor: usize,
    session_anchor: usize,
    provider_input: String,
    provider_cursor: usize,
    provider_anchor: usize,
    provider_key_input: String,
    provider_key_cursor: usize,
    provider_key_anchor: usize,
    provider_error: Option<String>,
    session_error: Option<String>,
    // palette
    palette_query: String,
    palette_cursor: usize,
    palette_anchor: usize,
    palette_selected: usize,
    // scroll handles
    transcript_scroll: ScrollHandle,
    diff_files_scroll: ScrollHandle,
    diff_body_scroll: ScrollHandle,
    makers_scroll: ScrollHandle,
    voice_scroll: ScrollHandle,
    palette_scroll: ScrollHandle,
    modal_scroll: ScrollHandle,
    // misc
    clipboard: String,
    follow_latest: bool,
    stick_to_bottom: bool,
    last_timeline_len: usize,
    last_timeline_tail_len: usize,
    prompt_len_seen: usize,
}

impl WorkbenchView {
    pub fn new(state: GuiWorkbenchState, handle: Option<FrontendHandle>, cx: &mut Context<Self>) -> Self {
        let root_focus = cx.focus_handle();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                let keep = this.update(cx, |view, cx| {
                    let mut changed = view.drain_events();
                    // repaint while turn active so elapsed timer updates
                    if view.state.turn_active { changed = true; }
                    if changed { cx.notify(); }
                }).is_ok();
                if !keep { break; }
            }
        }).detach();
        let prompt_len_seen = state.prompt_text.len();
        Self {
            state, handle, root_focus,
            active_input: ActiveInput::Prompt,
            modal: Modal::None,
            prompt_cursor: 0, prompt_anchor: 0,
            speak_text: String::new(), speak_cursor: 0, speak_anchor: 0,
            session_input: String::new(), session_cursor: 0, session_anchor: 0,
            provider_input: String::new(), provider_cursor: 0, provider_anchor: 0,
            provider_key_input: String::new(), provider_key_cursor: 0, provider_key_anchor: 0,
            provider_error: None, session_error: None,
            palette_query: String::new(), palette_cursor: 0, palette_anchor: 0, palette_selected: 0,
            transcript_scroll: ScrollHandle::new(),
            diff_files_scroll: ScrollHandle::new(),
            diff_body_scroll: ScrollHandle::new(),
            makers_scroll: ScrollHandle::new(),
            voice_scroll: ScrollHandle::new(),
            palette_scroll: ScrollHandle::new(),
            modal_scroll: ScrollHandle::new(),
            clipboard: String::new(), follow_latest: true,
            stick_to_bottom: false,
            last_timeline_len: 0,
            last_timeline_tail_len: 0,
            prompt_len_seen,
        }
    }

    fn drain_events(&mut self) -> bool {
        let mut changed = false;
        let prompt_before = self.state.prompt_text.len();
        let prev_diff = self.state.selected_diff.clone();
        if let Some(h) = &self.handle {
            while let Ok(evt) = h.event_rx.try_recv() {
                self.state.apply_event(&evt);
                changed = true;
            }
        }
        if changed {
            self.clamp_all();
            let new_len = self.state.prompt_text.len();
            if new_len != self.prompt_len_seen {
                if self.prompt_cursor == self.prompt_len_seen || self.prompt_cursor >= prompt_before {
                    self.prompt_cursor = new_len;
                    self.prompt_anchor = new_len;
                }
                self.prompt_len_seen = new_len;
            }
            let tl_len = self.state.timeline.len();
            let tail_len = self.state.timeline.last().map(|i| i.text.len()).unwrap_or(0);
            let grew = tl_len != self.last_timeline_len || tail_len != self.last_timeline_tail_len;
            if grew {
                if self.follow_latest { self.transcript_scroll.scroll_to_bottom(); self.stick_to_bottom = true; }
                self.last_timeline_len = tl_len;
                self.last_timeline_tail_len = tail_len;
            }
        }
        if self.state.selected_diff != prev_diff {
            self.diff_body_scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.)));
        }
        // approval modal auto-opens/closes
        if self.state.pending_approval.is_some() && self.modal != Modal::Approval {
            self.modal = Modal::Approval;
            changed = true;
        }
        if self.state.pending_approval.is_none() && self.modal == Modal::Approval {
            self.modal = Modal::None;
            self.active_input = match self.state.active_section { GuiSection::Voice => ActiveInput::Speak, GuiSection::Desk => ActiveInput::Prompt, _ => ActiveInput::None };
            changed = true;
        }
        changed
    }

    fn send(&self, cmd: HarnessCommand) {
        if let Some(h) = &self.handle { let _ = h.cmd_tx.send(cmd); }
    }

    fn clamp_pair(text: &str, cursor: &mut usize, anchor: &mut usize) {
        let len = text.len();
        *cursor = (*cursor).min(len); *anchor = (*anchor).min(len);
        while *cursor > 0 && !text.is_char_boundary(*cursor) { *cursor -= 1; }
        while *anchor > 0 && !text.is_char_boundary(*anchor) { *anchor -= 1; }
    }
    fn clamp_all(&mut self) {
        Self::clamp_pair(&self.state.prompt_text, &mut self.prompt_cursor, &mut self.prompt_anchor);
        Self::clamp_pair(&self.speak_text, &mut self.speak_cursor, &mut self.speak_anchor);
        Self::clamp_pair(&self.session_input, &mut self.session_cursor, &mut self.session_anchor);
        Self::clamp_pair(&self.provider_input, &mut self.provider_cursor, &mut self.provider_anchor);
        Self::clamp_pair(&self.provider_key_input, &mut self.provider_key_cursor, &mut self.provider_key_anchor);
        Self::clamp_pair(&self.palette_query, &mut self.palette_cursor, &mut self.palette_anchor);
    }

    fn active_buf(&mut self) -> (&mut String, &mut usize, &mut usize) {
        match self.active_input {
            ActiveInput::None | ActiveInput::Prompt => (&mut self.state.prompt_text, &mut self.prompt_cursor, &mut self.prompt_anchor),
            ActiveInput::Speak => (&mut self.speak_text, &mut self.speak_cursor, &mut self.speak_anchor),
            ActiveInput::Session => (&mut self.session_input, &mut self.session_cursor, &mut self.session_anchor),
            ActiveInput::Provider => (&mut self.provider_input, &mut self.provider_cursor, &mut self.provider_anchor),
            ActiveInput::ProviderKey => (&mut self.provider_key_input, &mut self.provider_key_cursor, &mut self.provider_key_anchor),
            ActiveInput::Palette => (&mut self.palette_query, &mut self.palette_cursor, &mut self.palette_anchor),
        }
    }

    fn selection(cursor: usize, anchor: usize) -> Option<(usize, usize)> {
        if cursor == anchor { None } else { Some((cursor.min(anchor), cursor.max(anchor))) }
    }

    fn delete_selection(&mut self) -> bool {
        self.clamp_all();
        let (buf, cursor, anchor) = self.active_buf();
        let Some((s, e)) = Self::selection(*cursor, *anchor) else { return false; };
        buf.drain(s..e); *cursor = s; *anchor = s; true
    }
    fn insert_text(&mut self, text: &str) {
        if text.is_empty() { return; }
        self.clamp_all();
        self.delete_selection();
        let (buf, cursor, anchor) = self.active_buf();
        buf.insert_str(*cursor, text); *cursor += text.len(); *anchor = *cursor;
    }
    fn backspace(&mut self) { if self.delete_selection() { return; } let (buf,c,a)=self.active_buf(); if *c==0 {return;} let mut p=*c-1; while p>0 && !buf.is_char_boundary(p){p-=1;} buf.drain(p..*c); *c=p; *a=p; }
    fn delete_forward(&mut self) { if self.delete_selection() { return; } let (buf,c,a)=self.active_buf(); if *c>=buf.len(){return;} let mut n=*c+1; while n<buf.len() && !buf.is_char_boundary(n){n+=1;} buf.drain(*c..n); *a=*c; }
    fn move_left(&mut self, select: bool) { let (buf,c,a)=self.active_buf(); if !select { if let Some((s,_))=Self::selection(*c,*a){*c=s;*a=s;return;} } if *c==0 { if !select {*a=0;} return;} let mut p=*c-1; while p>0 && !buf.is_char_boundary(p){p-=1;} *c=p; if !select {*a=*c;} }
    fn move_right(&mut self, select: bool) { let (buf,c,a)=self.active_buf(); let len=buf.len(); if !select { if let Some((_,e))=Self::selection(*c,*a){*c=e;*a=e;return;} } if *c>=len { if !select {*a=len;} return;} let mut n=*c+1; while n<len && !buf.is_char_boundary(n){n+=1;} *c=n; if !select {*a=*c;} }
    fn select_all(&mut self) { let (b,c,a)=self.active_buf(); *a=0; *c=b.len(); }
    fn selected_text(&self) -> Option<String> {
        let (text, c, a) = match self.active_input {
            ActiveInput::None | ActiveInput::Prompt => (&self.state.prompt_text, self.prompt_cursor, self.prompt_anchor),
            ActiveInput::Speak => (&self.speak_text, self.speak_cursor, self.speak_anchor),
            ActiveInput::Session => (&self.session_input, self.session_cursor, self.session_anchor),
            ActiveInput::Provider => (&self.provider_input, self.provider_cursor, self.provider_anchor),
            ActiveInput::ProviderKey => (&self.provider_key_input, self.provider_key_cursor, self.provider_key_anchor),
            ActiveInput::Palette => (&self.palette_query, self.palette_cursor, self.palette_anchor),
        };
        let (s,e)=Self::selection(c,a)?; Some(text[s..e].to_string())
    }

    fn submit_prompt(&mut self) {
        let text = self.state.prompt_text.trim().to_string();
        if text.is_empty() { return; }
        self.state.timeline.push(crate::GuiTimelineItem::new(crate::TimelineKind::User, format!("{text}")));
        self.state.prompt_text.clear();
        self.prompt_cursor = 0; self.prompt_anchor = 0;
        self.prompt_len_seen = 0;
        self.follow_latest = true;
        self.stick_to_bottom = true;
        self.last_timeline_len = self.state.timeline.len();
        self.last_timeline_tail_len = self.state.timeline.last().map(|i| i.text.len()).unwrap_or(0);
        self.transcript_scroll.scroll_to_bottom();
        self.send(HarnessCommand::SubmitPrompt { text, attachments: Vec::new(), mode: None });
    }

    fn submit_speak(&mut self) {
        let text = self.speak_text.trim().to_string();
        if text.is_empty() { return; }
        self.send(HarnessCommand::SpeakText { text: text.clone() });
        self.state.status_line = format!("SPEAK REQUESTED · {}", text.chars().take(48).collect::<String>());
        self.speak_text.clear(); self.speak_cursor=0; self.speak_anchor=0;
    }

    fn open_provider_modal(&mut self) {
        self.provider_input = format!("{}/{}", self.state.provider, self.state.model);
        self.provider_cursor = self.provider_input.len(); self.provider_anchor = self.provider_cursor;
        self.provider_key_input.clear();
        self.provider_key_cursor = 0;
        self.provider_key_anchor = 0;
        self.provider_error = None;
        self.modal = Modal::Provider; self.active_input = ActiveInput::Provider;
    }
    fn open_session_modal(&mut self) {
        self.session_input.clear(); self.session_cursor=0; self.session_anchor=0; self.session_error=None;
        self.modal = Modal::Session; self.active_input = ActiveInput::Session;
    }
    fn open_palette(&mut self) {
        self.palette_query.clear(); self.palette_cursor=0; self.palette_anchor=0; self.palette_selected=0;
        self.modal = Modal::Palette; self.active_input = ActiveInput::Palette;
    }
    fn close_modal(&mut self) {
        self.modal = Modal::None;
        self.active_input = match self.state.active_section {
            GuiSection::Desk => ActiveInput::Prompt,
            GuiSection::Voice => ActiveInput::Speak,
            GuiSection::Proofs | GuiSection::Makers => ActiveInput::None,
        };
    }

    fn submit_provider(&mut self) {
        match parse_provider_model(&self.provider_input) {
            Ok((provider, model)) => {
                let api_key = Some(self.provider_key_input.trim().to_string()).filter(|s| !s.is_empty());
                self.state.provider = provider.clone();
                if let Some(m) = &model { self.state.model = m.clone(); }
                self.send(HarnessCommand::SetProvider { provider_id: provider, model, api_key });
                self.provider_key_input.clear();
                self.provider_key_cursor = 0;
                self.provider_key_anchor = 0;
                self.state.status_line = format!("PROVIDER REQUESTED · {}/{}", self.state.provider, self.state.model);
                self.close_modal();
            }
            Err(e) => { self.provider_error = Some(e); }
        }
    }
    fn submit_load_session(&mut self) {
        match normalize_session_id(&self.session_input) {
            Ok(id) => {
                self.send(HarnessCommand::LoadSession { session_id: id.clone() });
                self.state.status_line = format!("LOAD SESSION REQUESTED · {id}");
                self.close_modal();
            }
            Err(e) => { self.session_error = Some(e); }
        }
    }
    fn new_session(&mut self) {
        self.send(HarnessCommand::NewSession);
        self.state.clear_session();
        self.close_modal();
    }

    fn input_for_section(section: GuiSection) -> ActiveInput {
        match section { GuiSection::Desk => ActiveInput::Prompt, GuiSection::Voice => ActiveInput::Speak, GuiSection::Proofs|GuiSection::Makers => ActiveInput::None }
    }
    fn approve(&mut self, decision: ApprovalDecision) {
        let Some(pending) = self.state.pending_approval.clone() else { return; };
        let label = match &decision {
            ApprovalDecision::AllowOnce => "ALLOWED ONCE",
            ApprovalDecision::AllowSession => "ALLOWED FOR SESSION",
            ApprovalDecision::Deny { .. } => "DENIED",
        };
        self.send(HarnessCommand::ApproveToolCall { call_id: pending.call_id, decision });
        self.state.resolve_approval(label);
        self.modal = Modal::None;
        self.active_input = Self::input_for_section(self.state.active_section);
    }

    fn toggle_mute(&mut self) {
        self.state.voice_muted = !self.state.voice_muted;
        self.send(HarnessCommand::SetVoice { enabled: !self.state.voice_muted, voice_id: Some(self.state.active_voice.clone()), muted: self.state.voice_muted, rate: None });
    }
    fn toggle_listening(&mut self) {
        match self.state.stt_status {
            synthcode_channels::SttStatus::Listening | synthcode_channels::SttStatus::Transcribing => self.send(HarnessCommand::StopListening),
            _ => self.send(HarnessCommand::StartListening),
        }
    }
    fn run_palette_action(&mut self, action: GuiCommandAction) {
        match action {
            GuiCommandAction::FocusPrompt => { self.state.active_section = GuiSection::Desk; self.active_input = ActiveInput::Prompt; self.close_modal(); return; }
            GuiCommandAction::OpenDesk => { self.state.active_section = GuiSection::Desk; self.active_input = ActiveInput::Prompt; self.close_modal(); return; }
            GuiCommandAction::OpenProofs => { self.state.active_section = GuiSection::Proofs; self.active_input = ActiveInput::None; self.close_modal(); return; }
            GuiCommandAction::OpenMakers => { self.state.active_section = GuiSection::Makers; self.active_input = ActiveInput::None; self.close_modal(); return; }
            GuiCommandAction::OpenVoice => { self.state.active_section = GuiSection::Voice; self.active_input = ActiveInput::Speak; self.close_modal(); return; }
            GuiCommandAction::TogglePalette => { self.close_modal(); return; }
            GuiCommandAction::UndoEdit => { self.send(HarnessCommand::Undo { scope: UndoScope::LastEdit }); }
            GuiCommandAction::CancelTurn => { self.send(HarnessCommand::CancelTurn); self.send(HarnessCommand::StopSpeech); self.state.status_line="CANCEL REQUESTED".into(); }
            GuiCommandAction::CycleMode => { let p = self.state.cycle_mode(); self.send(HarnessCommand::SetMode { mode: p }); }
            GuiCommandAction::NewSession => { self.new_session(); return; }
            GuiCommandAction::LoadSession => { self.open_session_modal(); return; }
            GuiCommandAction::SetProvider => { self.open_provider_modal(); return; }
            GuiCommandAction::ToggleMute => { self.toggle_mute(); }
            GuiCommandAction::ToggleListening => { self.toggle_listening(); }
            GuiCommandAction::SpeakPrompt => { self.submit_prompt_as_speech(); }
            GuiCommandAction::ToggleDiffLayout => { self.state.diff_layout = match self.state.diff_layout { DiffLayout::Unified => DiffLayout::Split, DiffLayout::Split => DiffLayout::Unified }; }
        }
        self.close_modal();
    }

    fn submit_prompt_as_speech(&mut self) {
        let text = self.state.prompt_text.trim().to_string();
        if text.is_empty() { return; }
        self.send(HarnessCommand::SpeakText { text });
    }
}

fn mode_label(mode: PermissionMode) -> &'static str {
    match mode { PermissionMode::ReadOnly=>"READ ONLY", PermissionMode::Ask=>"ASK", PermissionMode::AutoEdit=>"AUTO-EDIT", PermissionMode::Trusted=>"TRUSTED" }
}

impl WorkbenchView {
    fn stamp(&self, text: impl Into<String>, fg: Rgba, border: Rgba) -> Div {
        div().px_2().py_1().border_1().border_color(border).child(Label::new(text.into()).text_color(fg).text_size(px(10.0)))
    }
    fn button(&self, id: impl Into<SharedString>, label: impl Into<String>, primary: bool) -> Stateful<Div> {
        let mut d = div().id(id.into()).px_3().py_2().border_1().cursor_pointer();
        if primary { d = d.bg(theme::accent()).border_color(theme::accent()).text_color(theme::accent_text()); }
        else { d = d.bg(theme::paper_raised()).border_color(theme::rule()).text_color(theme::ink()); }
        d.child(Label::new(label.into()).text_size(px(11.0)))
    }

    fn render_editor(&self, id: &str, text: &str, cursor: usize, anchor: usize, placeholder: &str, focused: bool, min_h: f32, max_h: f32) -> Stateful<Div> {
        let (sel_s, sel_e) = Self::selection(cursor, anchor).unwrap_or((cursor, cursor));
        let sel_s = sel_s.min(text.len());
        let sel_e = sel_e.min(text.len());
        let cursor = cursor.min(text.len());
        let caret_color = if focused { theme::accent() } else { theme::rule_strong() };
        let border = if focused { theme::focus() } else { theme::rule() };

        let mut lines_col = div().flex().flex_col().w_full().min_h(px(min_h)).max_h(px(max_h)).overflow_hidden();
        if text.is_empty() {
            let mut row = div().flex().flex_row().items_center().min_h(px(22.0));
            row = row.child(div().w(px(2.0)).h(px(18.0)).bg(caret_color));
            row = row.child(Label::new(placeholder.to_string()).text_color(theme::ink_faint()).text_size(px(14.0)));
            lines_col = lines_col.child(row);
        } else {
            let mut line_starts: Vec<usize> = vec![0];
            for (i, ch) in text.char_indices() { if ch == '\n' { line_starts.push(i + 1); } }
            let total = line_starts.len();
            let cursor_line = crate::editor::cursor_line_index(text, cursor);
            let visible_rows = ((max_h / 22.0).floor() as usize).max(1);
            let (start_li, end_li) = crate::editor::visible_line_range(total, cursor_line, visible_rows);
            for li in start_li..end_li {
                let ls = line_starts[li];
                let le = if li + 1 < line_starts.len() { line_starts[li+1] - 1 } else { text.len() };
                let mut row = div().id(SharedString::from(format!("{id}-ln-{li}"))).flex().flex_row().flex_wrap().items_start().min_h(px(22.0)).w_full();
                let segs = crate::editor::line_render_segments(text, ls, le, cursor, sel_s, sel_e);
                for (si, seg) in segs.into_iter().enumerate() {
                    match seg {
                        crate::editor::RenderSegment::Caret => {
                            row = row.child(div().id(SharedString::from(format!("{id}-c-{li}-{si}"))).w(px(2.0)).h(px(18.0)).bg(caret_color).mt(px(2.0)));
                        }
                        crate::editor::RenderSegment::Text(t) => {
                            row = row.child(Label::new(t).text_color(theme::ink()).text_size(px(14.0)));
                        }
                        crate::editor::RenderSegment::Selected(t) => {
                            row = row.child(div().id(SharedString::from(format!("{id}-s-{li}-{si}"))).bg(theme::accent_tint()).child(Label::new(t).text_color(theme::ink()).text_size(px(14.0))));
                        }
                    }
                }
                lines_col = lines_col.child(row);
            }
        }
        let shell = div().id(SharedString::from(format!("editor-{id}")))
            .w_full().px_3().py_3().bg(theme::paper_raised()).border_1()
            .border_color(border).cursor_text();
        shell.child(lines_col)
    }
}

impl Render for WorkbenchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drain_events();
        self.clamp_all();
        if !self.root_focus.is_focused(window) {
            window.focus(&self.root_focus, cx);
        }
        let state = &self.state;
        let section = state.active_section;
        let (status_text, tone) = crate::canonical_status(state);
        let status = if state.turn_active && state.pending_approval.is_none() {
            if let Some(secs) = state.turn_elapsed_secs() { format!("{} {:02}:{:02}", status_text, secs/60, secs%60) } else { status_text }
        } else { status_text };
        let status_col = match tone { crate::GuiStatusTone::Neutral => theme::ink_muted(), crate::GuiStatusTone::Info => theme::info(), crate::GuiStatusTone::Success => theme::success(), crate::GuiStatusTone::Warning => theme::warning(), crate::GuiStatusTone::Error => theme::error() };
        let provider_model = format!("{}/{}", state.provider, state.model);
        let workspace = state.workspace.clone();
        let mode = mode_label(state.mode).to_string();
        let diff_count = state.diff_count();
        let sub_count = state.subagent_count();

        // rail
        let mut nav = div().flex().flex_col().gap_1().px_3().pt_4();
        nav = nav.child(
            div().flex().flex_row().items_center().gap_2().px_2().pb_4()
                .child(div().w(px(10.0)).h(px(10.0)).bg(theme::accent()))
                .child(div().flex().flex_col()
                    .child(Label::new("SYNTHCODE").text_color(theme::rail_text()).text_size(px(14.0)))
                    .child(Label::new("ATELIER").text_color(theme::rail_muted()).text_size(px(9.0))))
        );
        nav = nav.child(Label::new(workspace.chars().take(34).collect::<String>()).text_color(theme::rail_muted()).text_size(px(10.0)));
        nav = nav.child(div().h(px(12.0)));
        for sec in GuiSection::all() {
            let active = sec == section;
            let label = match sec {
                GuiSection::Desk => format!("{}  DESK", sec.number()),
                GuiSection::Proofs => format!("{}  PROOFS  ·  {}", sec.number(), diff_count),
                GuiSection::Makers => format!("{}  MAKERS  ·  {}", sec.number(), sub_count),
                GuiSection::Voice => format!("{}  VOICE", sec.number()),
            };
            let mut row = div().id(SharedString::from(format!("nav-{}", sec.number())))
                .flex().flex_row().items_center().gap_2().px_3().py_2().cursor_pointer();
            if active {
                row = row.bg(theme::rail_active()).border_l_2().border_color(theme::accent());
                row = row.child(Label::new(label).text_color(theme::ink()).text_size(px(12.0)));
            } else {
                row = row.bg(theme::rail()).border_l_2().border_color(theme::rail());
                row = row.child(Label::new(label).text_color(theme::rail_text()).text_size(px(12.0)));
            }
            row = row.on_mouse_down(MouseButton::Left, cx.listener(move |view, _, window, cx| {
                window.focus(&view.root_focus, cx);
                view.state.active_section = sec;
                view.active_input = match sec { GuiSection::Desk => ActiveInput::Prompt, GuiSection::Voice => ActiveInput::Speak, GuiSection::Proofs|GuiSection::Makers => ActiveInput::None };
                cx.notify();
            }));
            nav = nav.child(row);
        }

        let mut bottom = div().flex().flex_col().gap_2().px_3().pb_4();
        let mode_btn = div().id("rail-mode").px_2().py_2().border_1().border_color(theme::rail_muted()).cursor_pointer()
            .child(Label::new(format!("MODE · {}", mode)).text_color(theme::rail_text()).text_size(px(10.0)))
            .on_mouse_down(MouseButton::Left, cx.listener(|view, _, _, cx| { let p = view.state.cycle_mode(); view.send(HarnessCommand::SetMode{mode:p}); cx.notify(); }));
        let prov_btn = div().id("rail-provider").px_2().py_2().border_1().border_color(theme::rail_muted()).cursor_pointer()
            .child(Label::new(provider_model.chars().take(24).collect::<String>()).text_color(theme::rail_muted()).text_size(px(10.0)))
            .on_mouse_down(MouseButton::Left, cx.listener(|view,_,_,cx| { view.open_provider_modal(); cx.notify(); }));
        let mut session_row = div().flex().flex_row().gap_2();
        session_row = session_row.child(div().id("rail-new").px_2().py_1().border_1().border_color(theme::rail_muted()).cursor_pointer()
            .child(Label::new("NEW").text_color(theme::rail_text()).text_size(px(10.0)))
            .on_mouse_down(MouseButton::Left, cx.listener(|view,_,_,cx| { view.new_session(); cx.notify(); })));
        session_row = session_row.child(div().id("rail-load").px_2().py_1().border_1().border_color(theme::rail_muted()).cursor_pointer()
            .child(Label::new("LOAD").text_color(theme::rail_text()).text_size(px(10.0)))
            .on_mouse_down(MouseButton::Left, cx.listener(|view,_,_,cx| { view.open_session_modal(); cx.notify(); })));
        let status_line = div().flex().flex_col().gap_1().mt_2()
            .child(Label::new(status.clone()).text_color(status_col).text_size(px(10.0)))
            .child(Label::new(state.status_line.chars().take(36).collect::<String>()).text_color(theme::rail_muted()).text_size(px(9.0)));
        bottom = bottom.child(mode_btn).child(prov_btn).child(session_row).child(status_line);

        let rail = div().w(px(208.0)).h_full().bg(theme::rail()).flex().flex_col().justify_between()
            .child(nav).child(bottom);

        // masthead
        let eyebrow = match section { GuiSection::Desk=>"SESSION / DESK", GuiSection::Proofs=>"SESSION / PROOFS", GuiSection::Makers=>"SESSION / MAKERS", GuiSection::Voice=>"SESSION / VOICE" };
        let mut actions = div().flex().flex_row().items_center().gap_2();
        // status stamp
        actions = actions.child(self.stamp(status.clone(), status_col, status_col));
        if section == GuiSection::Desk {
            actions = actions.child(self.button("act-cmd","Commands ⌘K", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.open_palette(); cx.notify(); })));
            actions = actions.child(self.button("act-undo","Undo edit", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.send(HarnessCommand::Undo{scope:UndoScope::LastEdit}); cx.notify(); })));
            if state.turn_active || state.pending_approval.is_some() {
                actions = actions.child(self.button("act-stop","Stop", true).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.send(HarnessCommand::CancelTurn); v.send(HarnessCommand::StopSpeech); v.state.status_line="CANCEL REQUESTED".into(); cx.notify(); })));
            }
        } else if section == GuiSection::Proofs {
            let uni = state.diff_layout == DiffLayout::Unified;
            actions = actions.child(self.button("act-uni","Unified", uni).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.state.diff_layout=DiffLayout::Unified; cx.notify(); })));
            actions = actions.child(self.button("act-split","Split", !uni).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.state.diff_layout=DiffLayout::Split; cx.notify(); })));
            actions = actions.child(self.stamp(format!("{} files", diff_count), theme::ink_muted(), theme::rule()));
        } else if section == GuiSection::Makers {
            actions = actions.child(self.stamp(format!("{} agents", sub_count), theme::ink_muted(), theme::rule()));
        } else if section == GuiSection::Voice {
            actions = actions.child(self.stamp(state.active_voice.clone(), theme::ink_muted(), theme::rule()));
            let mute_label = if state.voice_muted { "Muted" } else { "Sound on" };
            actions = actions.child(self.button("act-mute", mute_label, state.voice_muted).on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.toggle_mute(); cx.notify(); })));
        }

        let masthead = div().w_full().px_8().py_4().bg(theme::paper()).border_b_1().border_color(theme::rule())
            .flex().flex_row().items_center().justify_between()
            .child(div().flex().flex_col().gap_1()
                .child(Label::new(eyebrow.to_string()).text_color(theme::ink_muted()).text_size(px(10.0)))
                .child(Label::new(section.label().to_string()).text_color(theme::ink()).text_size(px(28.0))))
            .child(actions);

        let content: gpui_kit::AnyElement = match section {
            GuiSection::Desk => self.render_desk(cx).into_any_element(),
            GuiSection::Proofs => self.render_proofs(cx).into_any_element(),
            GuiSection::Makers => self.render_makers(cx).into_any_element(),
            GuiSection::Voice => self.render_voice(cx).into_any_element(),
        };

        let main = div().flex_1().min_w_0().min_h_0().h_full().flex().flex_col().bg(theme::canvas())
            .child(masthead)
            .child(div().flex_1().min_h_0().w_full().overflow_hidden().child(content));

        let mut root = div().id("workbench-root")
            .track_focus(&self.root_focus)
            .size_full().bg(theme::canvas()).text_color(theme::ink())
            .flex().flex_row()
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.handle_key(event, window, cx);
            }))
            .child(rail)
            .child(main);

        // modal overlay
        if self.modal != Modal::None {
            root = root.child(self.render_modal(cx));
        }
        root
    }
}

impl WorkbenchView {
    fn render_desk(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().flex().flex_col().size_full().min_h_0();
        // transcript
        let mut transcript = div().id("transcript").flex().flex_col().gap_3().px_8().py_6().w_full().max_w(px(980.0));
        if self.state.timeline.is_empty() {
            transcript = transcript.child(
                div().flex().flex_col().gap_4().pt_10()
                    .child(Label::new("SYNTHCODE / ATELIER").text_color(theme::ink_muted()).text_size(px(10.0)))
                    .child(Label::new("A clear desk for hard problems.").text_color(theme::ink()).text_size(px(30.0)))
                    .child(Label::new("Ask for a change, inspect the proof, or delegate work. Everything here is backed by real harness state.").text_color(theme::ink_soft()).text_size(px(14.0)))
                    .child(div().flex().flex_row().gap_3().mt_2()
                        .child(self.button("starter-1","Explore codebase", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.state.prompt_text="Explore the codebase and summarize the main crates and entry points.".into(); v.prompt_cursor=v.state.prompt_text.len(); v.prompt_anchor=v.prompt_cursor; v.active_input=ActiveInput::Prompt; cx.notify(); })))
                        .child(self.button("starter-2","Trace a bug", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.state.prompt_text="Find the root cause of this bug and propose a minimal fix:".into(); v.prompt_cursor=v.state.prompt_text.len(); v.prompt_anchor=v.prompt_cursor; v.active_input=ActiveInput::Prompt; cx.notify(); })))
                        .child(self.button("starter-3","Review changes", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.state.active_section=GuiSection::Proofs; cx.notify(); }))))
            );
        } else {
            for (i, item) in self.state.timeline.iter().enumerate() {
                transcript = transcript.child(self.render_timeline_item(i, item));
            }
        }
        let max_y = f32::from(self.transcript_scroll.max_offset().y);
        let off_y = f32::from(self.transcript_scroll.offset().y);
        let next = crate::follow_after_scroll(crate::FollowState { follow_latest: self.follow_latest, stick_to_bottom: self.stick_to_bottom }, off_y, max_y, 4.0);
        self.follow_latest = next.follow_latest;
        self.stick_to_bottom = next.stick_to_bottom;

        let mut scroller = div().id("transcript-scroll").flex_1().min_h_0().w_full().overflow_y_scroll().track_scroll(&self.transcript_scroll)
            .on_scroll(cx.listener(|view, _event: &gpui_kit::ScrollEvent, _window, cx| {
                let max_y = f32::from(view.transcript_scroll.max_offset().y);
                let off_y = f32::from(view.transcript_scroll.offset().y);
                let next = crate::follow_after_scroll(crate::FollowState { follow_latest: view.follow_latest, stick_to_bottom: view.stick_to_bottom }, off_y, max_y, 4.0);
                if next.follow_latest != view.follow_latest || next.stick_to_bottom != view.stick_to_bottom {
                    view.follow_latest = next.follow_latest;
                    view.stick_to_bottom = next.stick_to_bottom;
                    cx.notify();
                }
            }));
        scroller = scroller.child(div().flex().flex_col().items_center().w_full().child(transcript));

        // composer
        let focused = self.active_input == ActiveInput::Prompt && self.modal == Modal::None;
        let editor = self.render_editor("prompt", &self.state.prompt_text, self.prompt_cursor, self.prompt_anchor, "Describe the change you want to make…", focused, 72.0, 160.0)
            .on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.active_input=ActiveInput::Prompt; v.state.active_section=GuiSection::Desk; cx.notify(); }));
        let send = self.button("send","Send ↵", true)
            .on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.submit_prompt(); cx.notify(); }));
        let hint = Label::new("Enter send · Shift+Enter newline · Ctrl/Cmd+K commands · Ctrl/Cmd+U undo · Esc stop").text_color(theme::ink_muted()).text_size(px(10.0));
        let composer = div().w_full().border_t_1().border_color(theme::rule()).bg(theme::paper()).px_8().py_4().flex().flex_row().justify_center()
            .child(div().w_full().max_w(px(980.0)).flex().flex_col().gap_2()
                .child(Label::new("PROMPT").text_color(theme::ink_muted()).text_size(px(10.0)))
                .child(editor)
                .child(div().flex().flex_row().items_center().justify_between().gap_3()
                    .child(hint)
                    .child(div().flex().flex_row().gap_2().items_center()
                        .child(Label::new(if self.follow_latest { "FOLLOW" } else { "PAUSED" }).text_color(if self.follow_latest { theme::ink_muted() } else { theme::warning() }).text_size(px(10.0)))
                        .when(!self.follow_latest, |d| d.child(self.button("latest","Latest ↓", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.follow_latest = true; v.stick_to_bottom = true; v.transcript_scroll.scroll_to_bottom(); cx.notify(); }))))
                        .child(self.button("cmd-open","Commands", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.open_palette(); cx.notify(); })))
                        .child(send))));

        col = col.child(scroller).child(composer);
        col
    }

    fn render_timeline_item(&self, i: usize, item: &GuiTimelineItem) -> Stateful<Div> {
        let (tag_color, border, bg) = match item.kind {
            TimelineKind::User => (theme::accent(), theme::accent(), theme::paper()),
            TimelineKind::Assistant => (theme::accent(), theme::rule(), theme::paper()),
            TimelineKind::ToolRunning => (theme::info(), theme::info(), theme::info_tint()),
            TimelineKind::ToolOk => (theme::success(), theme::success(), theme::success_tint()),
            TimelineKind::ToolError => (theme::error(), theme::error(), theme::error_tint()),
            TimelineKind::Approval => (theme::warning(), theme::warning(), theme::warning_tint()),
            TimelineKind::ApprovalAllowed => (theme::success(), theme::success(), theme::success_tint()),
            TimelineKind::ApprovalDenied => (theme::error(), theme::error(), theme::error_tint()),
            TimelineKind::Done => (theme::ink_muted(), theme::rule(), theme::paper()),
            TimelineKind::Error => (theme::error(), theme::error(), theme::error_tint()),
            TimelineKind::System => (theme::ink_muted(), theme::rule(), theme::paper_sunk()),
        };
        let label = item.tag();
        let mut body = div().flex().flex_col().gap_1().flex_1().min_w_0();
        let mut header = div().flex().flex_row().gap_2().items_center();
        header = header.child(Label::new(label.to_string()).text_color(tag_color).text_size(px(10.0)));
        if let Some(tool) = &item.tool { header = header.child(Label::new(tool.clone()).text_color(theme::ink()).text_size(px(11.0))); }
        if let Some(code) = &item.code { header = header.child(Label::new(code.clone()).text_color(theme::ink_muted()).text_size(px(10.0))); }
        body = body.child(header);
        let (preview, _) = bounded_preview(&item.text, crate::TIMELINE_PREVIEW_MAX_LINES, crate::TIMELINE_PREVIEW_MAX_CHARS);
        body = body.child(Label::new(preview).text_color(theme::ink_soft()).text_size(px(14.0)));
        if !item.changed_files.is_empty() {
            let (shown, more) = crate::touched_files_display(&item.changed_files, 8);
            let mut files = div().flex().flex_row().flex_wrap().gap_2().mt_1();
            for (fi, f) in shown.iter().enumerate() {
                files = files.child(div().id(SharedString::from(format!("tl-{i}-file-{fi}"))).px_2().py_1().border_1().border_color(theme::rule()).bg(theme::paper_raised()).child(Label::new(f.clone()).text_color(theme::ink_muted()).text_size(px(10.0))));
            }
            if more > 0 {
                files = files.child(div().id(SharedString::from(format!("tl-{i}-file-more"))).px_2().py_1().child(Label::new(format!("+{more} more files")).text_color(theme::ink_muted()).text_size(px(10.0))));
            }
            body = body.child(files);
        }
        let mut row = div().id(SharedString::from(format!("tl-{i}"))).w_full().flex().flex_row().gap_3();
        // left marker
        row = row.child(div().w(px(4.0)).min_h(px(20.0)).bg(border));
        row = row.child(div().flex_1().min_w_0().px_3().py_2().bg(bg).border_1().border_color(theme::rule()).child(body));
        row
    }
}

impl WorkbenchView {
    fn render_proofs(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        self.state.ensure_diff_selection();
        let mut root = div().flex().flex_row().size_full().min_h_0().gap_0();
        // file list
        let mut list = div().w(px(260.0)).min_w(px(220.0)).h_full().border_r_1().border_color(theme::rule()).bg(theme::paper_sunk()).flex().flex_col();
        list = list.child(div().px_4().py_3().border_b_1().border_color(theme::rule()).child(Label::new(format!("FILES · {}", self.state.diff_count())).text_color(theme::ink_muted()).text_size(px(10.0))));
        let mut files_col = div().id("diff-files").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.diff_files_scroll);
        if self.state.diffs.is_empty() {
            files_col = files_col.child(div().px_4().py_6().child(Label::new("No changed files.").text_color(theme::ink_muted()).text_size(px(12.0))));
        } else {
            for (path, diff) in self.state.diffs.iter() {
                let stats = diff_stats(diff);
                let selected = self.state.selected_diff.as_deref() == Some(path.as_str());
                let p = path.clone();
                let mut row = div().id(SharedString::from(format!("df-{}", path))).px_3().py_2().cursor_pointer().border_b_1().border_color(theme::rule());
                if selected { row = row.bg(theme::paper_raised()).border_l_2().border_color(theme::accent()); }
                row = row.child(div().flex().flex_col().gap_1()
                    .child(Label::new(path.clone()).text_color(if selected { theme::ink() } else { theme::ink_soft() }).text_size(px(11.0)))
                    .child(div().flex().flex_row().gap_2()
                        .child(Label::new(format!("+{}", stats.additions)).text_color(theme::success()).text_size(px(10.0)))
                        .child(Label::new(format!("-{}", stats.deletions)).text_color(theme::error()).text_size(px(10.0)))));
                row = row.on_mouse_down(MouseButton::Left, cx.listener(move |v,_,window,cx|{ window.focus(&v.root_focus, cx); v.state.select_diff(p.clone()); v.diff_body_scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(0.))); cx.notify(); }));
                files_col = files_col.child(row);
            }
        }
        list = list.child(files_col);

        // diff view
        let mut view = div().flex_1().min_w_0().min_h_0().flex().flex_col().bg(theme::paper());
        if let Some((path, diff)) = self.state.selected_diff_text().map(|(p,d)|(p.to_string(), d.to_string())) {
            let stats = diff_stats(&diff);
            view = view.child(div().px_5().py_3().border_b_1().border_color(theme::rule()).flex().flex_row().items_center().justify_between()
                .child(div().flex().flex_col()
                    .child(Label::new(path).text_color(theme::ink()).text_size(px(13.0)))
                    .child(div().flex().flex_row().gap_2()
                        .child(Label::new(format!("+{} additions", stats.additions)).text_color(theme::success()).text_size(px(10.0)))
                        .child(Label::new(format!("-{} deletions", stats.deletions)).text_color(theme::error()).text_size(px(10.0)))))
                .child(self.stamp(match self.state.diff_layout { DiffLayout::Unified=>"UNIFIED", DiffLayout::Split=>"SPLIT"}, theme::ink_muted(), theme::rule())));
            let mut body = div().id("diff-body").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.diff_body_scroll).p_4();
            match self.state.diff_layout {
                DiffLayout::Unified => {
                    let mut col = div().flex().flex_col().w_full();
                    let total = diff.lines().count();
                    let mut shown = 0usize;
                    for (i,line) in diff.lines().enumerate() {
                        if i >= DIFF_PREVIEW_MAX_LINES { break; }
                        shown += 1;
                        let (bg, fg, _prefix) = if line.starts_with('+') && !line.starts_with("+++") { (theme::success_tint(), theme::success(), "+") }
                            else if line.starts_with('-') && !line.starts_with("---") { (theme::error_tint(), theme::error(), "-") }
                            else if line.starts_with("@@") { (theme::info_tint(), theme::info(), "@") }
                            else { (theme::paper(), theme::ink_soft(), " ") };
                        let text = if line.starts_with("@@") { line.to_string() } else { line.to_string() };
                        col = col.child(div().w_full().bg(bg).px_2().py(px(2.0))
                            .child(Label::new(text).text_color(fg).text_size(px(12.0))));
                    }
                    if total > shown { col = col.child(div().px_2().py_2().child(Label::new(format!("… +{} more lines", total-shown)).text_color(theme::ink_muted()).text_size(px(11.0)))); }
                    body = body.child(col);
                }
                DiffLayout::Split => {
                    let rows = split_diff_rows(&diff);
                    let total = rows.len();
                    let mut grid = div().flex().flex_col().w_full();
                    // header
                    grid = grid.child(div().flex().flex_row().w_full().border_b_1().border_color(theme::rule()).mb_1()
                        .child(div().flex_1().px_2().py_1().child(Label::new("BEFORE").text_color(theme::ink_muted()).text_size(px(10.0))))
                        .child(div().w(px(1.0)).bg(theme::rule()))
                        .child(div().flex_1().px_2().py_1().child(Label::new("AFTER").text_color(theme::ink_muted()).text_size(px(10.0)))));
                    for (i,rowd) in rows.iter().take(DIFF_PREVIEW_MAX_LINES).enumerate() {
                        let (lbg,lfg) = match rowd.kind { SplitDiffKind::Del | SplitDiffKind::Change => (theme::error_tint(), theme::error()), SplitDiffKind::Hunk => (theme::info_tint(), theme::info()), SplitDiffKind::Meta => (theme::paper_sunk(), theme::ink_muted()), _ => (theme::paper(), theme::ink_soft()) };
                        let (rbg,rfg) = match rowd.kind { SplitDiffKind::Add | SplitDiffKind::Change => (theme::success_tint(), theme::success()), SplitDiffKind::Hunk => (theme::info_tint(), theme::info()), SplitDiffKind::Meta => (theme::paper_sunk(), theme::ink_muted()), _ => (theme::paper(), theme::ink_soft()) };
                        let lmark = match rowd.kind { SplitDiffKind::Del | SplitDiffKind::Change => "- ", SplitDiffKind::Hunk|SplitDiffKind::Meta => "", _ => "  " };
                        let rmark = match rowd.kind { SplitDiffKind::Add | SplitDiffKind::Change => "+ ", SplitDiffKind::Hunk|SplitDiffKind::Meta => "", _ => "  " };
                        let mut row = div().id(SharedString::from(format!("diff-row-{i}"))).flex().flex_row().w_full().border_b_1().border_color(theme::rule());
                        row = row.child(div().flex_1().min_w_0().bg(lbg).px_2().py(px(2.0)).child(Label::new(format!("{}{}", lmark, rowd.left)).text_color(lfg).text_size(px(12.0))));
                        row = row.child(div().w(px(1.0)).bg(theme::rule()));
                        row = row.child(div().flex_1().min_w_0().bg(rbg).px_2().py(px(2.0)).child(Label::new(format!("{}{}", rmark, rowd.right)).text_color(rfg).text_size(px(12.0))));
                        grid = grid.child(row);
                    }
                    if total > DIFF_PREVIEW_MAX_LINES { grid = grid.child(div().px_2().py_2().child(Label::new(format!("… +{} more lines", total-DIFF_PREVIEW_MAX_LINES)).text_color(theme::ink_muted()).text_size(px(11.0)))); }
                    body = body.child(grid);
                }
            }
            view = view.child(body);
        } else {
            view = view.child(div().flex_1().w_full().flex().items_center().justify_center().child(
                div().flex().flex_col().items_center().gap_2()
                    .child(Label::new("Nothing changed yet.").text_color(theme::ink()).text_size(px(20.0)))
                    .child(Label::new("Diffs will appear here when the harness reports real file changes.").text_color(theme::ink_muted()).text_size(px(13.0)))
            ));
        }
        root = root.child(list).child(view);
        root
    }
}

impl WorkbenchView {
    fn render_makers(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().id("makers-scroll").flex().flex_col().size_full().min_h_0().p_6().gap_3().overflow_y_scroll().track_scroll(&self.makers_scroll);
        if self.state.subagents.is_empty() {
            col = col.child(div().pt_10().flex().flex_col().gap_2()
                .child(Label::new("No delegated work yet.").text_color(theme::ink()).text_size(px(22.0)))
                .child(Label::new("Subagent activity will appear here with real status, summaries, and touched files.").text_color(theme::ink_muted()).text_size(px(13.0))));
            return col;
        }
        for (id, agent) in self.state.subagents.clone().iter() {
            let (status_label, tone) = crate::normalize_subagent_status(&agent.status);
            let (status_color, bg) = match tone {
                crate::GuiStatusTone::Info => (theme::info(), theme::info_tint()),
                crate::GuiStatusTone::Success => (theme::success(), theme::success_tint()),
                crate::GuiStatusTone::Error => (theme::error(), theme::error_tint()),
                crate::GuiStatusTone::Warning => (theme::warning(), theme::warning_tint()),
                crate::GuiStatusTone::Neutral => (theme::ink_muted(), theme::paper_raised()),
            };
            let mut card = div().id(SharedString::from(format!("agent-{}", id))).w_full().bg(bg).border_1().border_color(theme::rule()).px_4().py_3().flex().flex_col().gap_2();
            card = card.child(div().flex().flex_row().items_center().justify_between()
                .child(div().flex().flex_row().gap_3().items_center()
                    .child(Label::new(agent.role.clone()).text_color(theme::ink()).text_size(px(14.0)))
                    .child(self.stamp(status_label.to_string(), status_color, status_color)))
                .child(Label::new(id.clone()).text_color(theme::ink_muted()).text_size(px(10.0))));
            if !agent.summary.is_empty() {
                card = card.child(Label::new(agent.summary.clone()).text_color(theme::ink_soft()).text_size(px(12.0)));
            }
            if !agent.touched_files.is_empty() {
                let (shown, more) = crate::touched_files_display(&agent.touched_files, 10);
                let mut files = div().flex().flex_row().flex_wrap().gap_2();
                for (fi,f) in shown.iter().enumerate() {
                    files = files.child(div().id(SharedString::from(format!("tf-{}-{}", id, fi))).px_2().py_1().border_1().border_color(theme::rule()).bg(theme::paper()).child(Label::new(f.clone()).text_color(theme::ink_muted()).text_size(px(10.0))));
                }
                if more > 0 { files = files.child(div().px_2().py_1().child(Label::new(format!("+{more} more files")).text_color(theme::ink_muted()).text_size(px(10.0)))); }
                card = card.child(files);
            }
            if matches!(crate::normalize_subagent_status(&agent.status).0, "RUNNING") {
                let sid = id.clone();
                card = card.child(self.button(format!("stop-agent-{}", id), "Stop agent", false)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v,_,_,cx|{ v.send(HarnessCommand::StopSubagent { subagent_id: sid.clone() }); v.state.status_line = format!("STOP REQUESTED · {}", sid); cx.notify(); })));
            }
            col = col.child(card);
        }
        col
    }

    fn render_voice(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div().id("voice-scroll").flex().flex_col().size_full().min_h_0().p_6().gap_4().overflow_y_scroll().track_scroll(&self.voice_scroll);
        let mut top = div().flex().flex_row().gap_4().w_full();
        // output panel
        let mut out = div().flex_1().min_w_0().bg(theme::paper()).border_1().border_color(theme::rule()).p_4().flex().flex_col().gap_3();
        out = out.child(Label::new("OUTPUT").text_color(theme::ink_muted()).text_size(px(10.0)));
        out = out.child(div().flex().flex_row().gap_3().items_center()
            .child(Label::new(self.state.active_voice.clone()).text_color(theme::ink()).text_size(px(20.0)))
            .child(self.stamp(voice_status_label(self.state.voice_status).to_string(), match self.state.voice_status { synthcode_channels::VoiceStatus::Speaking=>theme::accent(), synthcode_channels::VoiceStatus::Error=>theme::error(), synthcode_channels::VoiceStatus::Idle=>theme::ink_muted(), _=>theme::info() }, theme::rule())));
        if self.state.voice_status == synthcode_channels::VoiceStatus::Speaking {
            let rms = (self.state.waveform_rms * 20.0).round().clamp(0.0, 20.0) as usize;
            let bar = format!("{}{}", "█".repeat(rms), "░".repeat(20-rms));
            out = out.child(Label::new(format!("RMS  {bar}")).text_color(theme::accent()).text_size(px(12.0)));
        } else {
            out = out.child(Label::new("RMS shown only during real speaking output.").text_color(theme::ink_muted()).text_size(px(11.0)));
        }
        let focused_speak = self.active_input == ActiveInput::Speak && self.modal == Modal::None;
        let speak_editor = self.render_editor("speak", &self.speak_text, self.speak_cursor, self.speak_anchor, "Text to speak…", focused_speak, 44.0, 90.0)
            .on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.active_input=ActiveInput::Speak; cx.notify(); }));
        out = out.child(speak_editor);
        let mute_label = if self.state.voice_muted { "Unmute" } else { "Mute" };
        out = out.child(div().flex().flex_row().gap_2()
            .child(self.button("speak-btn","Speak", true).on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.submit_speak(); cx.notify(); })))
            .child(self.button("stop-speech","Stop speech", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.send(HarnessCommand::StopSpeech); cx.notify(); })))
            .child(self.button("voice-mute", mute_label, self.state.voice_muted).on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.toggle_mute(); cx.notify(); }))));

        // input panel
        let mut inp = div().flex_1().min_w_0().bg(theme::paper()).border_1().border_color(theme::rule()).p_4().flex().flex_col().gap_3();
        inp = inp.child(Label::new("INPUT").text_color(theme::ink_muted()).text_size(px(10.0)));
        inp = inp.child(div().flex().flex_row().gap_3().items_center()
            .child(Label::new(format!("STT model · {}", self.state.stt_model)).text_color(theme::ink()).text_size(px(13.0)))
            .child(self.stamp(crate::stt_status_label(self.state.stt_status).to_string(), match self.state.stt_status { synthcode_channels::SttStatus::Listening=>theme::info(), synthcode_channels::SttStatus::Error=>theme::error(), synthcode_channels::SttStatus::Idle=>theme::ink_muted(), _=>theme::info() }, theme::rule())));
        if let Some(partial) = &self.state.stt_partial {
            inp = inp.child(div().flex().flex_col().gap_1()
                .child(Label::new("PROVISIONAL").text_color(theme::warning()).text_size(px(9.0)))
                .child(Label::new(partial.clone()).text_color(theme::ink_soft()).text_size(px(13.0))));
        } else {
            inp = inp.child(Label::new("Final transcript is appended to the prompt. Partial text stays provisional.").text_color(theme::ink_muted()).text_size(px(11.0)));
        }
        inp = inp.child(div().flex().flex_row().gap_2()
            .child(self.button("stt-start","Start mic", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.send(HarnessCommand::StartListening); cx.notify(); })))
            .child(self.button("stt-stop","Stop mic", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.send(HarnessCommand::StopListening); cx.notify(); }))));

        top = top.child(out).child(inp);
        root = root.child(top);

        // catalog
        let mut cat = div().w_full().bg(theme::paper()).border_1().border_color(theme::rule()).p_4().flex().flex_col().gap_2();
        cat = cat.child(div().flex().flex_row().items_center().justify_between()
            .child(Label::new("VOICE CATALOG").text_color(theme::ink_muted()).text_size(px(10.0)))
            .child(if let Some(p) = self.state.voice_progress { Label::new(format!("progress {:.0}%", p*100.0)).text_color(theme::info()).text_size(px(10.0)) } else { Label::new("No download in progress").text_color(theme::ink_muted()).text_size(px(10.0)) }));
        let mut voices = self.state.voice_catalog.clone();
        voices.sort_by(|a,b| (a.id != self.state.active_voice).cmp(&(b.id != self.state.active_voice)).then(a.id.cmp(&b.id)));
        for v in voices {
            let selected = v.id == self.state.active_voice;
            let vid = v.id.clone();
            let cached = v.cached;
            let mut row = div().id(SharedString::from(format!("voice-{}", v.id))).flex().flex_row().items_center().justify_between().px_3().py_2().border_b_1().border_color(theme::rule()).cursor_pointer();
            if selected { row = row.bg(theme::accent_tint()); }
            let meta = format!("{} · {}", crate::voice_group_label(v.group), crate::voice_gender_label(v.gender));
            row = row.child(div().flex().flex_row().gap_3().items_center()
                .child(Label::new(if selected { format!("● {}", v.id) } else { format!("  {}", v.id) }).text_color(if selected { theme::accent() } else { theme::ink() }).text_size(px(12.0)))
                .child(Label::new(meta).text_color(theme::ink_muted()).text_size(px(10.0)))
                .child(self.stamp(if cached {"LOCAL"} else {"REMOTE"}.to_string(), if cached { theme::success() } else { theme::ink_muted() }, theme::rule())));
            let vid_row = vid.clone();
            row = row.on_mouse_down(MouseButton::Left, cx.listener(move |v,_,window,cx|{ window.focus(&v.root_focus, cx); v.state.active_voice = vid_row.clone(); v.send(HarnessCommand::SelectVoice{voice_id: vid_row.clone()}); cx.notify(); }));
            let mut right = div().flex().flex_row().gap_2();
            let vid2 = vid.clone();
            right = right.child(self.button(format!("sel-{}", vid), "Select", selected).on_mouse_down(MouseButton::Left, cx.listener(move |v,_,window,cx|{ window.focus(&v.root_focus, cx); v.state.active_voice = vid2.clone(); v.send(HarnessCommand::SelectVoice{voice_id: vid2.clone()}); cx.notify(); })));
            if !cached {
                let vid3 = vid.clone();
                right = right.child(self.button(format!("dl-{}", vid), "Download", false).on_mouse_down(MouseButton::Left, cx.listener(move |v,_,_,cx|{ v.send(HarnessCommand::DownloadVoice{voice_id: vid3.clone()}); v.state.status_line = format!("DOWNLOADING · {}", vid3); cx.notify(); })));
            }
            row = row.child(right);
            cat = cat.child(row);
        }
        root = root.child(cat);
        root
    }
}

impl WorkbenchView {
    fn render_modal(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let scrim = div().id("modal-scrim").absolute().top_0().left_0().size_full().bg(theme::scrim()).flex().items_center().justify_center().occlude();
        let panel = |title: &str, subtitle: &str| {
            div().w(px(680.0)).max_w(px(900.0)).max_h(px(560.0)).overflow_hidden().bg(theme::paper_raised()).border_1().border_color(theme::rule_strong()).p_6().flex().flex_col().gap_3()
                .child(div().w(px(64.0)).h(px(4.0)).bg(theme::accent()))
                .child(Label::new(title.to_string()).text_color(theme::ink()).text_size(px(22.0)))
                .child(Label::new(subtitle.to_string()).text_color(theme::ink_muted()).text_size(px(12.0)))
        };
        match self.modal {
            Modal::Approval => {
                let (call_id, reason, preview) = if let Some(p) = &self.state.pending_approval {
                    (p.call_id.clone(), p.reason.clone(), p.preview.clone())
                } else { ("-".into(), "No pending approval".into(), "".into()) };
                let (reason_text, _) = bounded_preview(&reason, 3, 300);
                let (preview_text, _) = bounded_preview(&preview, 14, 800);
                let mut p = panel("SIGN-OFF REQUIRED", "A real harness action is waiting for approval. Allow once, allow for session, or deny.");
                p = p.child(div().flex().flex_row().gap_2().child(self.stamp("WAITING FOR APPROVAL", theme::warning(), theme::warning())).child(Label::new(format!("call {call_id}")).text_color(theme::ink_muted()).text_size(px(10.0))));
                let mut body = div().id("approval-body").flex().flex_col().gap_2().max_h(px(280.0)).overflow_y_scroll().track_scroll(&self.modal_scroll);
                body = body.child(Label::new(reason_text).text_color(theme::ink()).text_size(px(14.0)));
                body = body.child(div().w_full().bg(theme::paper_sunk()).border_1().border_color(theme::rule()).p_3().child(Label::new(if preview_text.is_empty() {"(no preview)".into()} else {preview_text}).text_color(theme::ink_soft()).text_size(px(12.0))));
                p = p.child(body);
                p = p.child(div().flex().flex_row().gap_2().mt_2()
                    .child(self.button("ap-allow","Allow once [Y]", true).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.approve(ApprovalDecision::AllowOnce); cx.notify(); })))
                    .child(self.button("ap-session","Allow session [A]", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.approve(ApprovalDecision::AllowSession); cx.notify(); })))
                    .child(self.button("ap-deny","Deny [N]", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.approve(ApprovalDecision::Deny{reason:"denied in GUI".into()}); cx.notify(); }))));
                p = p.child(Label::new("Keys: Y allow once · A allow session · N or Esc deny").text_color(theme::ink_muted()).text_size(px(10.0)));
                scrim.child(p)
            }
            Modal::Palette => {
                let query = self.palette_query.clone();
                let actions = filter_gui_actions(&self.state, &query);
                self.palette_selected = crate::clamp_palette_selection(self.palette_selected, actions.len());
                if !actions.is_empty() { self.palette_scroll.scroll_to_item(self.palette_selected); }
                let mut p = panel("COMMANDS", "Search and run a real workbench action.");
                let focused = self.active_input == ActiveInput::Palette;
                let ed = self.render_editor("palette", &self.palette_query, self.palette_cursor, self.palette_anchor, "Type to filter commands…", focused, 24.0, 48.0)
                    .on_mouse_down(MouseButton::Left, cx.listener(|v,_,window,cx|{ window.focus(&v.root_focus, cx); v.active_input=ActiveInput::Palette; cx.notify(); }));
                p = p.child(ed);
                let mut list = div().id("palette-list").flex().flex_col().max_h(px(320.0)).overflow_y_scroll().track_scroll(&self.palette_scroll).border_1().border_color(theme::rule());
                if actions.is_empty() {
                    list = list.child(div().px_3().py_3().child(Label::new("No matching commands.").text_color(theme::ink_muted()).text_size(px(12.0))));
                } else {
                    for (i, action) in actions.iter().enumerate() {
                        let selected = i == self.palette_selected;
                        let a = *action;
                        let mut row = div().id(SharedString::from(format!("pal-{i}"))).px_3().py_2().flex().flex_row().items_center().justify_between().cursor_pointer();
                        if selected { row = row.bg(theme::accent_tint()).border_l_2().border_color(theme::accent()); }
                        row = row.child(Label::new(a.label().to_string()).text_color(theme::ink()).text_size(px(12.0)));
                        row = row.child(Label::new(a.shortcut().to_string()).text_color(theme::ink_muted()).text_size(px(10.0)));
                        row = row.on_mouse_down(MouseButton::Left, cx.listener(move |v,_,window,cx|{ window.focus(&v.root_focus, cx); v.run_palette_action(a); cx.notify(); }));
                        list = list.child(row);
                    }
                }
                p = p.child(list);
                p = p.child(div().flex().flex_row().gap_2().child(Label::new("Enter run · Up/Down select · Esc close").text_color(theme::ink_muted()).text_size(px(10.0))));
                scrim.child(p)
            }
            Modal::Provider => {
                let mut p = panel("PROVIDER / MODEL", "Set the active provider and model. Format: provider/model.");
                let focused = self.active_input == ActiveInput::Provider;
                let ed = self.render_editor("provider", &self.provider_input, self.provider_cursor, self.provider_anchor, "ollama/llama3.2", focused, 24.0, 48.0)
                    .on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.active_input=ActiveInput::Provider; cx.notify(); }));
                p = p.child(ed);
                p = p.child(Label::new("API KEY (optional — overrides env var)").text_color(theme::ink_muted()).text_size(px(11.0)));
                let key_focused = self.active_input == ActiveInput::ProviderKey;
                let key_ed = self.render_editor("provider-key", &self.provider_key_input, self.provider_key_cursor, self.provider_key_anchor, "sk-…", key_focused, 24.0, 48.0)
                    .on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.active_input=ActiveInput::ProviderKey; cx.notify(); }));
                p = p.child(key_ed);
                if let Some(err) = &self.provider_error { p = p.child(Label::new(err.clone()).text_color(theme::error()).text_size(px(11.0))); }
                p = p.child(div().flex().flex_row().gap_2()
                    .child(self.button("prov-set","Set provider", true).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.submit_provider(); cx.notify(); })))
                    .child(self.button("prov-cancel","Cancel", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.close_modal(); cx.notify(); }))));
                scrim.child(p)
            }
            Modal::Session => {
                let mut p = panel("SESSION", "Start a fresh session or load an existing session id.");
                p = p.child(div().flex().flex_row().gap_2().child(self.button("sess-new","New session", true).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.new_session(); cx.notify(); }))));
                p = p.child(Label::new("Load existing session").text_color(theme::ink_muted()).text_size(px(11.0)));
                let focused = self.active_input == ActiveInput::Session;
                let ed = self.render_editor("session", &self.session_input, self.session_cursor, self.session_anchor, "session id", focused, 24.0, 48.0)
                    .on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.active_input=ActiveInput::Session; cx.notify(); }));
                p = p.child(ed);
                if let Some(err) = &self.session_error { p = p.child(Label::new(err.clone()).text_color(theme::error()).text_size(px(11.0))); }
                p = p.child(div().flex().flex_row().gap_2()
                    .child(self.button("sess-load","Load session", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.submit_load_session(); cx.notify(); })))
                    .child(self.button("sess-cancel","Cancel", false).on_mouse_down(MouseButton::Left, cx.listener(|v,_,_,cx|{ v.close_modal(); cx.notify(); }))));
                scrim.child(p)
            }
            Modal::None => div().id("modal-none"),
        }
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.root_focus, cx);
        let key = event.keystroke.key.as_str().to_string();
        let lower = key.to_lowercase();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;
        let mods = crate::editor::Modifiers { control: event.keystroke.modifiers.control, alt, shift, platform: event.keystroke.modifiers.platform };

        // Approval modal captures keys (no global shortcuts)
        if self.modal == Modal::Approval {
            if !ctrl && !alt {
                match lower.as_str() {
                    "y" => { self.approve(ApprovalDecision::AllowOnce); cx.notify(); return; }
                    "a" => { self.approve(ApprovalDecision::AllowSession); cx.notify(); return; }
                    "n" | "escape" => { self.approve(ApprovalDecision::Deny { reason: "denied in GUI".into() }); cx.notify(); return; }
                    _ => {}
                }
            }
            // swallow everything while approval modal is open
            return;
        }

        // Non-approval modal: scoped editing only
        if self.modal != Modal::None {
            if lower == "escape" { self.close_modal(); cx.notify(); return; }
            if ctrl && !alt {
                match lower.as_str() {
                    "a" => { self.select_all(); cx.notify(); return; }
                    "c" => { if let Some(sel) = self.selected_text() { cx.write_to_clipboard(ClipboardItem::new_string(sel.clone())); self.clipboard = sel; cx.notify(); return; } }
                    "x" => { if let Some(sel) = self.selected_text() { cx.write_to_clipboard(ClipboardItem::new_string(sel.clone())); self.clipboard = sel; self.delete_selection(); cx.notify(); return; } }
                    "v" => {
                        if let Some(item) = cx.read_from_clipboard() {
                            if let Some(text) = item.text() {
                                let mut t = text.replace("\r\n","\n").replace('\r',"\n");
                                if matches!(self.modal, Modal::Provider|Modal::Session|Modal::Palette) { t = crate::editor::sanitize_single_line(&t); }
                                self.insert_text(&t); if self.modal == Modal::Palette { self.palette_selected = 0; } cx.notify(); return;
                            }
                        }
                        if !self.clipboard.is_empty() { let mut t=self.clipboard.clone(); if matches!(self.modal, Modal::Provider|Modal::Session|Modal::Palette) { t = crate::editor::sanitize_single_line(&t); } self.insert_text(&t); if self.modal==Modal::Palette { self.palette_selected=0; } cx.notify(); return; }
                    }
                    "backspace" => { if self.active_input != ActiveInput::None { let (buf,c,a)=self.active_buf(); let _=crate::editor::delete_word_left(buf,c,a); if self.modal==Modal::Palette { self.palette_selected=0; } cx.notify(); } return; }
                    "delete" => { if self.active_input != ActiveInput::None { let (buf,c,a)=self.active_buf(); let _=crate::editor::delete_word_right(buf,c,a); if self.modal==Modal::Palette { self.palette_selected=0; } cx.notify(); } return; }
                    "left" => { let (buf,c,a)=self.active_buf(); let np = crate::editor::move_word_left(buf, *c); *c=np; if !shift {*a=*c;} cx.notify(); return; }
                    "right" => { let (buf,c,a)=self.active_buf(); let np = crate::editor::move_word_right(buf, *c); *c=np; if !shift {*a=*c;} cx.notify(); return; }
                    "home" => { let (_buf,c,a)=self.active_buf(); *c=0; if !shift {*a=*c;} cx.notify(); return; }
                    "end" => { let (buf,c,a)=self.active_buf(); *c=buf.len(); if !shift {*a=*c;} cx.notify(); return; }
                    _ => { return; } // block global nav shortcuts while modal open
                }
            }
            match lower.as_str() {
                "enter" => {
                    match self.modal {
                        Modal::Palette => {
                            let actions = filter_gui_actions(&self.state, &self.palette_query);
                            if let Some(a) = actions.get(self.palette_selected.min(actions.len().saturating_sub(1))) { let a=*a; self.run_palette_action(a); }
                        }
                        Modal::Provider => { self.submit_provider(); }
                        Modal::Session => { self.submit_load_session(); }
                        _ => {}
                    }
                    cx.notify(); return;
                }
                "up" => {
                    if self.modal == Modal::Palette {
                        let actions = filter_gui_actions(&self.state, &self.palette_query);
                        if !actions.is_empty() { self.palette_selected = self.palette_selected.saturating_sub(1); }
                    }
                    cx.notify(); return;
                }
                "down" => {
                    if self.modal == Modal::Palette {
                        let actions = filter_gui_actions(&self.state, &self.palette_query);
                        if !actions.is_empty() { self.palette_selected = (self.palette_selected + 1).min(actions.len()-1); }
                    }
                    cx.notify(); return;
                }
                "backspace" => { self.backspace(); if self.modal==Modal::Palette { self.palette_selected=0; } cx.notify(); return; }
                "delete" => { self.delete_forward(); if self.modal==Modal::Palette { self.palette_selected=0; } cx.notify(); return; }
                "left" => {
                    if ctrl { let (buf,c,a)=self.active_buf(); let np = crate::editor::move_word_left(buf, *c); *c=np; if !shift {*a=*c;} }
                    else { self.move_left(shift); }
                    cx.notify(); return;
                }
                "right" => {
                    if ctrl { let (buf,c,a)=self.active_buf(); let np = crate::editor::move_word_right(buf, *c); *c=np; if !shift {*a=*c;} }
                    else { self.move_right(shift); }
                    cx.notify(); return;
                }
                "home" => { let (buf,c,a)=self.active_buf(); *c = if ctrl {0} else {crate::editor::line_start(buf,*c)}; if !shift {*a=*c;} cx.notify(); return; }
                "end" => { let (buf,c,a)=self.active_buf(); *c = if ctrl {buf.len()} else {crate::editor::line_end(buf,*c)}; if !shift {*a=*c;} cx.notify(); return; }
                "tab" => { return; }
                _ => {}
            }
            if !ctrl && !alt {
                if let Some(ch) = crate::editor::typed_char(&key, event.keystroke.key_char.as_deref(), mods) {
                    let mut t = ch;
                    if matches!(self.modal, Modal::Provider|Modal::Session|Modal::Palette) { t = crate::editor::sanitize_single_line(&t); }
                    if !t.is_empty() { self.insert_text(&t); if self.modal==Modal::Palette { self.palette_selected=0; } cx.notify(); }
                }
            }
            return;
        }

        // Global shortcuts (no modal)
        if ctrl && !alt {
            match lower.as_str() {
                "k" => { self.open_palette(); cx.notify(); return; }
                "1" => { self.state.active_section = GuiSection::Desk; self.active_input=ActiveInput::Prompt; cx.notify(); return; }
                "2" => { self.state.active_section = GuiSection::Proofs; self.active_input=ActiveInput::None; cx.notify(); return; }
                "3" => { self.state.active_section = GuiSection::Makers; self.active_input=ActiveInput::None; cx.notify(); return; }
                "4" => { self.state.active_section = GuiSection::Voice; self.active_input=ActiveInput::Speak; cx.notify(); return; }
                "u" => { self.send(HarnessCommand::Undo{scope:UndoScope::LastEdit}); cx.notify(); return; }
                "a" => { if self.active_input != ActiveInput::None { self.select_all(); cx.notify(); } return; }
                "c" => { if self.active_input != ActiveInput::None { if let Some(sel) = self.selected_text() { cx.write_to_clipboard(ClipboardItem::new_string(sel.clone())); self.clipboard = sel; cx.notify(); } } return; }
                "x" => { if self.active_input != ActiveInput::None { if let Some(sel) = self.selected_text() { cx.write_to_clipboard(ClipboardItem::new_string(sel.clone())); self.clipboard = sel; self.delete_selection(); cx.notify(); } } return; }
                "v" => {
                    if self.active_input == ActiveInput::None { return; }
                    if let Some(item) = cx.read_from_clipboard() {
                        if let Some(text) = item.text() {
                            let mut t = text.replace("\r\n","\n").replace('\r',"\n");
                            if matches!(self.active_input, ActiveInput::Session|ActiveInput::Provider|ActiveInput::ProviderKey|ActiveInput::Palette) { t = crate::editor::sanitize_single_line(&t); }
                            self.insert_text(&t); cx.notify(); return;
                        }
                    }
                    if !self.clipboard.is_empty() { let mut t=self.clipboard.clone(); if matches!(self.active_input, ActiveInput::Session|ActiveInput::Provider|ActiveInput::ProviderKey|ActiveInput::Palette) { t = crate::editor::sanitize_single_line(&t); } self.insert_text(&t); cx.notify(); return; }
                    return;
                }
                "backspace" => { if self.active_input != ActiveInput::None { let (buf,c,a)=self.active_buf(); let _=crate::editor::delete_word_left(buf,c,a); cx.notify(); } return; }
                "delete" => { if self.active_input != ActiveInput::None { let (buf,c,a)=self.active_buf(); let _=crate::editor::delete_word_right(buf,c,a); cx.notify(); } return; }
                _ => {}
            }
        }

        if lower == "escape" {
            self.send(HarnessCommand::CancelTurn); self.send(HarnessCommand::StopSpeech); self.state.status_line="CANCEL REQUESTED".into(); cx.notify(); return;
        }

        // No active text input (Proofs/Makers browse)
        if self.active_input == ActiveInput::None {
            return;
        }

        match lower.as_str() {
            "enter" => {
                if self.active_input == ActiveInput::Prompt {
                    if shift { self.insert_text("\n"); } else { self.submit_prompt(); }
                    cx.notify(); return;
                } else if self.active_input == ActiveInput::Speak {
                    if shift { self.insert_text("\n"); } else { self.submit_speak(); }
                    cx.notify(); return;
                }
            }
            "backspace" => { self.backspace(); cx.notify(); return; }
            "delete" => { self.delete_forward(); cx.notify(); return; }
            "left" => {
                if ctrl { let (buf,c,a)=self.active_buf(); let np = crate::editor::move_word_left(buf,*c); *c=np; if !shift {*a=*c;} }
                else { self.move_left(shift); }
                cx.notify(); return;
            }
            "right" => {
                if ctrl { let (buf,c,a)=self.active_buf(); let np = crate::editor::move_word_right(buf,*c); *c=np; if !shift {*a=*c;} }
                else { self.move_right(shift); }
                cx.notify(); return;
            }
            "up" => {
                let (buf,c,a)=self.active_buf(); let np = crate::editor::move_up(buf,*c); *c=np; if !shift {*a=*c;} cx.notify(); return;
            }
            "down" => {
                let (buf,c,a)=self.active_buf(); let np = crate::editor::move_down(buf,*c); *c=np; if !shift {*a=*c;} cx.notify(); return;
            }
            "home" => { let (buf,c,a)=self.active_buf(); *c = if ctrl {0} else {crate::editor::line_start(buf,*c)}; if !shift {*a=*c;} cx.notify(); return; }
            "end" => { let (buf,c,a)=self.active_buf(); *c = if ctrl {buf.len()} else {crate::editor::line_end(buf,*c)}; if !shift {*a=*c;} cx.notify(); return; }
            "tab" => { return; }
            _ => {}
        }
        if !ctrl && !alt {
            if let Some(ch) = crate::editor::typed_char(&key, event.keystroke.key_char.as_deref(), mods) {
                self.insert_text(&ch);
                cx.notify();
            }
        }
    }
}

pub fn launch_workbench(state: GuiWorkbenchState, handle: Option<FrontendHandle>) {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let initial = state;
            let mut handle_slot = Some(handle);
            let bounds = gpui_kit::Bounds {
                origin: gpui_kit::point(gpui_kit::px(80.0), gpui_kit::px(60.0)),
                size: gpui_kit::size(gpui_kit::px(1320.0), gpui_kit::px(780.0)),
            };
            let options = WindowOptions {
                window_bounds: Some(gpui_kit::WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui_kit::TitlebarOptions { title: Some("Synthcode Atelier".into()), ..Default::default() }),
                app_id: Some("synthcode".into()),
                window_min_size: Some(gpui_kit::size(gpui_kit::px(1024.0), gpui_kit::px(640.0))),
                focus: true,
                show: true,
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |_, cx| {
                let fe = handle_slot.take().unwrap_or(None);
                cx.new(|cx| WorkbenchView::new(initial.clone(), fe, cx))
            })
            .detach_and_log_err(cx);
        });
}
