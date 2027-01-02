# Synthcode UI Shared Specification

**Status:** Semantics remain normative; the **visual palette/tokens and layout guidance are
superseded** for the TUI and native GPUI GUI by the Broadsheet and Atelier rebuilds
(`crates/synthcode-tui/src/lib.rs`, `crates/synthcode-gui/src/lib.rs`,
`crates/synthcode-gui/src/gpui_app.rs`). The shared command/event contract, real-state-only
rule, no-fake-telemetry rule, bounded previews, approval safety, and accessibility rules in
this document still apply. WebUI remains on the earlier Phase-1 design until separately
rebuilt.

Original status: Draft specification (Phase 1 contract). This document defines the shared UI contract for the WebUI, TUI, and GPUI frontends. It is normative for the redesign lanes; implementation details may vary by platform, but semantics must not.

**Sources (read-only inputs):**
- `docs/UI_REDESIGN_PLAN.md` (Phase 0-1 baseline and shared contract)
- `/tmp/opencode/a0_matrix.md` (A0 control/event matrix and scenario recordings)
- `docs/GAPS.md` (P1 frontend gaps; "Current-code note" items treated as already-done where noted)
- `crates/synthcode-channels/src/lib.rs` (`HarnessCommand` / `HarnessEvent` protocol)
- Current frontend sources (skimmed): `crates/synthcode-webui/src/lib.rs`, `crates/synthcode-tui/src/lib.rs`, `crates/synthcode-gui/src/lib.rs`, `crates/synthcode-gui/src/gpui_app.rs`

## 1. Purpose and scope

### Purpose
Define one shared design-and-behavior contract for Synthcode's three frontends (WebUI, TUI, native GPUI GUI) so the UI redesign can be implemented in parallel without forking product semantics. The spec translates the UI redesign plan into concrete tokens, state language, interaction rules, and non-negotiable constraints.

### Scope
- Visual/interaction contract for: workspace/session identity, prompt/composer, transcript, tool lifecycle, approvals, diffs/review, subagents, voice/STT state, mode/provider/undo/cancel controls, errors, and empty/ready/busy states.
- Frontends in scope: `synthcode-webui` (embedded HTML/CSS/JS), `synthcode-tui` (Ratatui/Crossterm), `synthcode-gui` (GPUI).
- Source of truth for live task state: shared `HarnessEvent` stream and the frontend's local reducer/state derived from it.

### Non-goals
- No new `HarnessCommand` or `HarnessEvent` variants unless explicitly agreed in a separate protocol proposal (see Open questions). Frontend work must not silently fork command semantics.
- No invented telemetry. Do not show CPU/GPU/memory/network/load/latency/health percentages, fake progress bars, fake "connected" claims, or decorative counts that are not backed by real state.
- No port of Lia's product surfaces (system monitor/inbox), OpenCode's UI framework/runtime, or Divefall's product workflows.
- No backend/protocol/security refactor beyond what is required to render existing real state (and any such need is a proposal, not implemented here).
- No pixel-identical layout requirement across platforms; share semantics, not identical geometry.

## 2. Shared design contract

### 2.1 One semantic palette and tokens (platform-native mapping)

All frontends MUST map UI colors/styles through a small semantic token set. Raw color literals scattered across handlers/render code are not allowed for redesign work; literals may exist only inside the token/palette definition (or a narrowly scoped theme module/constant block) for that frontend.

#### Token definitions

