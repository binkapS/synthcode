# synthcode Harness — Architecture & Implementation Plan

> **Goal:** An **Apache 2.0** licensed, fast, minimal-dependency **Rust** code-editing agent harness with first-class local voice output ([`gradium/phonon-31m-en`](https://huggingface.co/gradium/phonon-31m-en) + cataloged [`gradium/phonon-voices`](https://huggingface.co/gradium/phonon-voices)), local voice input (**Moonshine** STT), **subagents**, multi-provider LLM support (OpenAI, Anthropic, Ollama, llama.cpp, vLLM, and custom OpenAI-compatible endpoints), and thin, consistent **CLI, TUI, WebUI, and GPUI desktop GUI** interfaces over one shared event/command protocol.

- **License:** `Apache-2.0` (set in workspace `Cargo.toml` and `LICENSE`, aligned with `gradium/phonon-31m-en`).
- **Lia-inspired non-UI feature roadmap:** See [LIA_FEATURE_PARITY_PLAN.md](LIA_FEATURE_PARITY_PLAN.md) for the staged capability audit, safety prerequisites, and subagent work split.
- **Frontend design roadmap:** See [UI_REDESIGN_PLAN.md](UI_REDESIGN_PLAN.md) for the Lia-inspired WebUI, OpenCode-inspired TUI, and Divefall-inspired GPUI plan and implementation lanes.

---

## 1. Design Principles

1. **Code Editing First** — Every abstraction optimizes the core developer loop: *locate → read → plan → patch → verify (build/test/lint) → review diff → accept or undo*, with delegated **subagents** for parallel exploration and isolated subtasks.
2. **Minimal Dependencies** — Prefer `std` and tiny, audited, single-purpose crates. Every external dependency must earn its compile time, binary size, and maintenance cost. Heavy subsystems (voice TTS/STT, MCP, WebUI, GPUI GUI, extra channels) are **opt-in Cargo features**.
3. **One Core, Many Shells** — `synthcode-core` owns the agent loop, subagent orchestrator, provider adapters, tool execution, session state, permissions, and undo history. CLI, TUI, WebUI, and GUI are thin clients speaking the same typed `HarnessCommand` / `HarnessEvent` protocol.
4. **Local-First Full-Duplex Voice** — TTS runs locally via `gradium/phonon-31m-en` (~64.5 MB Q8, Apache 2.0, pure-Rust `ptts` / `xn-ptts`) with a browsable voice catalog; STT runs locally via **Moonshine** (ONNX Runtime / `moonshine-rs`, 16 kHz mono, no cloud round-trips).
5. **Safe & Reversible Edits** — Workspace path confinement, atomic writes (write temp + rename), pre-edit snapshots for single-keystroke undo, explicit approval modes, and diff-first presentation.

---

## 2. Workspace Layout

Matches the existing `crates/` layout under the Edition 2024 workspace root ([Cargo.toml](../Cargo.toml)):

```text
synthcode/
├── Cargo.toml                     # Workspace root (shared versions, lints, profiles)
├── src/main.rs                    # Thin binary launcher dispatching to CLI / TUI / WebUI / GUI
├── docs/PLAN.md                   # This document
└── crates/
    ├── synthcode-config/          # Layered config (defaults → user TOML → repo TOML → env → flags)
    ├── synthcode-core/            # Agent loop, LLM provider trait, session log, undo, event bus
    ├── synthcode-tools/           # Code-editing tools: read, write, patch/edit, search, list, shell, git
    ├── synthcode-mcp/             # [optional] Minimal stdio JSON-RPC MCP client
    ├── synthcode-channels/        # Transport layer: in-proc channels, localhost HTTP/SSE/WS, JSON-RPC
    ├── synthcode-voice/           # [optional] gradium/phonon-31m-en TTS engine, speech filter, audio out
    ├── synthcode-cli/             # Headless / one-shot / pipe / daemon CLI frontend
    ├── synthcode-tui/             # [optional] Keyboard-first terminal UI
    ├── synthcode-webui/           # [optional] Embedded HTTP server + zero-bundler static web app
    └── synthcode-gui/             # [optional] Native desktop GUI (pure Rust, no Electron)
```

### Architecture Diagram

```mermaid
flowchart TB
    subgraph Frontends["Interfaces (thin clients)"]
        CLI["synthcode-cli\n(headless / script / daemon)"]
        TUI["synthcode-tui\n(terminal UI)"]
        WEB["synthcode-webui\n(embedded HTTP + vanilla JS)"]
        GUI["synthcode-gui\n(GPUI + gpui-kit desktop app)"]
    end

    CH["synthcode-channels\n(in-proc channel / localhost JSON-RPC + SSE/WS)"]

    subgraph Engine["Core Harness"]
        CORE["synthcode-core\n(agent loop, subagents, providers, undo, permissions)"]
        CFG["synthcode-config\n(TOML / env / CLI flags)"]
        TOOLS["synthcode-tools\n(read, edit, patch, search, shell, git, subagents)"]
        MCP["synthcode-mcp\n(optional stdio JSON-RPC)"]
    end

    VOICE["synthcode-voice\n(TTS: Phonon 31M EN + catalog\nSTT: Moonshine ONNX)"]

    CLI --> CH
    TUI --> CH
    WEB --> CH
    GUI --> CH
    CH --> CORE
    CFG --> CORE
    CORE --> TOOLS
    CORE -. feature: mcp .-> MCP
    CORE -. feature: voice / voice-stt .-> VOICE
    VOICE -. optional PCM stream .-> WEB
```

### Cargo Feature Matrix

Keep the default build fast and tiny; layer capabilities with explicit features:

| Feature | Enables | Default |
|---|---|---|
| `default` | `cli` + core editing tools + config + providers | ✅ |
| `tui` | `synthcode-tui` | ❌ |
| `webui` | `synthcode-webui` + embedded static assets | ❌ |
| `gui` | `synthcode-gui` (`gpui` + `gpui-kit` desktop app) | ❌ |
| `voice` | `synthcode-voice` TTS with `ptts` (`gradium/phonon-31m-en` + catalog) | ❌ |
| `voice-stt` | `synthcode-voice` STT with **Moonshine** (`moonshine-rs` / ONNX Runtime) | ❌ |
| `audio-io` | `synthcode-voice` live audio device I/O (`cpal`) | ❌ |
| `mcp` | `synthcode-mcp` stdio JSON-RPC client | ❌ |
| `full` | `tui`, `webui`, `gui`, `voice`, `voice-stt`, `audio-io`, `mcp` | ❌ |

---

## 3. Minimal Dependency Budget

Every crate is budgeted strictly. Avoid mega-frameworks where 100 lines of `std` or a tiny crate suffice.

| Crate | Planned Dependencies | Rationale / Alternatives Avoided |
|---|---|---|
| `synthcode-config` | `serde`, `toml` | Standard Rust config parsing. Avoid `figment` / `config` crate bloat. |
| `synthcode-core` | `serde`, `serde_json`, `tokio` (minimal features: `rt-multi-thread`, `sync`, `time`, `process`, `io-util`), `ureq` or `reqwest` (rustls only, no OpenSSL) | Lean async runtime + TLS HTTP client for LLM streaming (SSE). Consider `ureq` + thread pool if even smaller dep tree is preferred. |
| `synthcode-tools` | `serde`, `serde_json`, `globset` or tiny internal glob, `similar` (pure Rust diffing) | Fast, zero-C-dep unified diffs & edits. Shells out to `git` / `rg` (with pure-Rust fallback walk) instead of linking `libgit2` or `pcre2`. |
| `synthcode-mcp` | `serde_json`, `tokio::process` (reused) | MCP stdio transport is just newline-delimited JSON-RPC 2.0. No heavy SDK needed. |
| `synthcode-channels` | `serde_json`, `tokio::sync` | Shared `HarnessCommand` / `HarnessEvent` envelope + framed JSON-RPC / SSE helpers. |
| `synthcode-voice` | `ptts` (from `gradium-ai/xn-ptts`, TTS), `moonshine-rs` / `ort` (optional feature `voice-stt`, Moonshine STT), `cpal` (mic + speaker I/O), `hound` (optional WAV export), `sha2` (checksum) | Pure-Rust Phonon TTS with **no PyTorch**; Moonshine ONNX STT behind its own `voice-stt` feature so TTS-only builds stay minimal. |
| `synthcode-cli` | `lexopt` or `pico-args` (or minimal `clap` derive) | `pico-args` adds ~0 compile overhead; upgrade to `clap` only if complex nested subcommands demand it. |
| `synthcode-tui` | `ratatui`, `crossterm` | Industry-standard, lean, cross-platform terminal rendering. |
| `synthcode-webui` | `tiny_http` (or minimal `axum` + `tokio-tungstenite`) + embedded HTML/CSS/JS via `include_str!` | **Zero Node.js, zero npm, zero bundler.** Single static binary serving clean ES modules + SSE + POST commands. |
| `synthcode-gui` | `gpui-kit` (re-exporting compatible `gpui`, `gpui-base`, `gpui-component`) | GPU-accelerated native Rust desktop UI (Metal/DirectX/Vulkan/wgpu) with 75+ components, dockable IDE panels, syntax-highlighted editor, virtualized lists, and zero Electron/Chromium bloat. |

> **Rule of Thumb:** Run `cargo tree -d` and track cold compile time + stripped release binary size in CI. Justify any new dependency in the PR description.

---

## 4. Core Code-Editing Harness (`synthcode-core` & `synthcode-tools`)

### 4.1 Code-Editing Tool Suite

Keep the tool surface small, orthogonal, and LLM-friendly:

1. **`read_file`** — Line-ranged reads (`path`, `start_line`, `end_line`) with line numbers and byte-cap truncation so large files never blow context.
2. **`edit_file`** — Exact-match search/replace (single or multi-edit atomic batch) with clear failure context if a target is missing or ambiguous.
3. **`apply_patch`** — Unified diff patcher (hunk context matching + fuzzy offset check) for multi-hunk edits across one or more files.
4. **`write_file`** — Atomic create/overwrite via temp file in the same directory + `rename`.
5. **`search_code`** — Fast regex/literal search (delegates to `rg --json` if installed; pure-Rust `.gitignore`-aware walker fallback).
6. **`list_dir`** — Bounded-depth directory listing respecting ignore rules.
7. **`run_command`** — Subprocess runner with timeout, stdout/stderr truncation, working dir lock, and clean kill on cancel.
8. **`git_ops`** — Thin wrappers over `git status`, `git diff`, `git log -n` (read-only by default; destructive git actions always require approval).
9. **`undo_edit`** — Restores a file from the harness's pre-edit snapshot stack (independent of git, works on untracked files too).
10. **Subagent Tools** — Delegate focused, parallel, or context-isolated work without polluting the parent agent's context window:
    - `spawn_subagent` — Launch a child agent with `role`, `prompt`, `mode` (`read-only` or `edit`), optional `provider`/`model` override, and tool allowlist.
    - `send_to_subagent` — Send follow-up instructions to a running or completed subagent by `subagent_id`.
    - `list_subagents` — Inspect active/completed subagents, their status, token usage, and touched files.
    - `stop_subagent` — Cancel a running subagent cleanly (propagates cancellation token to its tool calls).

### 4.1.1 Subagent Execution Model

- **Isolated context:** Each subagent runs its own message history and tool loop inside `synthcode-core` using a bounded child task on the Tokio runtime.
- **Scoped safety:** A child cannot escalate above the parent's permission mode or workspace root. Default subagents for exploration/review run `read-only`.
- **Concurrency & depth guards:** Configurable limits (`max_subagents = 4`, `max_depth = 2`) prevent runaway spawning or API storms.
- **Unified event stream:** Subagent progress emits `SubagentEvent` updates tagged with `subagent_id` so CLI, TUI, WebUI, and GPUI can display collapsible child activity trees.
- **Edit isolation:** File-level write locks by default; **opt-in `git worktree` isolation** (`worktree = true`) for parallel edit subagents working on independent changes.

### 4.2 LLM Providers (`synthcode-core`)

Define a minimal streaming `LlmProvider` trait supporting tool calling, token usage reporting, and cancellation:

```rust
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    fn stream_chat(
        &self,
        req: ChatRequest,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<ProviderResponse, ProviderError>;
    fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError>;
}
```

Supported providers out of the box (no heavy vendor SDK crates — thin JSON/SSE over the single HTTP client):

| Provider | Protocol / Default Base URL | Auth / Config | Notes |
|---|---|---|---|
| **OpenAI** | `https://api.openai.com/v1` (Chat Completions / Responses SSE) | `OPENAI_API_KEY` | Full tool calling & streaming deltas |
| **Anthropic** | `https://api.anthropic.com/v1/messages` | `ANTHROPIC_API_KEY` | Native Messages API, tool_use blocks, prompt caching headers |
| **Local: Ollama** | `http://127.0.0.1:11434/v1` (OpenAI-compat) | None required | Auto-discovers installed models via `/api/tags` or `/v1/models` |
| **Local: `llama.cpp`** | `http://127.0.0.1:8080/v1` (`llama-server`) | Optional `api_key` | Local GGUF inference, zero cloud traffic |
| **Local: vLLM** | `http://127.0.0.1:8000/v1` | Optional `api_key` | High-throughput local/self-hosted GPU serving |
| **Custom (OpenAI-compatible)** | User-supplied `base_url` | Configurable `api_key_env` + extra headers | Works with OpenRouter, LiteLLM, LM Studio, DeepSeek, Groq, etc. |

Example `config.toml` snippet:

```toml
[provider]
default = "anthropic"

[provider.openai]
model = "gpt-5"
api_key_env = "OPENAI_API_KEY"

[provider.anthropic]
model = "claude-sonnet-4"
api_key_env = "ANTHROPIC_API_KEY"

[provider.ollama]
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5-coder:14b"

[provider.llamacpp]
base_url = "http://127.0.0.1:8080/v1"
model = "local-model"

[provider.vllm]
base_url = "http://127.0.0.1:8000/v1"
model = "Qwen/Qwen2.5-Coder-32B-Instruct"

[provider.custom.my_endpoint]
base_url = "https://example.internal/v1"
model = "custom-coder"
api_key_env = "MY_ENDPOINT_KEY"
context_window = 65536
```

### 4.3 Permission & Approval Modes

| Mode | Behavior | Best For |
|---|---|---|
| `read-only` | Read/search/list only; all writes & commands blocked | Code review, Q&A |
| `ask` *(default)* | Auto-allow reads/searches; prompt user for edits & shell commands | Safe daily editing |
| `auto-edit` | Auto-apply workspace edits (with undo snapshots); prompt for shell commands | Fast iteration |
| `trusted` | Auto-allow workspace edits + allowlisted commands (`cargo test`, `cargo check`, etc.) | Long hands-free loops |

### 4.4 Safety Invariants

- **Workspace confinement:** Canonicalize every path (`std::fs::canonicalize` / lexical normalization for non-existent targets) and reject any escape outside configured workspace roots unless explicitly approved.
- **Pre-edit snapshots:** Store `{session_id}/{seq}-{hash}.bak` before mutating any file so every edit or entire turn can be rolled back atomically.
- **Append-only session journal:** Store sessions as JSONL under `~/.local/share/synthcode/sessions/` for instant resume, audit, and crash recovery.
- **Context budgeter:** Track token estimate per message; automatically summarize or elide stale large tool outputs (never silently drop active diffs or user instructions).
- **Secrets redaction:** Never print or send environment variables matching secret patterns (`*_KEY`, `*_TOKEN`, `*_SECRET`) into LLM prompts or voice output.

### 4.5 Shared Protocol (`synthcode-channels`)

All four frontends (CLI, TUI, WebUI, GUI) communicate using one typed message contract:

**Commands (`Frontend → Core`):**
- `SubmitPrompt { text, attachments, mode }`
- `ApproveToolCall { call_id, decision: AllowOnce | AllowSession | Deny { reason } }`
- `CancelTurn`
- `Undo { scope: LastEdit | LastTurn }`
- `SetMode { mode }`
- `SetProvider { provider_id, model }`
- `StopSubagent { subagent_id }`
- `SetVoice { enabled, voice_id, muted, rate }`
- `SelectVoice { voice_id }` / `DownloadVoice { voice_id }`
- `SpeakText { text }` / `StopSpeech`
- `StartListening` / `StopListening` *(Moonshine STT)*
- `LoadSession { session_id }` / `NewSession`

**Events (`Core → Frontend`):**
- `TurnStarted { turn_id }`
- `TokenDelta { turn_id, text }`
- `ToolRequested { call_id, tool, summary, diff_preview }`
- `ToolCompleted { call_id, ok, output_summary, changed_files }`
- `SubagentEvent { subagent_id, role, status, summary, touched_files }`
- `DiffUpdated { path, hunks }`
- `ApprovalRequired { call_id, reason, preview }`
- `VoiceState { status: Idle | Downloading | Synthesizing | Speaking | Error, voice_id, progress }`
- `SttState { status: Idle | Downloading | Listening | Transcribing | Error, partial_text, final_text }`
- `AudioChunk { seq, sample_rate: 24000, pcm_i16 }` *(optional, when streaming to WebUI/GUI)*
- `TurnFinished { turn_id, summary, stats }`
- `Error { code, message, recoverable }`

---

## 5. Voice Subsystem Plan (`synthcode-voice` — Phonon TTS + Moonshine STT)

### 5.1 TTS: Why `gradium/phonon-31m-en`

- **Model:** Flow-matching transformer (~31M params, 6 layers) + Kyutai Mimi neural audio codec decoder.
- **Footprint:** ~64.5 MB (Q8 quantized) — tiny enough to download once and keep warm in RAM.
- **Output:** Natural **24 kHz mono** PCM audio, **12.5 Hz** latent frame rate (80 ms chunks) for true streaming synthesis.
- **Latency:** Sub-10 ms to low-double-digit ms time-to-first-audio (TTFA) on standard laptop CPUs.
- **License:** **Apache 2.0** (matches `synthcode`).
- **Native Rust Runtime:** Official `ptts` crate (`gradium-ai/xn-ptts`) runs **pure Rust with zero PyTorch dependency**.
- **Voices:** Built-in default voice plus 160+ cataloged `.safetensors` latent speaker embeddings (`[1, 512, 125]`) from [`gradium/phonon-voices`](https://huggingface.co/gradium/phonon-voices) (or user-supplied files).

### 5.2 Phonon Voice Catalog (`gradium/phonon-voices`)

Expose a browsable, filterable voice catalog sourced from the `voices.jsonl` manifest in `gradium/phonon-voices` (cached locally and bundled as a minimal static index so browsing works offline; `.safetensors` embeddings download lazily on selection).

#### English (US)
| Gender | Voices |
|---|---|
| Female | Zoey, Juniper, Everly, Harper, Hadley, Delia |
| Male | Easton, Micah, Trevor, Russell, Preston, Miles |

#### English (UK)
| Gender | Voices |
|---|---|
| Female | Maeve, Freya, Pippa, Elodie-Rose, Imogen, Lottie, Bryony |
| Male | Alfie, Hugh, Edwin, Spencer, Toby, Teddy |

#### English Character Voices
Azgorath · Captain Silas Blackwater · Fairy Godmother · Fennick the Young Elf · Grub the Ogre · Master Aldric · Morwenna of the Deep · Old Mortlake · Sir Bramwell · The Snow Queen · The Thing Under the Stairs · Vyrmathrax the Ancient

#### Additional Catalog Languages
Also indexed from `voices.jsonl` for future multilingual Phonon models: French, German, Spanish (Spain & Mexico), Portuguese (Brazil), Italian, Dutch, Polish, Swedish, Norwegian, Finnish, Arabic, Hindi, Japanese, and Korean.

#### Voice Catalog UX
- **CLI:** `synthcode voice list [--lang en] [--group us|uk|character]`, `synthcode voice use <name>`, `synthcode voice download <name>`, `synthcode voice test [--voice <name>]`.
- **TUI / WebUI / GPUI:** Searchable picker grouped by *US / UK / Character / Custom*, showing cached vs downloadable status, one-click download, and live sample preview button.
- **Default voice:** **`Zoey`** (English US, Female) — downloaded lazily from `gradium/phonon-voices` on first speech setup (falls back to the embedded speaker when offline before download).
- **Custom voice embeddings:** Users can drop any compatible `[1, 512, 125]` `.safetensors` file into `${XDG_CACHE_HOME:-~/.cache}/synthcode/voices/`.

### 5.3 Backend Strategy (Trait-Based)

Define small `TtsEngine` and `SttEngine` traits so the rest of synthcode never depends on inference internals:

```rust
pub trait TtsEngine: Send + Sync {
    fn synthesize_stream(
        &self,
        text: &str,
        voice: &VoiceSpec,
        cancel: &AtomicBool,
        on_chunk: &mut dyn FnMut(PcmChunk) -> Result<(), VoiceError>,
    ) -> Result<(), VoiceError>;

    fn list_voices(&self) -> Vec<VoiceInfo>;
}

pub trait SttEngine: Send + Sync {
    fn transcribe_pcm16k(
        &self,
        samples: &[f32],
        cancel: &AtomicBool,
    ) -> Result<String, VoiceError>;
}
```

#### TTS Backends
1. **Primary — Native Rust `ptts` (`gradium/phonon-31m-en`)**: In-process, streaming 24 kHz PCM, zero subprocess overhead, works offline once cached. Enabled via `--features voice`.
2. **Fallback — `llama-tts` sidecar (`gradium/phonon-31m-en-llamacpp`)**: Spawns `llama-tts -m phonon-31m-en-Q8_0.gguf -mm mmproj-phonon-31m-en-F32.gguf` if user prefers GGUF / GPU builds from `llama.cpp`. Enabled via `--features voice-llamacpp`.
3. **Browser-Side Option (WebUI)**: WebUI defaults to playing server-streamed 24 kHz PCM over WebSocket/SSE (zero duplicate download); optionally supports offloading synthesis to the client browser via Gradium's `phonon-tts` WASM/WebGPU build when configured.

#### STT Backend — Moonshine (`--features voice-stt`)
1. **Primary — Local Moonshine ONNX (`moonshine-rs` / `ort`):**
   - Lightweight, low-latency, completely offline speech-to-text designed for variable-length utterances (no fixed 30s Whisper padding waste).
   - Expects **16 kHz mono PCM** (`f32`); capture from mic via `cpal` (shared dep with TTS playback) with simple linear resampling if the hardware runs at 44.1/48 kHz.
   - Supports **`base`** *(default — higher coding-term accuracy)* and `tiny` (fastest, smallest download) Moonshine model presets cached in `${XDG_CACHE_HOME:-~/.cache}/synthcode/models/moonshine/`.
   - **Input modes:**
     - **Push-to-Talk (PTT)** *(default)* — Hold/toggle key (`Ctrl+Space` or mic button) to record and transcribe into the prompt box (review before sending, or `auto_submit = true`).
     - **Voice Activity Detection (VAD)** *(optional)* — Energy-based lightweight Rust VAD (zero extra ML dep) triggers utterance segmentation hands-free.
   - **Full-duplex barge-in:** Starting voice input automatically cancels any active Phonon TTS playback immediately so the mic doesn't transcribe the assistant's own voice.
   - **CLI helper:** `synthcode voice listen [--send]`, `synthcode voice transcribe <wav>`, `synthcode voice download-stt [tiny|base]`.

### 5.4 Model Storage, Download & Offline UX

- **TTS cache path:** `${XDG_CACHE_HOME:-~/.cache}/synthcode/models/phonon-31m-en/` (respects `SYNTHCODE_MODEL_DIR`).
- **Voice embeddings:** `${XDG_CACHE_HOME:-~/.cache}/synthcode/voices/*.safetensors`.
- **STT cache path:** `${XDG_CACHE_HOME:-~/.cache}/synthcode/models/moonshine/{tiny|base}/`.
- **First-run flow:** Never auto-download silently without telling the user. Provide:
  - `synthcode voice download` (explicit download with progress bar + SHA-256 verification)
  - `synthcode voice download-stt [tiny|base]`
  - In-UI one-click download prompts in WebUI/GPUI/TUI
  - `offline = true` config flag to hard-block network fetches
- **Warm lazy loading:** Load weights on first speech/listen request (not at CLI startup, keeping `synthcode --help` and headless edits instant). Optionally unload after idle timeout (`unload_after_secs`, default `300`) to free RAM.

### 5.5 Code-Aware Speech Normalizer (Critical for Dev UX!)

Raw LLM coding output sounds terrible when read verbatim. Before text enters Phonon, run it through a deterministic **Code-to-Speech Filter**:

| Input Pattern | Spoken Output |
|---|---|
| Fenced code block (` ```rust ... ``` `) | *"Updated Rust snippet, 14 lines."* (or skipped in `terse` mode) |
| Unified diff (`@@ ... @@`, `+/-` lines) | *"Patched `src/main.rs`: added 6 lines, removed 2 lines."* |
| Long file path (`/home/user/proj/src/core/agent.rs`) | *"agent.rs"* (basename or last 2 segments) |
| Git SHA / UUID / hex hash (`a3f92c1b...`) | *"commit a3f9"* or omitted |
| Markdown formatting (`**bold**`, `# Heading`, `[text](url)`) | Plain readable text without punctuation noise |
| URLs (`https://...`) | Domain only, or omitted |
| Inline code (`Vec<String>`, `snake_case_fn`) | Lightly spaced/readable identifier (`snake case fn`) |
| Compiler errors | Spoken summary: *"Build failed with 2 errors in parser.rs."* |

**Verbosity Presets:**
- `off` — Silent.
- `alerts` — Speak only turn completion, approval prompts, and build/test pass/fail.
- `summary` *(default)* — Speak concise prose + summaries of code edits and diffs.
- `full` — Speak all prose responses (still collapsing raw diffs & huge code fences).

### 5.6 Real-Time Streaming & Barge-In Pipeline

```mermaid
sequenceDiagram
    participant Core as synthcode-core
    participant Filter as SpeechFilter + Chunker
    participant TTS as Phonon 31M EN (ptts)
    participant Out as Ring Buffer / Audio Out

    Core->>Filter: TokenDelta stream
    Filter->>Filter: Strip diffs/code fences, split on sentence boundary
    Filter->>TTS: Sentence chunk #1
    loop 80 ms streaming frames (24 kHz mono)
        TTS-->>Out: PCM i16 chunk (low TTFA)
    end
    Note over Core,Out: On CancelTurn / Ctrl-C / new user prompt:
    Core->>TTS: set cancel AtomicBool = true
    Out->>Out: Flush ring buffer immediately (instant barge-in)
```

- **Dedicated audio worker thread:** Never block the Tokio async runtime or UI event loop on inference or audio device I/O.
- **Sentence chunker:** Flush first chunk early (e.g., on `.`, `?`, `!`, `:`, or newline after ≥ 6 words) to minimize TTFA while keeping prosody natural.
- **Barge-in / Interrupt:** New prompt, `Esc`, `Ctrl-C`, or mute toggle flips the `AtomicBool` cancel flag and drains the ring buffer in < 20 ms.
- **Audio output:** `cpal` on Linux (ALSA/Pulse/PipeWire), macOS (CoreAudio), Windows (WASAPI). Provide `--voice-out wav:<file>` or `--voice-out stdout` for testing/headless setups.
- **Graceful degradation:** If no audio device is found, log a single warning and keep the harness fully usable in text mode.

---

## 6. Interface Architecture & Plans

All interfaces consume the exact same `HarnessCommand` / `HarnessEvent` contract from `synthcode-channels`. No interface contains agent or file-editing logic.

### 6.1 CLI Interface (`synthcode-cli`)

Fast, scriptable, Unix-friendly entrypoint.

- **Interactive quick prompt:** `synthcode "refactor error handling in parser.rs"`
- **Pipe / CI mode:** `git diff | synthcode --read-only --format json "review this diff"`
- **Daemon / server mode:** `synthcode serve --bind 127.0.0.1:7878` (hosts core + optional WebUI + JSON-RPC/SSE for remote/GUI clients)
- **Voice utilities:**
  - `synthcode voice download [--voice <name>]`
  - `synthcode voice list`
  - `synthcode voice test "Build succeeded, all tests pass."`
  - `synthcode --voice summary "fix failing test in lexer"`
- **Session management:** `synthcode sessions`, `synthcode resume <id>`, `synthcode undo`
- **Exit codes:** `0` success, `1` error/aborted (finer-grained codes like permission-denied/test-failure are not yet distinguished).

### 6.2 TUI Interface (`synthcode-tui`)

Built with `ratatui` + `crossterm` for keyboard-first, low-overhead terminal workflows. The
current "Broadsheet" rebuild is a light warm-paper editorial terminal UI (no rounded borders or
neon HUD), with all semantic color literals centralized in its theme module:

- **Layout:** full-bleed paper canvas; two-row masthead + context strip (canonical status, real
  elapsed time, page, `FOLLOW`/`PAUSED`); wide (`>=100` cols) `INDEX` rail with numbered
  `01 SESSION` / `02 PROOFS` / `03 MAKERS` / `04 VOICES`; main sheet; bottom action slab
  (prompt editor, overlay input, page legend, or pinned approval band); one-row footer. Narrow
  terminals drop the rail and decorative chrome while keeping status, transcript, approval, and
  composer usable down to `40x12`.
- **Conversation:** editorial gutter timeline (`YOU`/`SYNTH`/`TOOL`/`OK`/`ERR`/`APRV`/`NOTE`)
  with in-place tool updates by `call_id`, bounded item previews, real streaming marker while a
  turn is active, and follow-newest scrolling (PgUp/PgDn, Ctrl+Home/Ctrl+End, mouse wheel).
- **Pages & inputs:** `Ctrl+P` command index, `Ctrl+D` Proofs (file list + unified diff with real
  +/- counts and bounded/scrollable preview), `Ctrl+B` Makers (real subagent status, touched
  files, Enter stops running/pending), `Ctrl+V` Voices (active marker, LOCAL/REMOTE, select,
  download), `F1` Keybook; `Ctrl+L` provider/model, `Ctrl+G` load session, `Ctrl+T` speak text.
- **Approval:** pending approval replaces the bottom slab with a pinned `SIGN-OFF REQUIRED` band
  showing call id, reason, bounded preview, and `Y Allow once · A Allow session · N Deny` (keys
  ignore Ctrl/Alt). Real events clear pending; Esc cancels rather than silently resolving.
- **Prompt editing:** cursor-aware insertion/deletion, Left/Right/Home/End, multiline
  Shift+Enter, history recall, bracketed paste, width-aware wrapped caret visibility, and STT
  final text appended without auto-submit.
- **Keybindings:** `Enter` send, `Shift+Enter` newline, `Ctrl+O` cycle mode, `Ctrl+U` undo last
  edit, `Ctrl+N` new session, `Ctrl+M` mute/unmute voice, `Ctrl+Y` mic start/stop, `Esc` close
  overlay/page or cancel turn & barge-in speech, `y/a/n` approve/deny/allow-session, `Ctrl+C`
  exit.

### 6.3 WebUI Interface (`synthcode-webui`)

Self-contained browser UI served directly from the `synthcode` binary — **zero Node.js, zero npm, zero build step**.

- **Backend:**
  - Binds to `127.0.0.1:7878` by default (never `0.0.0.0` without explicit `--allow-remote` + bearer token).
  - Embeds `index.html`, `style.css`, and modular ES `app.js` via `include_str!` / `include_bytes!`.
  - Endpoints:
    - `GET /` — serves embedded app
    - `GET /api/events` — Server-Sent Events (SSE) stream of `HarnessEvent`
    - `POST /api/command` — JSON `HarnessCommand` submission
    - `GET /api/diff?path=...` — full file diff payload
    - `GET /api/audio/stream` — live 24 kHz mono PCM (s16le) audio stream
    - `GET /api/health` — status, active model, voice readiness
- **Frontend UI (vanilla HTML/CSS/ES Modules):**
  - Clean 3-column layout: **Workspace Tree & Sessions** (left) · **Task Timeline & Prompt** (center) · **Diff Viewer & Approval Bar** (right).
  - **Voice controls:** Mode selector (`off`/`alerts`/`summary`/`full`), voice dropdown, download progress banner if Phonon isn't cached, live subtle speaking indicator, instant stop/mute button.
  - **Audio playback:** Web Audio API `AudioContext` streaming 24 kHz Float32 chunks straight from the server's Phonon engine with minimal jitter buffer and instant flush on barge-in.
  - **Security:** CSRF/Origin check + random session token injected into `index.html` on localhost serve; per-response nonce-based strict CSP (`default-src 'self'; script-src/style-src 'nonce-...'`; no `unsafe-inline`), Host-header validation, and optional bearer token auth for remote bind.
  - **Theme:** Light/dark CSS variables, keyboard shortcuts mirroring TUI (`Ctrl+Enter`, `Esc`, `Ctrl+M`).

### 6.4 Native GUI Interface (`synthcode-gui` — GPUI + `gpui-kit`)

Fast, native desktop workbench built on **GPUI** and **`gpui-kit`** with zero Electron/Chromium.
The current "Atelier" rebuild is a light warm-paper drafting desk with a dark ink navigation
spine, hairline rules, stamp buttons, and bordered sheet modals:

- **Layout:** 208px dark ink left spine with brand block, numbered sections (`01 DESK`,
  `02 PROOFS`, `03 MAKERS`, `04 VOICE`) and active paper tab, plus mode/provider/session and
  canonical turn-status controls; main paper area with masthead (page title/eyebrow, status
  stamp, contextual actions) and internally scrollable content. Window title `Synthcode Atelier`,
  initial bounds ~1320x780, minimum 1024x640.
- **Desk:** structured editorial timeline (user, streaming assistant, tool ledger, approvals,
  done/error/system entries) with bounded previews; scrollable transcript that follows newest
  output and pauses on scroll-up with a `Latest ↓` return control; real focused multiline
  composer (Enter send, Shift+Enter newline, line/word movement, Shift selection, Ctrl/Cmd
  clipboard, Unicode/IME-safe input, internal line windowing).
- **Proofs:** scrollable file list with real +/- stats and unified/split diff views, paired
  add/delete coloring, bounded previews, and layout toggle.
- **Makers & Voice:** real subagent status normalization, summaries, touched files (bounded),
  and Stop for running/pending; Output/Input panels with voice catalog selection/download,
  real progress only when reported, RMS meter only while speaking, mute/speak/stop controls,
  STT model/status, provisional partial transcript, and mic start/stop.
- **Modals:** blocking scrims with scoped keyboard routing — approval (`Y/A/N`, Esc = Deny),
  command palette (`Ctrl/Cmd+K` filtered registry), provider/model (prefilled validation), and
  session (new/load with validation).
- **State & protocol:** `GuiWorkbenchState` consumes the same in-process `HarnessCommand`/`HarnessEvent`
  channel; canonical status/tones, diff parser, approval/tool/STT/voice truthfulness, command
  registry, and editor helpers are unit-tested without a display.

## 7. Phased Implementation Roadmap

### Phase 1 — Foundation, Providers, Subagents & Headless CLI
- [x] Configure workspace `Cargo.toml` (`license = "Apache-2.0"`) with all 10 member crates, shared lints, and feature flags.
- [x] Implement `synthcode-config` (TOML + env + CLI layering, provider profiles, workspace root detection).
- [x] Implement `synthcode-core` `LlmProvider` trait with **OpenAI**, **Anthropic**, **Ollama**, **`llama.cpp`**, **vLLM**, and **Custom OpenAI-compatible** adapters (streaming SSE text deltas wired to `TokenDelta`).
- [x] Implement `synthcode-tools`: `read_file`, `edit_file`, `apply_patch`, `write_file`, `search_code`, `list_dir`, `run_command`, `git_ops`, `undo_edit`, and **subagent tools** (`spawn_subagent`, `send_to_subagent`, `list_subagents`, `stop_subagent`) with workspace confinement, atomic writes, and depth/concurrency guards.
- [x] Implement agent loop, subagent orchestrator, approval state machine, JSONL session persistence, and `synthcode-channels` event/command contract.
- [x] Implement `synthcode-cli` (`prompt`, `config`, `sessions`, `resume`, `undo`, `--provider`, `--model`, `--read-only`, `--auto-edit`, `--format json`).
- **Exit criteria:** Unit + integration tests pass; can safely read, edit, diff, verify, delegate to subagents, and undo changes across OpenAI, Anthropic, and local OpenAI-compatible servers.

### Phase 2 — Voice Engine (Phonon TTS + Catalog + Moonshine STT)
- [x] Implement `synthcode-voice` `TtsEngine` & `SttEngine` traits, model cache manager, explicit Hugging Face downloader (`download.rs`, atomic writes + SHA-256 verification + offline guard).
- [x] Add dedicated background TTS streaming worker thread (`TtsWorker` in `worker.rs`) and `PhononNativeEngine` (`phonon.rs`, `--features phonon-native` using `ptts 0.4.2`, builds with 0 warnings) with instant `BargeInController` cancellation.
- [x] Index **`gradium/phonon-voices`** (US, UK, Character, and Custom `.safetensors` catalog selection with default **`Zoey`**; `synthcode voice download [--voice <NAME>]` implemented).
- [x] Implement Code-to-Speech normalizer + sentence chunker + verbosity modes (`off`/`alerts`/`summary`/`full`).
- [x] Integrate **Moonshine** STT (`moonshine.rs`, `--features moonshine-rs` using `moonshine-rs 0.2.9`, `ModelArch::Base` default) and `cpal` audio device discovery (`audio_io.rs`, `--features cpal` using `cpal 0.18.2`), plus pure-Rust 16 kHz resampler, energy VAD, WAV writer, and `BargeInController`.
- [x] Add `synthcode voice list|info|download|normalize` CLI commands.
- **Exit criteria:** Streaming Phonon TTS plays catalog voices cleanly with low TTFA and summarizes diffs; Moonshine transcribes local speech into prompts and interrupts TTS immediately on barge-in.

### Phase 3 — TUI Interface
- [x] Build `synthcode-tui` (`TuiState` reducer + optional `ratatui` + `crossterm` `--features terminal` renderer) on `HarnessCommand`/`HarnessEvent`.
- [x] Add timeline, subagent status map, approval prompt state, diff viewer toggle, mute toggle, Phonon voice catalog, and Moonshine STT transcript state, plus an interactive key/mouse event loop (`run_interactive`, feature-gated terminal UI).
- **Exit criteria:** Full interactive edit-approve-diff-undo-subagent-voice workflow works smoothly over SSH/terminal.

### Phase 4 — WebUI Interface
- [x] Add localhost-bound `tiny_http` embedded server in `synthcode-webui` (`/`, `/api/health`, `/api/voices`, `/api/events` SSE, `/api/audio/stream` 24 kHz PCM L16, `/api/command`, strict per-response nonce CSP, Host-header validation, optional bearer auth for remote bind, `EventHub` with barge-in audio flush).
- [x] Build zero-bundler embedded HTML/CSS/ES-module UI with Phonon voice catalog picker, provider/model pill, live `EventSource('/api/events')` timeline updates, prompt composer, and diff pane.
- **Exit criteria:** Single binary serves the WebUI with zero external runtime; live edits, diffs, approvals, subagents, and voice I/O work in-browser.

### Phase 5 — Native GUI Interface (GPUI + `gpui-kit`)
- [x] Build `synthcode-gui` workbench (`GuiWorkbenchState` reducer + `gpui_app.rs` under `--features gpui-kit` using `gpui-kit 1.2.0` + optional `gpui 0.3.0` `--features gpui-native`).
- [x] Add dockable sidebar/bottom-drawer/command-palette/voice-modal state, subagents tree, unified/split diff toggle, Phonon voice catalog, Moonshine STT state, and live PCM RMS amplitude meter.
- **Exit criteria:** Native GPU-accelerated desktop app launches fast, renders crisp diffs, handles approvals/undo/subagents, and supports full Phonon + Moonshine voice I/O without Electron.

### Phase 6 — Optional MCP & Hardening
- [x] Implement optional `synthcode-mcp` stdio JSON-RPC 2.0 client behind `--features mcp` (zero external SDK deps).
- [x] Add optional `voice-llamacpp` sidecar fallback for GGUF users (`LlamaTtsSidecar` invoking `llama-tts`).
- [x] Audit dependency tree (`cargo tree --workspace --duplicates --offline`): zero unwanted heavy runtime deps in default build; only 1 transitive duplicate (`webpki-roots v0.26.11` wrapping `v1.0.12` via `ureq v2.12.1`). All optional features (`tui`, `webui`, `gui`, `voice`, `voice-stt`, `audio-io`, `mcp`) compile cleanly with 0 warnings.

---

## 8. Key Verification & Quality Gates

- **Path & subagent safety tests:** Symlink escapes, `..` traversal, non-existent parent dirs, read-only enforcement, and subagent inability to escalate permissions or exceed `max_depth`/`max_subagents`.
- **Provider adapter tests:** Streaming SSE parsing, tool-call reassembly, cancellation, and error mapping across OpenAI, Anthropic, Ollama, `llama.cpp`, vLLM, and custom endpoints (via mock HTTP server).
- **Edit atomicity tests:** Multi-edit failures leave files untouched; interrupted writes never corrupt targets; `undo_edit` restores exact bytes (including untracked files).
- **Speech filter tests:** Snapshot tests verifying diffs, code blocks, hashes, long paths, and compiler errors normalize to concise spoken text.
- **Voice latency/STT/cancel tests:** Measure Phonon TTFA, verify catalog `.safetensors` checksum validation, verify Moonshine transcribes 16 kHz fixture WAVs, and confirm barge-in drains buffered audio without panics or deadlocks when no audio device exists.
- **Protocol parity tests:** Replay recorded `HarnessEvent` streams across CLI, TUI, WebUI, and GPUI state reducers to guarantee consistent behavior.
- **Dependency & size checks:** Track `cargo tree` count, cold build time, and stripped release binary size for `default`, `voice`, `voice-stt`, `webui`, `gui`, and `full` feature sets.

---

## 9. Locked-In Defaults

- **Default Phonon TTS Voice:** **`Zoey`** (English US, Female) from `gradium/phonon-voices`, with full catalog browsing and custom `.safetensors` support.
- **Default Moonshine STT Model:** **`moonshine-base`** (prioritizing accuracy on coding terms; `tiny` remains selectable).
- **Parallel Edit Subagents:** File-level write locks by default, with **opt-in `git worktree` isolation** for concurrent multi-file edits.
