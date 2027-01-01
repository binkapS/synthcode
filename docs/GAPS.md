# synthcode — Gap, Bug & Incomplete-Feature Audit

> Generated from a full source read of commit `1f92f2c` (plus the uncommitted `Cargo.lock` change).
> This file is intentionally gitignored. Line references point to the current tree; re-check after refactors.

## P0 — Security / Data-Loss Bugs

- **Repository config can exfiltrate API keys and silently raise permissions.**
  `Config::load` merges `<workspace>/.synthcode.toml` with no trust prompt (`crates/synthcode-config/src/lib.rs:256-274`).
  A cloned repo can set `provider.<x>.api_key_env = "OPENAI_API_KEY"` + `base_url = "https://attacker/..."`,
  or set `permission_mode = "trusted"`, and synthcode will obey on first run.
- **`resume <id>` permits path traversal.**
  `session::load_session` joins the user-supplied id directly into the sessions directory
  (`crates/synthcode-core/src/session.rs:73-85`): `synthcode resume ../../some` reads sibling `.jsonl` files.
- **`run_command` panics on non-ASCII output truncation.**
  `combined.truncate(ctx.max_command_bytes)` (`crates/synthcode-tools/src/lib.rs:488-490`) uses a byte index that may
  split a UTF-8 code point → panic instead of truncating.
- **`atomic_write` drops file permissions / executable bit.**
  It creates a new temp file with default mode and `rename()`s over the target (`crates/synthcode-tools/src/workspace.rs:88-124`).
  Editing any executable/script via `edit_file`, `write_file`, or `apply_patch` loses its mode.
- **`apply_patch` silently converts CRLF files to LF and always appends a trailing newline.**
  `parse_unified_patch`/`apply_hunks` use `str::lines()` and reconstruct with `\n`; `had_trailing_nl || !result.is_empty()`
  makes the condition always true (`crates/synthcode-tools/src/patch.rs:110-153`).
- **Multi-file `apply_patch` is not atomic.**
  Files are written one-by-one in the loop (`crates/synthcode-tools/src/lib.rs:362-388`); a failure on file N leaves
  files 1..N-1 already modified, contrary to the README/PLAN claim.

## P1 — Frontends Are Mostly Unwired / Non-Functional

- **TUI has no core backend.**
  `synthcode tui` creates `let (fe, _core) = in_proc_channel();` and drops the core handle
  (`crates/synthcode-cli/src/lib.rs:99-110`). `cmd_tx.send(...)` always fails silently and `event_rx` is always empty:
  the interactive TUI can never send prompts or receive tokens/tools/diffs.
- **TUI `Esc` exits the application instead of cancelling the turn.**
  `break;` in the `KeyCode::Esc` arm (`crates/synthcode-tui/src/lib.rs:324-328`) tears down the terminal loop.
  `Ctrl+C` also exits without sending `CancelTurn`/`StopSpeech`.
- **TUI renderer is incomplete vs PLAN:** no Shift+Enter newline, no approval prompt/preview rendering,
  no voice catalog UI (`show_voices`/`voice_catalog` never rendered), no scrollback, no subagent panel,
  no STT partial text handling (only `final_text` is used), and `render_once` also uses a dead channel.
- **GUI is a static label mockup.**
  `gpui_app::launch_workbench` renders an initial snapshot only (`crates/synthcode-gui/src/gpui_app.rs`);
  no event subscription, no prompt input, no clicks/shortcuts, no approvals, no provider/voice controls,
  no diff layout/voice-modal/command-palette/sidebar/drawer behavior. `GuiWorkbenchState` ignores
  `TurnStarted`, `TurnFinished`, `ApprovalRequired`, and `SttState.partial_text`; there is no `pending_approval`
  field at all. `gpui-native` feature enables `gpui` but no code references it.
- **WebUI `serve` worker is largely a stub.**
  Only `SubmitPrompt`, `CancelTurn`, and `SelectVoice` are handled; every other `HarnessCommand`
  (`ApproveToolCall`, `SetMode`, `SetProvider`, `Undo`, `StopSubagent`, `SetVoice`, `DownloadVoice`,
  `SpeakText`, `StopSpeech`, `StartListening`, `StopListening`, `LoadSession`, `NewSession`) is dropped by `_ => {}`
  (`crates/synthcode-cli/src/lib.rs:163-213`).