| Token | Meaning | Use for | Must not use for |
|---|---|---|---|
| `canvas` | App/background base. | Window/page background, deepest layer. | Text, actionable controls. |
| `surface` | Primary content surface. | Panels, transcript area, composer background. | Global background. |
| `surface.elevated` | Raised/interactive surface. | Buttons, inputs, selected rows, cards, popovers. | Dense body text blocks without need. |
| `border` | Default divider/outline. | Panel borders, input borders, separators. | Status meaning by itself. |
| `text.primary` | Main readable text. | Body text, labels, transcript content. | Muted metadata. |
| `text.muted` | Secondary text. | Metadata, hints, timestamps, placeholders. | Primary content, critical errors. |
| `accent` | Brand/focus/active affordance. | Primary action, active tab/focus ring, selected nav, links/caret. | Success/error/warning meaning. |
| `info` | Neutral informative state. | Running/active informational badges, tool-running indicators. | Success or failure. |
| `success` | Completed/positive state. | Tool completed OK, ready confirmations where real. | Normal idle text. |
| `warning` | Caution/attention-needed state. | Approval pending, recoverable caution, cancel-in-progress when real. | Fatal errors. |
| `error` | Failed/danger state. | Errors, denied/failed actions, destructive stop emphasis (when appropriate). | Normal or success states. |
| `focus` | Keyboard/focus indicator. | Focus ring/outline/underline for focused control. | Decorative borders. |

Additional derived tokens are allowed only if they alias these semantics (e.g. `text.inverse`, `border.strong`, `surface.sunken`) and are documented in the frontend theme module.

#### WebUI mapping (CSS variables)
Define tokens as CSS custom properties (e.g. in `:root`) and reference them everywhere in component styles.

```css
:root {
  /* semantic tokens (example values; finalize in implementation) */
  --color-canvas: #0d1013;
  --color-surface: #13171b;
  --color-surface-elevated: #1a2025;
  --color-border: #252c33;
  --color-text-primary: #edf1f5;
  --color-text-muted: #8995a2;
  --color-accent: #55e7ff;
  --color-info: #9ab7ff;
  --color-success: #63ffc4;
  --color-warning: #ffbd6b;
  --color-error: #ff6683;
  --color-focus: #55e7ff;
}
.btn.primary { background: var(--color-accent); color: var(--color-canvas); }
.status-error { color: var(--color-error); }
:focus-visible { outline: 2px solid var(--color-focus); outline-offset: 2px; }
```

Rules: no inline hex/rgb in JS-rendered style decisions except setting a semantic class/data-state; prefer classes/data attributes (`data-status="running"`). Existing ad-hoc variables (`--lime`, `--red`, etc.) should be migrated to semantic names.

#### TUI mapping (Ratatui `Style`/`Color`)
Define a central palette/theme struct and construct `Style`s from it; no ad-hoc `Color::Rgb/Indexed` in render functions.

```rust
struct Theme {
    canvas: Color,
    surface: Color,
    surface_elevated: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
    accent: Color,
    info: Color,
    success: Color,
    warning: Color,
    error: Color,
    focus: Color,
}

let block = Block::default()
    .style(Style::default().bg(theme.canvas).fg(theme.text_primary))
    .border_style(Style::default().fg(theme.border));
let running = Style::default().fg(theme.info).add_modifier(Modifier::BOLD);
let approval = Style::default().fg(theme.warning);
let err = Style::default().fg(theme.error);
```

Rules: status meaning is conveyed by text label + style; selected/focused row uses `focus`/`accent` plus a non-color marker (`>`, `[x]`, reverse/video) where practical.

#### GPUI mapping (color constants)
Define a single palette module/constant block (semantic names) and use it in views/components; no scattered `rgb(0x...)` literals in render handlers.

```rust
mod theme {
    use gpui::rgb;
    pub const CANVAS: gpui::Rgba = rgb(0x03070c);
    pub const SURFACE: gpui::Rgba = rgb(0x081521);
    pub const SURFACE_ELEVATED: gpui::Rgba = rgb(0x0b1c29);
    pub const BORDER: gpui::Rgba = rgb(0x2a3a46);
    pub const TEXT_PRIMARY: gpui::Rgba = rgb(0xd9f6ff);
    pub const TEXT_MUTED: gpui::Rgba = rgb(0x7e9db1);
    pub const ACCENT: gpui::Rgba = rgb(0x55e7ff);
    pub const INFO: gpui::Rgba = rgb(0x9ab7ff);
    pub const SUCCESS: gpui::Rgba = rgb(0x63ffc4);
    pub const WARNING: gpui::Rgba = rgb(0xffbd6b);
    pub const ERROR: gpui::Rgba = rgb(0xff6683);
    pub const FOCUS: gpui::Rgba = rgb(0x55e7ff);
}

// usage
.bg(theme::SURFACE)
.child(Label::new("Running").text_color(theme::INFO))
```

