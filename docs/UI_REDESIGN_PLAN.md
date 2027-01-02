# Synthcode UI Redesign Plan

**Status:** Planning/historical. The **visual palette, layout, and surface styling** in this
plan were superseded by the Broadsheet (TUI) and Atelier (GPUI GUI) rebuilds in
`crates/synthcode-tui/src/lib.rs` and `crates/synthcode-gui/src/{lib.rs,gpui_app.rs,editor.rs}`.
The protocol, truthfulness, safety, accessibility, and keyboard-discoverability rules below
still apply to future frontend work.

Original status: Planning only. This document proposes a later implementation; it does not
authorize a new UI change in this task.

**Scope:** Plan a coordinated refresh of Synthcode's WebUI, TUI, and native
GPUI GUI, using Lia for WebUI inspiration, OpenCode for TUI interaction
patterns, and Divefall for native GPUI structure. Preserve Synthcode's actual
features and shared `HarnessCommand` / `HarnessEvent` behavior.

**Out of scope:** Copying source or assets, changing the core agent protocol
solely for visuals, inventing telemetry, or porting Lia's/Divefall's product
workflows. Share semantic design tokens and task-state language, not one
identical layout across three different interaction models.

## Reference review

| Reference | Inspected areas | Patterns to adapt | Do not copy blindly |
|---|---|---|---|
| **Lia WebUI** (`/home/anubis/Projects/Cargo/lia/web/index.html`, `web/css/nexus.css`, `web/css/responsive.css`) | HUD composition, top status bar, three-column console, activity strip, responsive rules, reduced-motion handling | Strong information hierarchy; connection/model/session identity; a central active-work surface; explicit tool/activity state; responsive collapse | System-monitor tiles, CPU/network/GPU/disk telemetry, inbox, or any data Synthcode does not actually expose. Treat Lia's local bug audit as a warning, not a behavior specification. |
| **OpenCode TUI** ([`anomalyco/opencode`](https://github.com/anomalyco/opencode), GitHub code index at `02b2f38ce01d202bf32978b015a0a4a211bf2ca3`) | `packages/cli-rs/crates/ui/src/theme/`, `packages/cli-rs/crates/tui/src/routes/session/messages/list.rs`, `packages/cli-rs/crates/tui/tests/all/system_commands.rs`, `packages/cli-rs/crates/ui/tests/all/dialogs.rs`, `packages/tui/src/context/keymap.tsx`, `packages/tui/src/mini/footer.prompt.tsx` | Semantic theme tokens; discoverable keymap/command palette; focused session transcript and composer; bottom-follow scrolling; component/PTY-level behavior tests | OpenCode's TUI implementation/runtime. Keep Synthcode's Ratatui/Crossterm stack and shared event protocol; port interaction ideas, not a renderer rewrite. |
| **Divefall native GUI** (`/home/anubis/Projects/Cargo/divefall/src/app/mod.rs`, `src/app/livedrive.rs`, `src/text_field.rs`) | GPUI top bar, sidebar navigation/status badges, reusable buttons/dropdowns, activity log dock, explicit live/stop state machine, selection-aware text field | Layered semantic color constants; reusable controls; mode and connection status kept visible; clear tab/sidebar/main-content hierarchy; expandable activity; predictable editable fields | Social-account automation, its live-drive behavior, or any control semantics that do not map to Synthcode. Preserve Synthcode's permission modes and safe cancel/approval meanings. |

The OpenCode source reference is the indexed commit above; re-check the
repository's current TUI path and behavior when implementation begins. Lia and
Divefall are local reference checkouts and should remain read-only.

## Current Synthcode baseline to preserve

| Frontend | Existing structure | Design/interaction issue the plan must address |
|---|---|---|
| **WebUI** | Embedded `INDEX_HTML` in `crates/synthcode-webui/src/lib.rs`; workspace file rail, activity/transcript/composer, approval card, diffs/subagents inspector, voice/provider/mode controls, SSE and command API | Treat the embedded page as a real product surface, not a mock. Keep endpoints, token/origin checks, safe text rendering, live states, responsive constraints, and reduced motion. Show only real provider/model, workspace files, diffs, agents, approvals, and voice state. |
| **TUI** | `TuiState` reducer and optional Ratatui/Crossterm renderer in `crates/synthcode-tui/src/lib.rs`; adaptive transcript/inspector, approval and activity state, multiline prompt, scrollback, keyboard controls, TestBackend renderer tests | Move from individually hard-coded key checks toward a documented, searchable command model; make session/tool/diff navigation feel intentional at both narrow and wide terminal sizes. |
| **Native GUI** | `GuiWorkbenchState` plus `WorkbenchView` in `crates/synthcode-gui`; GPUI header, three-pane workbench, review/mode/undo/stop actions, voices, agents, and periodic event draining | Replace the label-backed prompt and root-level character capture with a real focused/editable composer. Make controls, empty/loading/error/approval states, and event-driven refreshes first-class rather than relying on decorative panels. |

The frontend sources already contain substantial recent styling work. The
implementation phase must inspect and preserve useful behavior in the current
checkout; it must not reset or replace unrelated work wholesale.

## Shared design and behavior contract

1. **One semantic palette, platform-native layout.** Define tokens for canvas,
   surface/elevated surface, border, primary/muted text, accent, info, success,
   warning, error, and focus. Map the tokens to Ratatui styles, Web CSS
   variables, and GPUI color constants. Avoid scattered raw color literals.
2. **Real state only.** Common status language may include ready, connecting,
   running, waiting for approval, stopped/cancelled, failed, voice listening,
   and voice speaking, but each state must come from an actual reducer or
   `HarnessEvent`. Never render fabricated load, health, latency, or progress.
3. **Same task semantics.** Sending, canceling, undoing, mode changes, voice
   selection, approval decisions, and diff review must call the existing
   protocol/API paths. Errors must remain visible and never become
   success-shaped states.
4. **Reviewable work.** Tool requests/results, approvals, changed files, and
   subagent state must remain distinguishable from user/assistant transcript
   content; large outputs need bounded previews and an intentional expand path.
5. **Keyboard and accessibility parity.** Provide visible shortcuts, keyboard
   focus, sensible focus return, labels for controls, sufficient contrast,
   reduced-motion behavior, and no interaction that depends on color alone.
6. **No frontend-specific command forks.** Build visual states from shared
   events and commands. If a necessary event is missing, file a protocol
   proposal separately rather than silently inferring state from UI text.
7. **Premium means legible and composed.** Use deliberate spacing, readable
   type, aligned surfaces, and restrained accent/motion. Avoid microtype,
   gratuitous nested cards/glows, decorative telemetry, and motion that
   competes with the work.

## Planned implementation phases

### Phase 0 — Baseline and interaction map

- Record the current branch/worktree state; inspect existing local edits rather
  than reverting or overwriting them.
- List each supported command/event and map it to its current control and
  visible state in WebUI, TUI, and GPUI.
- Capture reference screenshots/terminal fixtures and Synthcode's current
  wide/narrow/mobile/native states. Record real supported metrics and
  explicitly mark unavailable data.
- Write the state/interaction matrix for empty, ready, busy, streaming,
  tool-running, approval, diff-updated, cancel, error, disconnected, voice
  listening, and voice speaking.

**Exit:** A behavior inventory identifies working controls, missing controls,
and display-only states. No feature or state is invented to fill a visual gap.

### Phase 1 — Shared visual and interaction specification

- Define the semantic color/type/spacing/border tokens and examples for each
  frontend. Keep OpenCode's semantic-theme approach and Divefall's centralized
  GPUI palette as inspiration; do not make platform layouts identical.
- Decide focus and keyboard rules for prompt, command palette, approval
  dialogs, session/transcript navigation, and overlays.
- Define content hierarchy: workspace/session identity, active task, transcript,
  actionable tool/approval states, and reviewable changes.
- Preserve `HarnessEvent` as the source of truth for live state. Any protocol
  additions require a separate proposal and cross-frontend reducer tests.

**Exit:** The same sample event sequence has a written expected rendering for
all three frontends, including narrow/mobile cases.

### Phase 2 — WebUI workstream (Lia-inspired)

- Refine the embedded page around a clear operator deck: concise live status,
  workspace/context navigation, a dominant task transcript/composer, and a
  review inspector for diffs, approvals, and agents.
- Tie activity indicators/timers to actual turn and tool events. Use only
  Synthcode-supported data; do not reproduce Lia's host-monitoring panel.
- Collapse optional rails/inspectors cleanly on tablet/mobile; retain prompt,
  connection, approval, and task status at narrow widths.
- Preserve `/api/health`, `/api/files`, `/api/voices`, `/api/events`,
  `/api/audio/stream`, `/api/command`, auth/CSRF/origin policy, safe
  `textContent` use, and current voice/provider/mode/undo/stop actions.
- Respect `prefers-reduced-motion`; animation is state feedback, not a
  substitute for text status.

**Exit:** Browser checks at desktop, tablet, and 390px mobile widths have no
horizontal overflow; all task states render from real events; controls remain
keyboard-operable; existing API and safety tests pass.

### Phase 3 — TUI workstream (OpenCode-inspired)

- Retain Ratatui/Crossterm. Define a small command registry/keymap layer for
  actions, labels, shortcuts, and palette visibility; provide a searchable
  command palette and a shortcut/help view.
- Make the transcript the primary surface, follow new output until the user
  scrolls away, and restore bottom-follow when they return to the newest item.
- Improve tool lifecycle and diff presentation: compact running/result states,
  bounded output previews, clear error/approval treatments, and direct
  navigation to changed files.
- Give the prompt predictable cursor editing, history, multiline input,
  attachment/file completion where supported, and context-aware send hints.
- Provide deliberate narrow-terminal fallbacks: hide/defer secondary
  inspector content rather than truncating the prompt or actionable approval.

**Exit:** TestBackend and PTY cases cover palette/keymaps, empty and active
turns, approvals, tool lifecycle, diffs, prompt editing, scrollback, and widths
below/at/above the inspector breakpoint (including small terminal heights).

### Phase 4 — Native GUI workstream (Divefall-inspired)

- Keep GPUI and Synthcode's workbench. Establish reusable semantic controls
  (buttons, mode selector, status badge, tab/navigation item, text field,
  approval dialog, activity row) and a single palette module.
- Replace root-wide character capture and prompt-as-label with a true focused
  multiline input supporting cursor movement, selection, clipboard, and clear
  send/cancel affordances.
- Structure the window as a compact identity/status bar, navigable workspace
  rail, central session/review area, and optional collapsible activity/output
  dock. Keep provider/mode and dangerous actions visible without overwhelming
  the transcript.
- Make GPUI controls dispatch the existing `HarnessCommand`s and ensure event
  polling/state changes repaint the matching controls and transcript.
- Keep permission mode, pending approval, cancel, and stopped states explicit;
  adapt Divefall's state-machine discipline, not its live-automation behavior.

**Exit:** Native smoke tests cover composer focus/edit/send, keyboard shortcuts,
mode change, stop/cancel, undo, voice selection, approvals, event repaint,
empty state, and resizing without clipped primary actions.

### Phase 5 — Cross-frontend review and acceptance

- Replay the same recorded `HarnessEvent` scenarios through each state reducer
  and compare semantic outcomes, not pixel-identical layouts.
- Run WebUI browser checks and screenshots at desktop/tablet/mobile sizes;
  render TUI TestBackend/PTY fixtures at narrow/wide sizes; run the GPUI native
  smoke checklist on a supported display backend.
- Check keyboard-only flows, visible focus, contrast, reduced motion, long
  paths/tool output, Unicode, disconnected provider, and approval denial.
- Confirm each frontend still uses the shared protocol and that no API,
  permission, workspace confinement, or safe-output behavior regressed.

**Release gate:** Do not call the redesign complete until every primary action
has an observable result/error, the same core flow works in all frontends, and
reference-inspired visuals do not introduce fabricated information or unsafe
defaults.

## Subagent work split

After Phases 0-1 are accepted, assign the three isolated frontend lanes in
parallel. Each agent owns one crate and returns a tested patch with screenshots
or terminal fixtures. An integration lead owns shared protocol proposals,
cross-frontend acceptance, and merge order.

| Agent lane | Bounded deliverable | Ownership / dependency |
|---|---|---|
| **A0 — UI behavior mapper (read-only)** | Current-state/control matrix, reference notes, event-to-screen scenarios, and baseline visual fixtures; no implementation | All three frontends; first |
| **A1 — WebUI implementer** | Lia-inspired responsive workbench polish and state treatments without changing endpoint/auth contracts | `crates/synthcode-webui`; after A0 and Phase 1 |
| **A2 — TUI implementer** | OpenCode-inspired keymap/palette/composer/transcript/diff workflow while retaining Ratatui | `crates/synthcode-tui`; after A0 and Phase 1 |
| **A3 — GPUI implementer** | Divefall-inspired reusable controls, real composer, stateful status/navigation and activity dock | `crates/synthcode-gui`; after A0 and Phase 1 |
| **A4 — Visual and interaction QA** | Browser/PTY/native smoke matrix, keyboard/accessibility checklist, reducer parity scenarios; report issues, do not redesign | Starts with A0 fixtures; validates A1-A3 |
| **Integrator** | Shared tokens/spec, protocol proposals if required, review, cross-frontend regression checks, ordered merges | Owns cross-crate files; reviews each lane |

### Parallel merge rules

1. A0 and the shared state/token specification precede frontend coding.
2. A1-A3 may work concurrently only in their assigned frontend crate. No
   agent edits another frontend or the shared protocol without integrator
   approval.
3. A4 prepares tests/fixtures early but validates completed behavior against
   the agreed state matrix; it does not re-review styling by subjective taste
   alone.
4. Merge each frontend independently, then run A4's cross-frontend scenario
   matrix. Roll back only changes introduced by the failing lane; preserve
   unrelated worktree changes.

## Non-goals

- No port of Lia's system monitor, inbox, or other unsupported telemetry.
- No port of OpenCode's UI framework or Divefall's social automation/product
  model.
- No visual changes to the earlier Lia feature-parity roadmap; this document
  owns the UI-only plan.
- No implementation, cleanup, or overwrite of current UI code in this
  planning task.