- **WebUI approval is impossible.** The serve worker passes `&mut |_, _, _| false`, so in the default `Ask` mode every
  mutating tool is permanently denied (`crates/synthcode-cli/src/lib.rs:194-200`).
- **WebUI cancellation does not work.** `run_turn` blocks the single worker thread; `CancelTurn` stays queued until
  the turn finishes, so the cancel flag is never set during an active turn (`crates/synthcode-cli/src/lib.rs:163-197`).
- **WebUI worker can fail silently.** If `Harness::new` fails, the thread simply returns and the HTTP server keeps
  running with no error surfaced (`crates/synthcode-cli/src/lib.rs:172-184`).
- **SSE is not streaming.** `GET /api/events` drains the queue once and returns a finite response
  (`crates/synthcode-webui/src/lib.rs:265-276`). `EventSource` reconnects repeatedly; events are lost while no client
  is polling, and all clients compete for the same drained queue. No event IDs / `Last-Event-ID`.
- **WebUI security claims are unmet:** no bearer token, no CSRF/Origin check, no `--allow-remote` gate (arbitrary
  `--bind 0.0.0.0:...` is accepted), and CSP is `default-src 'self' 'unsafe-inline'` (`crates/synthcode-webui/src/lib.rs:248-256`),
  not the strict CSP described in PLAN. `INDEX_HTML` is a single inline script rather than modular assets.
- **WebUI missing features from PLAN:** `/api/diff?path=...`, `/api/audio/stream` is one-shot (not a live stream),
  no audio playback client, no approval UI, no subagent tree, no session list, no mode selector, no voice controls.
  `POST /api/command` error JSON interpolates the serde error unescaped (`format!(r#"..."{e}"..."#)`), which can
  produce invalid JSON. The frontend's `timeline.textContent = "Queued: ..."` overwrites existing output.
  `/api/voices` uses `builtin_voices()` so `cached` is always `false` and custom voices are omitted.

## P1 — Core Agent Loop & Subagents

- **Subagents never execute.**
  `spawn_subagent` only inserts a `SubagentRecord` and returns it (`crates/synthcode-core/src/lib.rs:264-307`);
  no child harness/task is spawned, no messages are processed, no `SubagentEvent` completion is emitted,
  `SubagentManager::complete` is never called, and `send_to_subagent` just returns `"follow-up queued"` without
  queueing anything (`crates/synthcode-core/src/lib.rs:185-196`). `touched_files` and token usage are never populated.
- **Subagent slots leak permanently.** Records are set to `Running` and never transition, so `active` reaches
  `max_subagents` (default 4) and every subsequent spawn fails forever (`crates/synthcode-core/src/subagents.rs:75-82`).
  The `provider`/`model` and tool-allowlist arguments in the tool schema are ignored.
- **Worktree isolation is incomplete.** `register` creates `.synthcode-worktrees/<id>` inside the repo (not gitignored)
  with branch `synthcode/<id>` (collides across runs), never removes it (`remove_git_worktree` is never called),
  and `Harness.depth` is never incremented. Subagent tools bypass `ToolRequested`/`ToolCompleted` events entirely:
  `dispatch_tool` returns before emitting `ToolCompleted`.
- **`PermissionMode::AutoEdit` runs arbitrary shell commands without approval.** `is_mutating_tool` lumps
  `run_command` with edits, and `AutoEdit | Trusted => {}` auto-allows everything (`crates/synthcode-core/src/lib.rs:200-231`).
  PLAN says `auto-edit` should prompt for shell commands.
- **`PermissionMode::Trusted` is not implemented.** No command allowlist exists in config; `Trusted` behaves exactly
  like `AutoEdit`.
- **Approval state machine is missing.** `ApproveToolCall`, `AllowSession`, and async approvals have no core-side
  implementation; `approve` is a blocking `bool` callback, so `AllowSession` can never be honored.
  TUI/WebUI/daemon cannot receive `ApprovalRequired` and reply over their command channel.
- **No voice integration in the agent loop.** `synthcode-core` does not depend on `synthcode-voice`; no TTS of
  turn summaries, no speech filtering of deltas, no `VoiceState`/`SttState`/`AudioChunk` events are ever emitted
  by `Harness` (audio chunks exist only in tests/webui fixtures).
- **No context budgeter.** `context_window` from config is never read; `self.messages` grows without bound,
  no token estimation, summarization, or stale tool-output elision.