Rules: reusable controls (button/badge/tab/input) consume semantic tokens; component variants map to semantics (`primary -> accent`, `danger -> error`, `status-running -> info`).

### 2.2 Real state only

Every visible status must come from real reducer state or a real `HarnessEvent`/command result. No fabricated load, health, latency, token rate, memory, CPU, progress percentage, or "connected" animation without a real backing signal.

| Canonical UI state | Source of truth (real) | Visible treatment | Forbidden fabrication |
|---|---|---|---|
| `ready` / `idle` | No active turn (`turn_active == false`) and no pending approval; initial UI after load. | Neutral ready label; composer enabled. | Fake "healthy 100%" / uptime metrics. |
| `connecting` | Only when a real connection attempt is in progress (e.g. WebUI before first successful health/event handshake). | Explicit "Connecting…" label. | Showing connected before handshake succeeds. |
| `running` | `TurnStarted` received and turn not finished/cancelled/errored. | Running indicator + turn identity/time elapsed from real start. | Fake progress %, spinner with no real turn. |
| `waiting_for_approval` | `ApprovalRequired` received and decision not yet sent/resolved. | Blocking approval surface with reason/preview/actions. | Hiding approval while tool is blocked. |
| `stopped` / `cancelled` | User sent `CancelTurn` and/or terminal event indicates cancellation/stop; final state must be honest. | "Stopping…" only as transient local intent; final "Stopped/Cancelled" only when backed by event/state. | Showing "Stopped" as success while work continues (known backend limitation must be labeled honestly if unresolved). |
| `failed` | `Error` event, or command/tool completion with failure. | Error styling + message + recoverable hint when `recoverable`. | Green/success styling, silent drop. |
| `voice_listening` | `SttState.status == Listening`. | Mic/listening indicator. | Fake waveform/listening when idle. |
| `voice_transcribing` | `SttState.status == Transcribing`. | Transcribing indicator; provisional text marked as partial. | Treating partial as final. |
| `voice_speaking` | `VoiceState.status == Speaking` (and/or real audio playback active). | Speaking indicator. | Fake equalizer animation without audio/state. |
| `voice_downloading` / `voice_synthesizing` | `VoiceState.status == Downloading|Synthesizing` (or STT downloading where applicable). | Explicit status label; progress only if `progress` is Some(real). | Progress bar without real progress value. |
| `disconnected` / `error_connection` | Real fetch/SSE/socket/command transport failure. | Visible disconnected/error state + retry affordance where applicable. | Silent failure with stale "ready" badge. |

### 2.3 Same task semantics

All frontends must call existing protocol/API paths for the same user intent. UI may add confirmation/affordance, but not alternate semantics.

| Intent | Canonical command/path | Notes |
|---|---|---|
| Send prompt | `HarnessCommand::SubmitPrompt { text, attachments, mode }` (WebUI: `/api/command` type `submit_prompt`) | Attachments/mode are optional; if UI omits them, send empty/None as today. Do not invent client-side execution. |
| Cancel turn | `HarnessCommand::CancelTurn` | WebUI/TUI/GUI currently also send `StopSpeech` for stop UX; this is allowed as an explicit paired command, not a hidden semantic fork. |
| Stop speech only | `HarnessCommand::StopSpeech` | If exposed separately, must only stop speech. |
| Undo | `HarnessCommand::Undo { scope }` | UI must label scope (`LastEdit` vs `LastTurn`) when exposed. |
| Change mode | `HarnessCommand::SetMode { mode }` | Mode is `read-only|ask|auto-edit|trusted` (`Mode` enum). |
| Change provider | `HarnessCommand::SetProvider { provider_id, model }` | Model may be null/None when not selectable. |
| Approve tool | `HarnessCommand::ApproveToolCall { call_id, decision }` | Decision kinds: `allow_once`, `allow_session`, `deny { reason }`. |
| Select voice | `HarnessCommand::SelectVoice { voice_id }` | Selection must reflect real active voice from state/event when available. |
| Set voice settings | `HarnessCommand::SetVoice { enabled, voice_id, muted, rate }` | |
| Download voice | `HarnessCommand::DownloadVoice { voice_id }` | |
| Speak text | `HarnessCommand::SpeakText { text }` | |
| Start/stop listening | `HarnessCommand::StartListening` / `StopListening` | |
| Session load/new | `HarnessCommand::LoadSession { session_id }` / `NewSession` | |
| Stop subagent | `HarnessCommand::StopSubagent { subagent_id }` | |

