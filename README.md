# synthcode

Minimal-dependency **Rust** code-editing agent harness with local voice I/O, subagents, multi-provider LLM support, and thin **CLI, TUI, WebUI, and GPUI (`gpui-kit`)** interfaces over one shared event/command protocol.

Licensed under **Apache-2.0**.

## Highlights

- **Code Editing First:** Workspace path confinement (symlink-safe), atomic writes, unified diff `apply_patch`, exact-match `edit_file`, pre-edit undo snapshots (works on untracked files), read-only `git_ops`, and bounded directory/code search.
- **Subagents:** `spawn_subagent`, `send_to_subagent`, `list_subagents`, and `stop_subagent` with isolated context, permission capping, depth/concurrency limits, file-level write locks by default, and **opt-in `git worktree` isolation**.
- **LLM Providers:**
  - **OpenAI** (`OPENAI_API_KEY` or `SYNTHCODE_API_KEY`)
  - **Anthropic** native Messages API (`ANTHROPIC_API_KEY` or `SYNTHCODE_API_KEY`)
  - **Local:** Ollama (`127.0.0.1:11434/v1`), `llama.cpp` (`127.0.0.1:8080/v1`), vLLM (`127.0.0.1:8000/v1`) — no key needed
  - **Custom** OpenAI-compatible endpoints (`[provider.custom.<name>]`)
  - **Inline key** via config file (`api_key = "sk-…"`) or in the GUI provider modal / TUI input (`provider_id/model/api_key`)
- **Local Voice I/O:**
  - **TTS:** [`gradium/phonon-31m-en`](https://huggingface.co/gradium/phonon-31m-en) via pure-Rust `ptts` (`--features phonon-native`), plus optional `llama-tts` GGUF sidecar and browsable [`gradium/phonon-voices`](https://huggingface.co/gradium/phonon-voices) catalog (**default: `Zoey`**).
  - **STT:** **Moonshine** ONNX (`moonshine-rs`, **default: `moonshine-base`**) with pure-Rust 16 kHz resampler, energy VAD, and instant `BargeInController` cancellation.
  - **Code-Aware Speech Filter:** Collapses fenced code blocks, raw diffs, hashes, URLs, and deep paths into concise spoken summaries.
- **Multiple Frontends, One Protocol:**
  - **CLI** (`synthcode-cli`) — headless, scriptable, JSON event output, session resume, voice catalog/download.
  - **TUI** (`synthcode-tui`) — **Broadsheet** light warm-paper terminal workbench: `TuiState` reducer + optional `ratatui`/`crossterm` renderer with masthead/context strip, wide INDEX rail, editorial timeline, Proofs/Makers/Voices/Keybook pages, pinned sign-off approval band, real cursor-aware prompt editing, bounded previews, and follow/pause scrolling.
  - **WebUI** (`synthcode-webui`) — embedded single-binary `tiny_http` server (zero Node.js/npm/bundler), SSE `/api/events`, 24 kHz PCM `/api/audio/stream`, local-session CSRF/origin checks, strict per-response nonce CSP, Host-header validation, optional bearer token for remote bind.
  - **GUI** (`synthcode-gui`) — **Atelier** native **GPUI / `gpui-kit`** desktop workbench: dark ink spine with numbered sections, warm paper reading column, real multiline composer, structured timeline, unified/split diff proofing, scoped modals (approval, command palette, provider/session), and real voice/STT controls.
- **Optional MCP:** Minimal zero-SDK stdio JSON-RPC 2.0 client (`synthcode-mcp`).

## Workspace Layout

```text
synthcode/
├── Cargo.toml                  # Workspace root & feature matrix
├── docs/PLAN.md                # Full architecture & phase checklist
└── crates/
    ├── synthcode-config/       # Layered TOML + env config & provider resolution
    ├── synthcode-channels/     # Shared HarnessCommand / HarnessEvent protocol
    ├── synthcode-tools/        # Code-editing tools, apply_patch, undo snapshots, locks
    ├── synthcode-core/         # Agent loop, LLM providers, subagents, JSONL sessions
    ├── synthcode-voice/        # Phonon TTS + catalog + Moonshine STT + audio utils
    ├── synthcode-cli/          # CLI frontend
    ├── synthcode-tui/          # Terminal UI frontend
    ├── synthcode-webui/        # Zero-bundler embedded WebUI
    ├── synthcode-gui/          # GPUI / gpui-kit native desktop GUI
    └── synthcode-mcp/          # Minimal stdio JSON-RPC MCP client
```

## Quick Start

```bash
# Build & run all offline unit tests
cargo test --workspace --offline

# Show effective provider, voice, and subagent defaults
cargo run -- config

# Browse built-in Phonon English voice catalog (US / UK / Character)
cargo run -- voice list --group us

# Download gradium/phonon-31m-en + default voice (Zoey)
cargo run -- voice download --voice Zoey

# Run a prompt against your configured provider
cargo run -- --provider ollama "summarize Cargo.toml"
```

## Provider & API Key Setup

Three ways to configure a provider, in order of precedence:

1. **Inline key in config file** — set `api_key` in `~/.config/synthcode/config.toml`:
   ```toml
   [provider.openai]
   base_url = "https://api.openai.com/v1"
   model    = "gpt-5"
   api_key  = "sk-…"          # inline key; no env var needed
   ```
2. **Environment variable** — `SYNTHCODE_API_KEY` overrides the key for the
   default provider at runtime; per-provider env vars (`OPENAI_API_KEY`,
   `ANTHROPIC_API_KEY`, etc.) still work as before.
3. **UI / CLI** — the GUI provider modal and TUI `Ctrl+L` input accept an
   optional inline key: `provider_id/model/api_key`. The key applies for the
   current session only and is never persisted.

To switch the active provider without touching config:
```bash
export SYNTHCODE_PROVIDER=openai
export SYNTHCODE_MODEL=gpt-5
export SYNTHCODE_API_KEY=sk-…   # or OPENAI_API_KEY
```

## Optional Cargo Features

| Crate | Feature | Purpose |
|---|---|---|
| `synthcode` | `tui`, `webui`, `gui`, `voice`, `mcp`, `full` | Enable optional workspace crates |
| `synthcode-voice` | `phonon-native` | Native pure-Rust `ptts` Phonon TTS inference |
| `synthcode-voice` | `moonshine-rs` | Local Moonshine ONNX Runtime STT |
| `synthcode-voice` | `cpal` | Live audio device discovery/I/O *(Linux requires `libasound2-dev`)* |
| `synthcode-tui` | `terminal` | Live `ratatui` + `crossterm` rendering |
| `synthcode-gui` | `gpui-kit` | Native `gpui-kit` desktop workbench |
| `synthcode-gui` | `gpui-native` | Direct `gpui` 0.3.0 dependency gate |

## Architecture & Roadmap

See [docs/PLAN.md](docs/PLAN.md) for the complete architecture, dependency audit, and phase-by-phase progress checklist.

## License

Apache-2.0 — see [LICENSE](LICENSE).