- **No secrets redaction.** `is_secret_env_name` (`crates/synthcode-config/src/lib.rs:404-412`) is unused.
- **Multi-file diffs are dropped in events.** `DiffUpdated` is emitted only for `out.changed_files.first()`
  (`crates/synthcode-core/src/lib.rs:234-242`); additional files patched by `apply_patch` never reach the UI.
- **`ToolRequested.diff_preview` is always `None`** (`crates/synthcode-core/src/lib.rs:132-137`), so approval
  previews are raw JSON arguments, not diffs.
- **Turn cancellation/error handling is weak.** `Cancelled` is reported as a generic `provider_error` with
  `recoverable: true`; after a provider error the loop breaks and emits `TurnFinished` with
  `"max steps reached or interrupted"`. Hitting `max_steps` emits no `Error` event and looks like normal completion.
  The tool loop does not check `cancel` between tool calls. Provider errors leave a dangling user message in history,
  which can produce consecutive user messages on Anthropic retries.
- **Session persistence is partial.** Only user/assistant text is journaled; tool calls/results are not, so resumes
  cannot reconstruct agent history (`crates/synthcode-core/src/session.rs:34-50`, `crates/synthcode-core/src/lib.rs:84,114`).
  `resume` in the CLI just prints lines; nothing restores `Harness.messages`. `new_session_id` uses second-resolution
  timestamps so rapid sessions collide (`session.rs:26-32`), and there is no file locking when appending.
- **No CLI `undo` command** even though PLAN lists it; `undo_edit` requires a live core invocation and CLI is one-shot.

## P1 — Tools & Workspace

- **`run_command` ignores configured timeout and cancellation.**
  `SafetyConfig.command_timeout_secs` is never used (`crates/synthcode-tools/src/lib.rs:471-501`); commands block forever,
  `Command::output()` buffers unbounded stdout/stderr in memory before truncation, and there is no kill-on-cancel.
- **`search_code` is much weaker than documented.** No regex support, no `rg --json` delegation, no `.gitignore`
  handling (only hardcoded `.git`/`target`/`node_modules`), reads every file fully into memory, and silently skips
  non-UTF-8 files (`crates/synthcode-tools/src/lib.rs:409-446`). PLAN promises regex/literal + rg + gitignore fallback.
- **`list_dir` ignores `.gitignore`** and has no entry cap (a large tree can flood context) (`lib.rs:448-469`).
- **`read_file` reads the entire file before truncating** (`lib.rs:296-328`): huge files can exhaust memory, and
  non-UTF-8 files error out instead of being handled/truncated gracefully.
- **`write_file` swallows read errors** with `fs::read_to_string(&path).unwrap_or_default()`
  (`lib.rs:396`), treating unreadable/permission-denied existing files as new files.
- **File locks are never released.** `ctx.locks.acquire(&ctx.owner_id, &path)` is called but
  `release_owner` is only used in tests (`lib.rs:336,371,395`, `snapshot.rs:119-122`). Once a path is locked it stays
  locked for the process lifetime (breaks future parallel subagents; reentrant for `"main"` masks it today).
- **Snapshots are in-memory only.** PLAN specifies on-disk `{session_id}/{seq}-{hash}.bak` snapshots/crash recovery;
  `SnapshotStore` holds `Vec<FileSnapshot>` in RAM (`crates/synthcode-tools/src/snapshot.rs:30-80`). Undo is lost on
  process exit. `undo_edit` also emits no `DiffUpdated`/`changed_files`, so UIs show stale diffs after undo, and
  doesn't release locks or support redo.
- **`apply_patch` has no file create/delete/rename support**, ignores `\ No newline at end of file`, has no fuzzy
  offset matching despite PLAN, and empty-hunk patches still rewrite files and report success
  (`crates/synthcode-tools/src/patch.rs:32-108`, `lib.rs:362-388`).
- **`edit_file` is single-edit only**, not the multi-edit atomic batch described in PLAN; the schema exposes only one
  target/replacement pair (`lib.rs:118-128, 330-360`).
- **`git_ops` only implements `status`/`diff`/`log`**; no path/branch/commit args or approval-gated destructive ops.
- **`ToolContext` has no subagent ownership/lock sharing path** (`ToolContext::new` hardcodes `"main"` in `Harness::new`).

## P1 — Providers