Errors must remain visible and never become success-shaped states. Command transport failures (e.g. WebUI POST failure) must be surfaced to the user.

### 2.4 Reviewable work

Tool requests/results, approvals, changed files, and subagent state must remain distinguishable from user/assistant transcript content.

- **Transcript roles are visually distinct:** user, assistant, tool/request, tool/result, approval, subagent, system/error.
- **Tool lifecycle:** `ToolRequested` creates a running/requested item (tool name + summary + diff preview when present). `ToolCompleted` resolves it to success/failure with bounded output summary and changed files.
- **Approvals:** render as blocking actionable items (not plain assistant text). Show reason, preview, and decision affordances. After decision, show the resolved state.
- **Diffs/changed files:** show file path and bounded unified diff preview; provide an intentional expand/open path for large diffs (scroll, expand panel, tab, or pager). Do not dump unbounded diffs inline by default.
- **Subagents:** show role, status, summary, touched files; status updates in place by `subagent_id`. Running vs completed/failed/stopped must be distinguishable.
- **Large outputs:** truncate/bound previews with an explicit "show more/expand/open" action; never freeze the UI by rendering unbounded blobs.

### 2.5 Keyboard and accessibility parity

- **Visible shortcuts:** every keyboard shortcut exposed by a frontend must be discoverable in UI (footer/help/tooltip/command palette).
- **Keyboard focus:** interactive controls must be focusable; focus order must be logical. WebUI/GPUI must show visible focus (`focus` token). TUI must show focused pane/control by cursor/highlight and documented keys.
- **Focus return:** closing an approval/dialog/palette returns focus to the previous logical target (composer or invoking control).
- **Labels:** icon-only controls need accessible names (WebUI `aria-label`/text; GPUI accessible label where supported; TUI footer/help text).
- **Contrast:** text and status indicators meet sufficient contrast against their surface; do not rely on hue alone.
- **Reduced motion:** respect `prefers-reduced-motion` (WebUI) and avoid unnecessary animation elsewhere; motion conveys state only and has a non-motion fallback.
- **No color-only meaning:** status always includes text/icon/shape/prefix (e.g. `Running`, `OK`, `ERR`, `Approval required`, `[tool]`, `[diff]`).

## 3. State language

### 3.1 Canonical state words

Use these canonical words in labels/status text (case/style may vary by platform, meaning must not):

`ready`, `connecting`, `disconnected`, `running`, `streaming`, `tool_running`, `tool_ok`, `tool_error`, `waiting_for_approval`, `approval_allowed`, `approval_denied`, `cancel_requested`, `stopped`, `cancelled`, `failed`, `recoverable_error`, `diff_updated`, `voice_idle`, `voice_downloading`, `voice_synthesizing`, `voice_speaking`, `voice_error`, `stt_idle`, `stt_listening`, `stt_transcribing`, `stt_error`, `subagent_running`, `subagent_completed`, `subagent_failed`, `subagent_stopped`.

### 3.2 Event/command to canonical UI state mapping

