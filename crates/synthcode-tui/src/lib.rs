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
    pub turn_active: bool,
    pub active_tool: Option<String>,
    pub turn_started_at: Option<Instant>,
    pub scroll_offset: usize,
    pub scroll_max: usize,
    pub follow_output: bool,
    pub tick: u64,
    pub status_line: String,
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
            turn_active: false,
            active_tool: None,
            turn_started_at: None,
            scroll_offset: 0,
            scroll_max: 0,
            follow_output: true,
            tick: 0,
            status_line: "Ready for a task".to_string(),
        }
    }

    pub fn apply_event(&mut self, event: &HarnessEvent) {
        match event {
            HarnessEvent::TurnStarted { turn_id } => {
                self.status_line = format!("turn {turn_id} running...");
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
                self.timeline.push(TimelineItem {
                    kind: "tool".to_string(),
                    text: format!("[tool] {tool}: {summary}"),
                });
            }
            HarnessEvent::ToolCompleted {
                ok, output_summary, ..
            } => {
                self.active_tool = None;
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
                self.turn_active = false;
                self.active_tool = None;
                self.status_line = format!(
                    "done: {} tool call(s), {} ms",
                    stats.tool_calls, stats.duration_ms
                );
            }
            HarnessEvent::Error { message, .. } => {
                self.turn_active = false;
                self.active_tool = None;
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

    #[derive(Clone, Copy)]
    struct Palette {
        void: Color,
        panel: Color,
        grid: Color,
        frame: Color,
        muted: Color,
        text: Color,
        accent: Color,
        heading: Color,
        assistant: Color,
        user: Color,
        tool: Color,
        warn: Color,
        ok: Color,
        err: Color,
        info: Color,
    }

    impl Palette {
        fn detect() -> Self {
            let light = std::env::var("COLORFGBG")
                .ok()
                .and_then(|value| value.rsplit(';').next()?.parse::<u8>().ok())
                .is_some_and(|background| background >= 8);
            if light {
                Self {
                    void: Color::Indexed(255),
                    panel: Color::Indexed(254),
                    grid: Color::Indexed(251),
                    frame: Color::Indexed(248),
                    muted: Color::Indexed(241),
                    text: Color::Indexed(234),
                    accent: Color::Indexed(25),
                    heading: Color::Indexed(24),
                    assistant: Color::Indexed(233),
                    user: Color::Indexed(130),
                    tool: Color::Indexed(90),
                    warn: Color::Indexed(130),
                    ok: Color::Indexed(28),
                    err: Color::Indexed(160),
                    info: Color::Indexed(26),
                }
            } else {
                Self {
                    void: Color::Indexed(232),
                    panel: Color::Indexed(234),
                    grid: Color::Indexed(236),
                    frame: Color::Indexed(238),
                    muted: Color::Indexed(243),
                    text: Color::Indexed(252),
                    accent: Color::Indexed(39),
                    heading: Color::Indexed(81),
                    assistant: Color::Indexed(255),
                    user: Color::Indexed(222),
                    tool: Color::Indexed(141),
                    warn: Color::Indexed(214),
                    ok: Color::Indexed(114),
                    err: Color::Indexed(203),
                    info: Color::Indexed(75),
                }
            }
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
        let palette = Palette::detect();
        let area = frame.area();
        frame.render_widget(
            Block::default().style(Style::default().bg(palette.void)),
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
                Span::styled(" ◆ ", Style::default().fg(palette.accent)),
                Span::styled(
                    "SYNTHCODE",
                    Style::default()
                        .fg(palette.heading)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("   /   WORKBENCH", Style::default().fg(palette.muted)),
                Span::styled(
                    format!("   {}", state.workspace),
                    Style::default().fg(palette.frame),
                ),
            ]))
            .style(Style::default().bg(palette.panel)),
            header_columns[0],
        );
        if area.width >= 86 {
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        "● ",
                        Style::default().fg(if state.turn_active {
                            palette.accent
                        } else {
                            palette.ok
                        }),
                    ),
                    Span::styled(
                        if state.turn_active {
                            "WORKING  "
                        } else {
                            "READY  "
                        },
                        Style::default()
                            .fg(palette.text)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{} · {}", state.provider, state.model),
                        Style::default().fg(palette.muted),
                    ),
                ]))
                .alignment(ratatui::layout::Alignment::Right)
                .style(Style::default().bg(palette.panel)),
                header_columns[1],
            );
        }

        if wide {
            let columns = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(29), Constraint::Min(0)])
                .split(rows[1]);
            draw_inspector(frame, columns[0], state, palette);
            draw_transcript(frame, columns[1], state, palette);
        } else {
            draw_transcript(frame, rows[1], state, palette);
        }

        let mut next = 2;
        if has_activity {
            draw_activity(frame, rows[next], state, palette);
            next += 1;
        }
        draw_prompt(frame, rows[next], state, palette);
        draw_footer(frame, rows[next + 1], state, palette);
    }

    fn draw_inspector(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        palette: Palette,
    ) {
        let mut lines = vec![
            Line::from(Span::styled(
                " RUNTIME",
                Style::default()
                    .fg(palette.muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(" {}", state.provider),
                Style::default().fg(palette.text),
            )),
            Line::from(Span::styled(
                format!(" {}", state.model),
                Style::default().fg(palette.muted),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " SAFETY MODE",
                Style::default()
                    .fg(palette.muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(" {:?}", state.mode),
                Style::default().fg(palette.accent),
            )),
            Line::from(""),
            Line::from(Span::styled(
                " VOICE",
                Style::default()
                    .fg(palette.muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!(
                    " {} · {}",
                    state.active_voice,
                    if state.voice_muted { "muted" } else { "ready" }
                ),
                Style::default().fg(palette.text),
            )),
            Line::from(Span::styled(
                format!(" STT · {:?}", state.stt_status),
                Style::default().fg(palette.muted),
            )),
            Line::from(""),
            Line::from(Span::styled(
                format!(" AGENTS · {}", state.subagents.len()),
                Style::default()
                    .fg(palette.muted)
                    .add_modifier(Modifier::BOLD),
            )),
        ];
        if state.subagents.is_empty() {
            lines.push(Line::from(Span::styled(
                " none active",
                Style::default().fg(palette.frame),
            )));
        } else {
            for agent in state.subagents.values() {
                lines.push(Line::from(vec![
                    Span::styled(" ◉ ", Style::default().fg(palette.ok)),
                    Span::styled(agent.role.clone(), Style::default().fg(palette.text)),
                ]));
                lines.push(Line::from(Span::styled(
                    format!("   {}", agent.status),
                    Style::default().fg(palette.info),
                )));
                lines.push(Line::from(Span::styled(
                    format!("   {}", agent.summary),
                    Style::default().fg(palette.muted),
                )));
                lines.push(Line::from(""));
            }
        }
        lines.extend([
            Line::from(""),
            Line::from(Span::styled(
                " KEYBOARD",
                Style::default()
                    .fg(palette.muted)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                " Ctrl+D  review diff",
                Style::default().fg(palette.muted),
            )),
            Line::from(Span::styled(
                " Ctrl+U  undo edit",
                Style::default().fg(palette.muted),
            )),
            Line::from(Span::styled(
                " Ctrl+V  voice list",
                Style::default().fg(palette.muted),
            )),
            Line::from(Span::styled(
                " PgUp/Dn scroll",
                Style::default().fg(palette.muted),
            )),
        ]);
        let block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::default().fg(palette.grid))
            .style(Style::default().bg(palette.panel));
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn draw_transcript(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &mut TuiState,
        palette: Palette,
    ) {
        let mut lines = Vec::new();
        if let Some(pending) = &state.pending_approval {
            lines.extend([
                Line::from(""),
                Line::from(Span::styled(
                    "  PERMISSION REQUIRED",
                    Style::default()
                        .fg(palette.warn)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    format!("  {}", pending.reason),
                    Style::default().fg(palette.text),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  ACTION PREVIEW",
                    Style::default().fg(palette.muted),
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
                    Span::styled("  Y ", Style::default().fg(palette.ok)),
                    Span::styled("Allow once   ", Style::default().fg(palette.text)),
                    Span::styled("A ", Style::default().fg(palette.ok)),
                    Span::styled("Allow session   ", Style::default().fg(palette.text)),
                    Span::styled("N ", Style::default().fg(palette.err)),
                    Span::styled("Deny", Style::default().fg(palette.text)),
                ]),
            ]);
        } else if state.show_voices {
            lines.extend(state.voice_catalog.iter().map(|voice| {
                let active = voice.id == state.active_voice;
                let cache = if voice.cached { "LOCAL" } else { "REMOTE" };
                Line::from(vec![
                    Span::styled(
                        if active { " ◆ " } else { "   " },
                        Style::default().fg(if active { palette.accent } else { palette.grid }),
                    ),
                    Span::styled(
                        format!("{:<23}", voice.id),
                        Style::default().fg(palette.text).add_modifier(if active {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                    ),
                    Span::styled(
                        format!(" {:<12}", format!("{:?}", voice.group)),
                        Style::default().fg(palette.muted),
                    ),
                    Span::styled(
                        cache,
                        Style::default().fg(if voice.cached {
                            palette.ok
                        } else {
                            palette.frame
                        }),
                    ),
                ])
            }));
        } else if state.show_diff {
            if state.diffs.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No changes to review yet.",
                    Style::default().fg(palette.muted),
                )));
            } else {
                for (path, diff) in &state.diffs {
                    lines.push(Line::from(Span::styled(
                        format!("  {}", path),
                        Style::default()
                            .fg(palette.heading)
                            .add_modifier(Modifier::BOLD),
                    )));
                    lines.extend(diff.lines().map(|line| {
                        let color = if line.starts_with('+') {
                            palette.ok
                        } else if line.starts_with('-') {
                            palette.err
                        } else if line.starts_with("@@") {
                            palette.info
                        } else {
                            palette.text
                        };
                        Line::from(Span::styled(
                            format!("  {line}"),
                            Style::default().fg(color),
                        ))
                    }));
                    lines.push(Line::from(""));
                }
            }
        } else if state.timeline.is_empty() {
            lines.extend([
                Line::from(""),
                Line::from(Span::styled(
                    "                    ◆",
                    Style::default()
                        .fg(palette.accent)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "         A clear view of the work. A careful hand on the code.",
                    Style::default()
                        .fg(palette.heading)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "              Tell Synthcode what you want to make.",
                    Style::default().fg(palette.muted),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "          Ctrl+D review   ·   Ctrl+U undo   ·   Esc interrupt",
                    Style::default().fg(palette.frame),
                )),
            ]);
        } else {
            for item in &state.timeline {
                let (mark, color, body_color, body) = match item.kind.as_str() {
                    "user" => (
                        "YOU",
                        palette.user,
                        palette.text,
                        item.text.trim_start_matches("> "),
                    ),
                    "assistant" => ("SYN", palette.accent, palette.assistant, item.text.as_str()),
                    "tool" => ("RUN", palette.tool, palette.text, item.text.as_str()),
                    "tool_result" if item.text.starts_with("[ok]") => {
                        (" OK", palette.ok, palette.text, item.text.as_str())
                    }
                    "tool_result" => ("ERR", palette.err, palette.text, item.text.as_str()),
                    "error" => ("ERR", palette.err, palette.text, item.text.as_str()),
                    _ => ("SYS", palette.info, palette.muted, item.text.as_str()),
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
            (" PERMISSION REQUEST ", palette.warn)
        } else if state.show_voices {
            (" VOICE LIBRARY · CTRL+V ", palette.accent)
        } else if state.show_diff {
            (" CHANGE REVIEW · CTRL+D ", palette.heading)
        } else {
            (" CONVERSATION ", palette.accent)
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
            .border_style(Style::default().fg(palette.frame))
            .style(Style::default().bg(palette.panel));
        let inner = block.inner(area);
        let total_lines = wrapped_line_count(&lines, inner.width);
        let paragraph = Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(Style::default().fg(palette.text).bg(palette.panel));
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
        palette: Palette,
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
                        .fg(palette.void)
                        .bg(palette.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", state.active_tool.as_deref().unwrap_or("thinking")),
                    Style::default().fg(palette.text),
                ),
                Span::styled(
                    format!("  ·  {}", state.status_line),
                    Style::default().fg(palette.muted),
                ),
                Span::styled(
                    format!("  {:02}:{:04.1}", (elapsed / 60.0) as u64, elapsed % 60.0),
                    Style::default().fg(palette.info),
                ),
            ]))
            .style(Style::default().bg(palette.panel)),
            area,
        );
    }

    fn draw_prompt(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        palette: Palette,
    ) {
        let lines = if state.input.is_empty() {
            vec![Line::from(Span::styled(
                "  ›  Describe a task, ask a question, or type / for commands",
                Style::default().fg(palette.frame),
            ))]
        } else {
            state
                .input
                .split('\n')
                .enumerate()
                .map(|(index, line)| {
                    if index == 0 {
                        Line::from(vec![
                            Span::styled(" ›  ", Style::default().fg(palette.accent)),
                            Span::styled(line.to_string(), Style::default().fg(palette.text)),
                        ])
                    } else {
                        Line::from(format!("    {line}"))
                    }
                })
                .collect()
        };
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }).block(
                Block::default()
                    .title(" NEW TASK · ENTER SENDS · SHIFT+ENTER ADDS A LINE ")
                    .title_style(Style::default().fg(palette.accent))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(palette.accent))
                    .style(Style::default().bg(palette.panel)),
            ),
            area,
        );
    }

    fn draw_footer(
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
        state: &TuiState,
        palette: Palette,
    ) {
        let scroll_label = if state.follow_output {
            "LIVE"
        } else {
            "SCROLLBACK"
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ● ", Style::default().fg(palette.ok)),
                Span::styled(
                    format!("{}  ", state.status_line),
                    Style::default().fg(palette.muted),
                ),
                Span::styled(
                    format!("{}  ", scroll_label),
                    Style::default().fg(palette.accent),
                ),
                Span::styled(
                    "CTRL+D REVIEW  ·  CTRL+M MUTE  ·  CTRL+U UNDO  ·  ESC STOP  ·  CTRL+C QUIT",
                    Style::default().fg(palette.frame),
                ),
            ]))
            .style(Style::default().bg(palette.void)),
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
                        match key.code {
                            KeyCode::Esc => {
                                let _ = handle.cmd_tx.send(HarnessCommand::CancelTurn);
                                let _ = handle.cmd_tx.send(HarnessCommand::StopSpeech);
                                state.status_line =
                                    "cancelled turn (press Ctrl+C to quit)".to_string();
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
                            KeyCode::PageUp => {
                                state.follow_output = false;
                                state.scroll_offset = state.scroll_offset.saturating_sub(8);
                            }
                            KeyCode::PageDown => {
                                state.scroll_offset =
                                    (state.scroll_offset + 8).min(state.scroll_max);
                                state.follow_output = state.scroll_offset >= state.scroll_max;
                            }
                            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                                state.input.push('\n');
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
                                    state.follow_output = true;
                                }
                            }
                            KeyCode::Char(ch) if !ctrl => state.input.push(ch),
                            _ => {}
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