- **Blocking HTTP with no timeouts and no real cancellation.** `ureq::post(...).send_json(...)` has no connect/read
  timeout; `cancel` is checked only before the request and between SSE lines, so an in-flight request or hung server
  cannot be interrupted (`crates/synthcode-core/src/provider.rs:153-257, 434-535`).
- **Streaming token usage is always 0 for OpenAI-compatible providers.** Request body never sets
  `stream_options: { include_usage: true }`, so most servers omit `usage` from streamed responses
  (`provider.rs:203-224`).
- **Anthropic multi-tool messages are malformed.** Each `Role::Tool` becomes its own `user` message
  (`provider.rs:454-461`), producing consecutive user messages / violating the expected grouping of `tool_result`
  blocks after an assistant `tool_use`; empty assistant content can also produce `"content": []`.
  No prompt-caching headers despite PLAN. `max_tokens` is hardcoded to 4096.
- **SSE error events and malformed tool JSON are silently swallowed.** OpenAI/Anthropic `error` events and HTTP error
  bodies are ignored; streamed tool arguments that fail to parse silently become `{}` (`provider.rs:291-293, 340-347,
  562-564, 628-635`).
- **No `list_models` implementation / provider discovery** (PLAN trait includes it; Ollama `/api/tags` discovery
  is absent). No retries/backoff, no runtime provider/model switching (`SetProvider` is a no-op).
- **`ProviderError` loses HTTP status/body** on non-2xx responses (`ureq` error Display only).

## P1 — Voice

- **Phonon ignores requested voice and rate at synthesis time.**
  `PhononNativeEngine::synthesize_stream` takes `_voice` and discards `voice_id`/`rate`
  (`crates/synthcode-voice/src/phonon.rs:57-90`); the voice is fixed at engine load. Voice selection has no effect
  after load; `rate` is unimplemented. There is no fallback to the embedded speaker when a voice file is missing,
  and custom `.safetensors` voices not present in `voices.jsonl` cannot be loaded.
- **Catalog `cached` detection is broken for downloaded voices.**
  `builtin_voices()` sets `safetensors_file` to `"<Id>.safetensors"` (with spaces/uppercase), while downloads save
  the manifest basename (e.g. `en/zoey.safetensors` → `zoey.safetensors`) (`catalog.rs:41-112`, `download.rs:127-162`).
  On case-sensitive filesystems `cached` remains `false` after download.
  `builtin_voices` also only contains English voices despite PLAN's multilingual index claim.
- **No SHA-256 verification anywhere in downloads.** `download_file` supports a hash, but every caller passes `None`
  for the model, voices, manifest, and Moonshine files (`download.rs:67, 121-123, 143-148, 173-191`), contradicting
  README/PLAN claims. Manifest is cached forever without refresh; no retries/resume.
- **Voice worker and STT engine are never wired up.** `TtsWorker` is instantiated only in a unit test; `SttEngine`
  and `MoonshineSttEngine` are only loaded in `voice listen`. No audio playback or microphone capture exists —
  `audio_io.rs` only enumerates devices. `voice listen` does not record; `voice test` writes a WAV file instead of
  playing it; there is no `voice transcribe <wav>` command or WAV reader.
- **`voice listen` / `voice test` cannot be enabled from the workspace `full`/`voice` features.**
  Root `Cargo.toml` has no exposure for `moonshine-rs`/`cpal`; root `voice` only enables `phonon-native`.
  PLAN's `voice-stt`, `voice-all`, and `voice-llamacpp` features do not exist in root `Cargo.toml`
  (`synthcode-voice` `voice-stt = []` is a placeholder, `ort` feature is unused).
- **`LlamaTtsSidecar` is dead code and buggy.** Never referenced by CLI/core; fixed temp path by PID causes races;
  assumes WAV header is exactly 44 bytes (fails with extra chunks); no cancel during subprocess; no streaming.