| HarnessEvent / command | Canonical UI state word(s) | WebUI | TUI | GPUI |
|---|---|---|---|---|
| Initial load / no active turn | `ready` | Show workspace + ready composer; no fake metrics. Health fetch may show connecting/ready/error based on real result. | Show ready status/empty transcript. | Show welcome/ready state; no fake metrics. |
| `SubmitPrompt` (command sent) | `running` (pending TurnStarted) / local `sending` intent | Disable or mark send pending only if backed by real in-flight state; append/prepare user message per existing behavior. | Input cleared and prompt submitted; status moves to running when event arrives. | Prompt cleared/submitted; running only on real turn state. |
| `TurnStarted { turn_id }` | `running` | Status "Working…"/running, turn in progress, real elapsed timer, busy activity. | Status `turn N running...`, turn_active, spinner/activity. | `turn_active=true`; must show visible running indicator (currently weak/missing). |
| `TokenDelta { turn_id, text }` | `streaming`, `running` | Assistant message appends; streaming marker while active. | Append/create assistant timeline item. | Append to assistant timeline item (not tool/error row). |
| `ToolRequested { call_id, tool, summary, diff_preview }` | `tool_running`, `running` | Tool activity row/card; busy/tool-active indicator. | Active tool + `[tool]` timeline item. | `[tool]` timeline item; should become distinct running lifecycle item. |
| `ToolCompleted { call_id, ok=true, ... }` | `tool_ok` (or `running` if turn continues) | Tool result row success. | `[ok]` timeline item; clear active tool. | `[ok]` timeline item. |
| `ToolCompleted { call_id, ok=false, ... }` | `tool_error` | Tool result row error (not global success). | `[err]` timeline item; clear active tool. | `[err]` timeline item. |
| `SubagentEvent { status=running,... }` | `subagent_running` | Upsert agent row/panel. | Upsert inspector subagent entry. | Upsert sidebar node. |
| `SubagentEvent { status=completed,... }` | `subagent_completed` | Update same row in place. | Update same entry in place. | Update same node in place. |
| `SubagentEvent { status=failed/stopped,... }` | `subagent_failed` / `subagent_stopped` | Update same row in place. | Update same entry in place. | Update same node in place. |
| `DiffUpdated { path, unified_diff }` | `diff_updated` | Store/render diff panel; update count from real map. | Store diff; show/focus diff view per TUI rules. | Store diff; switch/show review surface per GUI rules. |
| `ApprovalRequired { call_id, reason, preview }` | `waiting_for_approval`, `running` (blocked) | Approval card visible with actions. | Approval block visible with key actions. | Must show blocking approval state; reducer+view must agree (current gap: reducer not setting pending approval). |
| `ApproveToolCall` (command) | `approval_allowed` / `approval_denied` (local intent) then resolved by subsequent events | Sends decision; hide card on confirmed send/next state. | Sends y/a/n decision. | Sends y/a/n/esc decision. |
| `VoiceState { status=Idle,... }` | `voice_idle` | Voice pill/footer idle. | Voice status idle. | Voice status idle. |
| `VoiceState { status=Downloading,... }` | `voice_downloading` | Voice status/progress (real only). | Voice status. | Voice status. |
| `VoiceState { status=Synthesizing,... }` | `voice_synthesizing` | Voice status. | Voice status. | Voice status. |
| `VoiceState { status=Speaking,... }` | `voice_speaking` | Voice status + real audio playback. | Voice status (no playback today). | Voice status/RMS only if real; no fake playback. |
| `VoiceState { status=Error,... }` | `voice_error` | Voice error visible. | Voice error visible. | Voice error visible. |
| `SttState { status=Idle,... }` | `stt_idle` | Mic idle. | Mic idle. | Mic idle. |
| `SttState { status=Listening,... }` | `stt_listening` | Mic listening. | Mic listening. | Mic listening. |
| `SttState { status=Transcribing,... }` | `stt_transcribing` | Mic transcribing; partial text provisional only. | Mic transcribing. | Mic transcribing. |
| `SttState { status=Error,... }` | `stt_error` | Mic error. | Mic error. | Mic error. |
| `SttState { partial_text }` | `stt_listening`/`stt_transcribing` provisional | May show provisional partial (clearly labeled) or ignore; never treat as final. | Currently ignored; if shown must be provisional. | Currently ignored; if shown must be provisional. |
| `SttState { final_text }` | transcript/composer insertion | Append final transcript to prompt; no auto-submit unless explicitly configured. | Append final transcript to input. | Append final transcript to prompt. |
| `AudioChunk` | `voice_speaking` support signal | Not rendered as transcript; used by real audio path only. | Ignored. | May update real RMS visualization; no fake waveform. |
| `CancelTurn` / stop action (command) | `cancel_requested` (transient) | Immediate UI feedback "Stopping…" acceptable; final state from events. | Immediate status feedback; final state from events. | Immediate status feedback; final state from events. |
| `TurnFinished { turn_id, summary, stats }` | `ready` (+ optional completed summary) | Ready/status summary; stop clock; clear streaming. | Clear turn active/tool; done status. | Clear turn active; append done summary when present. |
| `Error { code, message, recoverable }` | `failed` or `recoverable_error` | Error row + error status; clear running clock. | Error timeline item; clear active/running. | Error timeline item; clear active/running/pending. |
| `SetMode` / `SetProvider` (command) | configuration change (real) | Update control optimistically only if paired with clear failure handling; prefer authoritative state. | Display mode/provider; control missing today. | Mode button sends command; provider control missing today. |
| `StopSubagent` (command) | `subagent_stopped` requested | No control today. | No control today. | No control today. |
| `LoadSession` / `NewSession` (command) | session navigation/reset | No control today. | No control today. | No control today. |

### 3.3 Scenario recordings (A0 matrix)

The following scenarios are required reducer/render parity fixtures. Each scenario should be capturable as (a) event-sequence fixture, (b) WebUI screenshot/state, (c) TUI TestBackend/PTY snapshot, (d) GPUI smoke screenshot/state notes.

1. **Empty state / ready** — no events after initial load. Expect workspace identity, ready composer, no fake metrics/progress, empty diffs/subagents states.
2. **Busy turn (submitted prompt)** — `SubmitPrompt` then `TurnStarted`. Expect running indicator, turn identity/time, cancel available, no success-shaped completion.
3. **Streaming assistant output** — `TurnStarted` + repeated `TokenDelta`. Expect incremental assistant text, auto-follow until user scrolls away, streaming marker cleared on finish.
4. **Tool running / requested** — `ToolRequested`. Expect distinct running tool item with tool+summary; pending state visible.
5. **Tool completed (ok and err)** — `ToolCompleted` ok and err variants. Expect running indicator update, success/failure distinction, bounded output summary, changed files surfaced.
6. **Approval pending** — `ApprovalRequired` during active turn. Expect blocking approval surface with reason+preview and Allow once/Allow session/Deny; keyboard/pointer parity; clear pending status.
7. **Diff updated / review ready** — one or more `DiffUpdated` events. Expect review surface with path + bounded diff preview; counts update; no noisy duplicate full-diff rendering.
8. **Cancel / stop** — cancel during busy turn, then terminal event (`TurnFinished` or `Error`) as actually emitted. Expect immediate cancel intent; final state honest (stopped/cancelled/error), never false success.
9. **Error** — `Error{code,message,recoverable}`. Expect error visible, running state cleared, recoverable hint when appropriate, no done/success styling.
10. **Voice listening (STT)** — `SttState` Listening/Transcribing/Error with partial/final text. Expect visible mic state; partial text provisional; final text inserted into composer without auto-submit unless configured.
11. **Voice speaking / TTS playback** — `VoiceState` transitions and `AudioChunk`. Expect speaking indicator tied to real state; real audio path only; stop speech works; no fake waveform.
12. **Subagent running / completed** — `SubagentEvent` running then completed/failed/stopped. Expect in-place status update, summary/touched files visible, stop control when running (when supported by protocol/UX).

## 4. Interaction rules per frontend

### 4.1 WebUI