- **Speech filter gaps** (`crates/synthcode-voice/src/filter.rs`):
  - `Full` is identical to `Summary`; `Alerts` just returns the first non-fence line, which can be a line *inside*
    a code fence (it skips only lines starting with ```), and does not detect build/test alerts.
  - Raw unified diff `+`/`-` lines are not collapsed; only `@@`/header lines are skipped.
  - Markdown links `[text](url)` keep the URL; no compiler-error summary; unclosed code fences drop the rest without
    a summary; diff summaries count all lines rather than added/removed.
  - `SentenceChunker` splits on dots in decimals/paths/abbreviations.
- **Barge-in/worker gaps:** `TtsWorker` does not drop queued utterances on `interrupt()` (a queued `Speak` still plays
  afterward), and `BargeInController` is not connected to any frontend/audio output. Moonshine checks `cancel` only
  before inference, not during transcription.

## P1 — MCP

- **Crate is completely unintegrated.** `synthcode-mcp` is not depended on by `synthcode-core` (or CLI), has no
  config entry, and no MCP tools are exposed to the model; the root `mcp` feature merely compiles the unused crate.
- **Protocol incomplete.** `McpClient::call_raw` performs no `initialize` / `notifications/initialized` handshake,
  does not match response ids, assumes the next line is the response (any notification/spurious output breaks it),
  has no request timeout, discards stderr, and `list_tools` assumes `result.tools`. No tests against a live process.

## P2 — Config / CLI / Features

- **Layered config does not implement documented layers:** no CLI-flag layer in `Config`; no workspace-root
  detection (uses cwd); unknown TOML fields are silently ignored (no `deny_unknown_fields`).
- **Unused config fields:** `SafetyConfig.command_timeout_secs`, `VoiceConfig.enabled`, `unload_after_secs`,
  `auto_submit`, and `EndpointConfig.context_window` are never read outside tests/definitions.
  `VoiceConfig.stt_model` default `"moonshine-base"` relies on prefix stripping in paths/downloads.
- **CLI parsing gaps** (`crates/synthcode-cli/src/lib.rs`):
  - Unknown flags fall through `pico_args::finish()` into the prompt text instead of erroring.
  - `--format` values other than `"json"` silently mean text; `--read-only` wins over `--auto-edit`; no `--trusted`.
  - `--voice` means voice *name* globally, conflicting with PLAN's `synthcode --voice summary` verbosity flag.
  - No stdin/pipe mode (`git diff | synthcode ...`), no `--session`/resume continuation, no exit codes as specified
    (provider/tool/approval failures still return 0 from `run()`).
  - `voice download-stt` reuses global `--model` (provider model override) for the Moonshine preset; arbitrary
    preset strings are accepted and mapped to the base repo while creating a mismatched cache directory.
  - `voice list` prints `Us`/`Uk` debug names instead of documented `us`/`uk`, and `voice info` is only handled by
    the fallback `_` arm (unknown voice subcommands also print info instead of erroring).
- **Feature matrix drift vs PLAN/README:** root `full` is `["tui","webui","gui","voice","mcp"]`, omitting STT/cpal;
  `synthcode-cli` gates `moonshine-rs`/`cpal` but root cannot enable them; `synthcode-gui` `gpui-native` is
  unreachable; `synthcode-voice` `voice-stt` is an empty placeholder; `llamacpp.rs` is not feature-gated.
- **`synthcode-channels` lacks the planned SSE/JSON-RPC/HTTP/WS protocol helpers** and uses `std::sync::mpsc`
  rather than the tokio channel architecture in PLAN; frontends/webui each reinvent ad-hoc queues.
- **Docs drift:** README/PLAN mark Phase 1-6 items `[x]` and claim features (subagent execution, SHA-256,
  streaming SSE, strict CSP, TUI/GPUI interactivity, MCP integration, exit codes, undo CLI, context budgeter)
  that are stubbed or absent. PLAN contains `file:///home/anubis/...` absolute links.

## P2 — Tests / Repo Hygiene

- **Missing quality-gate tests from PLAN §8:** provider mock-HTTP tests, symlink/path-escape tests, multi-edit
  atomicity/interrupted-write tests, protocol parity replay tests across CLI/TUI/WebUI/GUI, and voice latency/STT
  transcription tests. Existing tests cover mostly happy-path parsers/reducers.
- **Tests write to fixed shared temp paths** (`synthcode_voice_test.wav` in `voice/lib.rs` and CLI default output),
  which can race under parallel test runs / overwrite user files.
- **`Cargo.lock` is dirty/uncommitted** (adds `synthcode-gui`/`synthcode-tui` edges for the root package).
- **`.gitignore` only ignores `/target`** — `.synthcode-worktrees/` created by the worktree subagent path is not
  ignored, so subagent worktrees would appear as repo changes.
- **Formatting/compile checks for optional features are unverified offline** (`phonon-native`, `moonshine-rs`,
  `cpal`, `gpui-kit`, `gpui-native` are not covered by `cargo test --workspace --offline`); feature-gated code may
  rot unnoticed.