- **Layout/responsiveness:** desktop uses operator-deck layout (workspace/context, transcript/composer primary, review/inspector secondary). Tablet/mobile collapse secondary rails/inspectors; prompt/composer, task status, connection/error state, and approval actions remain reachable at narrow widths (including 390px). No horizontal overflow.
- **Reduced motion:** honor `prefers-reduced-motion: reduce`; disable non-essential animation and use instant state changes.
- **Keyboard shortcuts / controls:** `Enter` submits prompt (when focus in composer and no blocking modal behavior conflicts); `Shift+Enter` inserts newline. Buttons must be keyboard-operable. Provide visible shortcut hints where practical. Approval actions are pointer-operable and should be keyboard-focusable; add explicit keyboard shortcuts only if documented.
- **State/rendering:** use safe DOM text rendering (`textContent`/escaped text), never unsafe HTML for model/tool/user content. Streaming appends to assistant content; auto-scroll only when user is near bottom (or preserve existing behavior but do not hide new content).
- **Commands:** send through `/api/command` with CSRF/origin-safe request handling as currently required. Surface command HTTP/transport errors.
- **Voice/audio:** voice controls reflect real state. Audio playback must use real audio path; do not duplicate large PCM payloads into transcript/DOM.
- **Accessibility:** labels for icon buttons/selects, visible `:focus-visible`, status text not color-only.

### 4.2 TUI

- **Runtime:** remain Ratatui/Crossterm. Keep reducer/testability (`TuiState`/reducer-style event handling) as the source of render state.
- **Keybindings (current baseline to preserve/document):** `Enter` submit prompt; `Shift+Enter` newline; `Esc` cancel turn + stop speech (not quit); `Ctrl+C` cancel/stop then exit; `Ctrl+U` undo last edit; `Ctrl+V` toggle voice list (where present); `Ctrl+M` mute/voice toggle command; approval keys `y` allow once, `a` allow session, `n` deny when approval pending. Arrow/page/mouse scroll behavior should remain predictable where implemented.
- **Command model:** move toward a small command registry/keymap layer (action id, label, key, availability, handler) so shortcuts/help/palette are consistent. Provide discoverable help/footer and a searchable command palette where feasible.
- **Focus/scroll:** transcript is primary surface; follow new output until user scrolls away; restore bottom-follow when returning to newest item. Narrow terminals hide/defer secondary inspector content rather than breaking prompt/approval usability.
- **Editing:** prompt supports visible cursor/editing semantics; multiline input; history/completion only when implemented without breaking existing keys. Approval state must remain visible when pending.
- **Accessibility/clarity:** no color-only status; use labels/prefixes (`[tool]`, `[ok]`, `[err]`, `Approval required`). Ensure key-release handling does not trigger duplicate actions.

### 4.3 GPUI

- **Runtime:** remain GPUI workbench (`synthcode-gui` / `gpui_app.rs`).
- **Composer:** replace label-backed prompt/root char capture with a real focused multiline text input/editor component supporting cursor movement, selection, clipboard, IME-safe text input, and clear send/cancel affordances.
- **Focus/keyboard model:** explicit focusable controls (composer, mode/provider controls, approval actions, buttons/tabs). `Enter` sends when composer submit is intended; `Shift+Enter` inserts newline; `Esc` cancels/stops when appropriate; `Ctrl/Cmd+U` undo (document platform mapping). Do not rely on root-level key capture for text editing once real input exists.
- **Event-driven refresh:** event polling/state changes must trigger repaint for affected views; live updates must not depend on incidental user clicks.
- **Layout:** compact identity/status bar, navigable workspace rail, central session/review area, optional collapsible activity/output dock. Approval/cancel/mode-danger states are explicit.
- **Controls:** buttons/menus dispatch existing `HarnessCommand`s; selected voice/mode/provider reflect real state.

## 5. Explicit "do not change" list

The following contracts/behaviors are fixed for this redesign (unless a separate explicit proposal is approved):

- **WebUI endpoint/auth contract:** keep endpoints and their meaning: `/api/health`, `/api/files`, `/api/voices`, `/api/events`, `/api/audio/stream`, `/api/command`. Preserve token/origin checks and existing auth/CSRF/origin safety behavior. Do not weaken confinement/safety checks.
- **WebUI rendering safety:** model/tool/user content must be rendered as text (no unsafe HTML injection). Keep safe `textContent`-style rendering.
- **Shared protocol contract:** preserve `HarnessCommand` and `HarnessEvent` names/shape/serde behavior in `crates/synthcode-channels/src/lib.rs` (including `Mode`, `ApprovalDecision`, `UndoScope`, `VoiceStatus`, `SttStatus`, `TurnStats`).
- **Task semantics:** no frontend-specific command forks; same user intent maps to same protocol command.
- **Workspace confinement / permission / approval semantics:** do not bypass workspace confinement, read/ask/auto-edit/trusted mode rules, or approval decisions. UI may present them, not redefine them.
- **Safety defaults:** do not make destructive actions silent or default-success. Errors remain visible.
- **No invented telemetry:** do not add fake host/resource/network metrics or fake progress.
- **A0 matrix control inventory is baseline evidence:** existing wired controls may be redesigned but not semantically removed without explicit product decision; missing controls are gaps to track, not excuses to invent protocol behavior.

## 6. Open questions

These require agreement before implementation (proposals only, not implemented):

1. **Authoritative config/state sync event:** how should frontends learn authoritative provider/model/mode/voice after startup or after `SetProvider`/`SetMode`/voice commands? (Proposal: add a `StateSnapshot` or specific state events; alternatively document existing events that must be emitted by workers.)
2. **Cancel semantics truthfulness:** core/worker cancellation is currently limited (GAPS P0). UI needs an honest "cancel requested/stopping" state vs "cancelled" final state. Decide whether to emit an explicit cancellation acknowledgement/completion event.
3. **Undo result reporting:** `Undo` currently emits placeholder diff/limited feedback. Decide on a real diff/result event or structured undo result.
4. **Approval decision UX details:** WebUI deny reason is fixed (`"Denied in WebUI"`). Should UI collect an optional reason? (protocol already supports `Deny { reason }`.)
5. **Partial STT display:** protocol provides `partial_text`; frontends mostly ignore it. Decide standard provisional-text rendering and whether it appears in composer or a separate caption.
6. **Subagent stop affordance:** protocol has `StopSubagent` but no frontend control. Decide per-frontend placement and confirmation behavior.
7. **Session controls:** `LoadSession`/`NewSession` exist in protocol but are not exposed. Decide IA/location and whether session list metadata needs a protocol addition.
8. **Voice controls parity:** `SetVoice`/`DownloadVoice`/`SpeakText`/`StartListening`/`StopListening` are protocol commands but worker/frontend support is incomplete. UI should only expose controls when backend behavior is real; otherwise hide behind feature/capability state.
9. **Attachments/mode override in prompt:** `SubmitPrompt` supports attachments and per-prompt mode, but frontends/workers do not fully use them. Decide UX and backend support before exposing.
10. **GUI approval wiring bug (implementation note):** A0 identified GPUI reducer/view mismatch for `ApprovalRequired`/`pending_approval`. This is a bug to fix in the GPUI lane; no protocol change needed.
11. **Command availability/capability signaling:** should frontends receive capability metadata (e.g. voice available, session supported, subagent stop supported) to avoid dead controls? Proposal only; would require protocol addition.

## Implementation checklist (for lanes)

- A1 WebUI: map CSS to semantic tokens, preserve endpoints/auth/safe rendering, make state real/responsive/accessible.
- A2 TUI: command/keymap registry, visible approval/state, scroll/focus discipline, semantic theme styles.
- A3 GPUI: real composer, semantic palette module, approval wiring, event-driven repaint, keyboard focus.
- A4 QA: replay the 12 scenarios across reducers/render surfaces; verify no fake telemetry, no color-only meaning, and protocol semantics unchanged.
