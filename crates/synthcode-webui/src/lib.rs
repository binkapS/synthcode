//! Zero-bundler embedded WebUI served over localhost `127.0.0.1` via `tiny_http` (Apache-2.0).
//!
//! Features:
//! - Persistent streaming SSE endpoint (`GET /api/events`)
//! - Live 24 kHz PCM mono audio endpoint (`GET /api/audio/stream`) with Web Audio API playback
//! - Workspace file listing (`GET /api/files`), health (`GET /api/health`), voices (`GET /api/voices`)
//! - Per-process session token CSRF guard on `POST /api/command`
//! - Provider/mode controls, approval cards, Undo, Stop, and Phonon voice picker

use serde::Serialize;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use synthcode_channels::{HarnessCommand, HarnessEvent};
use synthcode_config::Config;
use synthcode_voice::catalog;

pub const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width,initial-scale=1" />
  <title>synthcode WebUI</title>
  <style>
    :root { --bg: #0f1115; --panel: #171a21; --border: #262b36; --fg: #e6e9ef; --muted: #8b93a7; --accent: #7aa2f7; --ok: #9ece6a; --err: #f7768e; }
    * { box-sizing: border-box; }
    body { margin: 0; font: 14px/1.45 system-ui, sans-serif; background: var(--bg); color: var(--fg); height: 100vh; display: flex; flex-direction: column; }
    header { padding: 10px 16px; border-bottom: 1px solid var(--border); background: var(--panel); display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
    main { flex: 1; display: grid; grid-template-columns: 240px 1fr 380px; min-height: 0; }
    section { border-right: 1px solid var(--border); padding: 12px; overflow: auto; display: flex; flex-direction: column; gap: 10px; }
    section:last-child { border-right: 0; }
    h3 { margin: 0; font-size: 11px; text-transform: uppercase; letter-spacing: .06em; color: var(--muted); }
    select, input, button { background: #101318; color: var(--fg); border: 1px solid var(--border); border-radius: 6px; padding: 5px 8px; font: inherit; }
    button { cursor: pointer; background: var(--accent); color: #0b0d12; font-weight: 600; border: 0; }
    button.secondary { background: #202530; color: var(--fg); }
    button.danger { background: var(--err); color: #0b0d12; }
    .pill { font-size: 12px; color: var(--muted); border: 1px solid var(--border); padding: 2px 8px; border-radius: 999px; }
    ul.list { list-style: none; padding: 0; margin: 0; font-size: 13px; }
    ul.list li { padding: 3px 6px; border-radius: 4px; cursor: pointer; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    ul.list li:hover { background: #202530; }
    #timeline { flex: 1; white-space: pre-wrap; font-family: ui-monospace, monospace; font-size: 13px; overflow: auto; }
    #diffs { flex: 1; white-space: pre-wrap; font-family: ui-monospace, monospace; font-size: 12px; margin: 0; overflow: auto; }
    #composer { display: flex; gap: 8px; }
    #composer input { flex: 1; }
    #approval { border: 1px solid var(--accent); border-radius: 8px; padding: 10px; background: #121620; display: none; gap: 8px; flex-direction: column; }
  </style>
</head>
<body>
  <header>
    <strong>synthcode</strong>
    <select id="provider">
      <option value="ollama">ollama</option>
      <option value="llamacpp">llamacpp</option>
      <option value="vllm">vllm</option>
      <option value="openai">openai</option>
      <option value="anthropic">anthropic</option>
    </select>
    <select id="mode">
      <option value="ask">ask</option>
      <option value="read-only">read-only</option>
      <option value="auto-edit">auto-edit</option>
      <option value="trusted">trusted</option>
    </select>
    <span class="pill" id="provider-pill">loading...</span>
    <span class="pill" id="voice-pill">voice: Zoey</span>
    <button class="secondary" id="undo-btn">Undo</button>
    <button class="danger" id="stop-btn">Stop</button>
    <button class="secondary" id="audio-btn">Enable Audio</button>
  </header>
  <main>
    <section>
      <h3>Workspace Files</h3>
      <ul class="list" id="files"></ul>
      <h3>Phonon Voices</h3>
      <ul class="list" id="voices"></ul>
    </section>
    <section>
      <h3>Task Timeline</h3>
      <div id="approval">
        <strong id="approval-reason">Approval required</strong>
        <pre id="approval-preview" style="margin:0;white-space:pre-wrap;font-size:12px;"></pre>
        <div style="display:flex;gap:8px;">
          <button id="approve-once">Allow Once</button>
          <button class="danger" id="approve-deny">Deny</button>
        </div>
      </div>
      <div id="timeline">Ready.</div>
      <div id="composer">
        <input id="prompt" placeholder="Ask synthcode to edit code..." />
        <button id="send">Send</button>
      </div>
    </section>
    <section>
      <h3>Diffs & Subagents</h3>
      <pre id="diffs">No changes yet.</pre>
      <h3>Subagents</h3>
      <ul class="list" id="subagents"></ul>
    </section>
  </main>
  <script type="module">
    const TOKEN = "__SYNTHCODE_TOKEN__";
    const sendCmd = (payload) => fetch('/api/command', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Synthcode-Token': TOKEN },
      body: JSON.stringify(payload)
    });

    const health = await fetch('/api/health').then(r => r.json());
    document.getElementById('provider').value = health.provider;
    document.getElementById('provider-pill').textContent = `${health.provider}: ${health.model}`;
    document.getElementById('voice-pill').textContent = `voice: ${health.default_voice}`;

    document.getElementById('provider').onchange = (e) => sendCmd({ type: 'set_provider', provider_id: e.target.value, model: null });
    document.getElementById('mode').onchange = (e) => sendCmd({ type: 'set_mode', mode: e.target.value });
    document.getElementById('undo-btn').onclick = () => sendCmd({ type: 'undo', scope: 'last-edit' });
    document.getElementById('stop-btn').onclick = () => { sendCmd({ type: 'cancel_turn' }); sendCmd({ type: 'stop_speech' }); };

    const files = await fetch('/api/files').then(r => r.json());
    const ful = document.getElementById('files');
    for (const f of files) {
      const li = document.createElement('li');
      li.textContent = f;
      li.onclick = () => { document.getElementById('prompt').value += ` @${f}`; };
      ful.appendChild(li);
    }

    const voices = await fetch('/api/voices').then(r => r.json());
    const vul = document.getElementById('voices');
    for (const v of voices) {
      const li = document.createElement('li');
      li.textContent = `${v.id} (${v.group})`;
      li.onclick = () => sendCmd({ type: 'select_voice', voice_id: v.id });
      vul.appendChild(li);
    }

    let pendingCallId = null;
    const approvalBox = document.getElementById('approval');
    document.getElementById('approve-once').onclick = () => {
      if (!pendingCallId) return;
      sendCmd({ type: 'approve_tool_call', call_id: pendingCallId, decision: { kind: 'allow_once' } });
      pendingCallId = null; approvalBox.style.display = 'none';
    };
    document.getElementById('approve-deny').onclick = () => {
      if (!pendingCallId) return;
      sendCmd({ type: 'approve_tool_call', call_id: pendingCallId, decision: { kind: 'deny', reason: 'denied in webui' } });
      pendingCallId = null; approvalBox.style.display = 'none';
    };

    const timeline = document.getElementById('timeline');
    const diffs = document.getElementById('diffs');
    const subagents = document.getElementById('subagents');
    const es = new EventSource('/api/events');
    es.onmessage = (ev) => {
      try {
        const msg = JSON.parse(ev.data);
        if (msg.type === 'token_delta') {
          timeline.textContent += msg.text;
        } else if (msg.type === 'diff_updated') {
          diffs.textContent = msg.unified_diff;
        } else if (msg.type === 'tool_requested') {
          timeline.textContent += `\n[tool] ${msg.tool}: ${msg.summary}\n`;
        } else if (msg.type === 'tool_completed') {
          timeline.textContent += `[${msg.ok ? 'ok' : 'err'}] ${msg.output_summary}\n`;
        } else if (msg.type === 'approval_required') {
          pendingCallId = msg.call_id;
          document.getElementById('approval-reason').textContent = msg.reason;
          document.getElementById('approval-preview').textContent = msg.preview;
          approvalBox.style.display = 'flex';
        } else if (msg.type === 'subagent_event') {
          const li = document.createElement('li');
          li.textContent = `${msg.subagent_id} (${msg.role}): ${msg.status} - ${msg.summary}`;
          subagents.appendChild(li);
        } else if (msg.type === 'voice_state' && msg.voice_id) {
          document.getElementById('voice-pill').textContent = `voice: ${msg.voice_id} (${msg.status})`;
        } else if (msg.type === 'error') {
          timeline.textContent += `\n[error] ${msg.message}\n`;
        }
      } catch (_) {}
    };

    let audioCtx = null;
    document.getElementById('audio-btn').onclick = async () => {
      audioCtx = new (window.AudioContext || window.webkitAudioContext)({ sampleRate: 24000 });
      document.getElementById('audio-btn').textContent = 'Audio On';
      setInterval(async () => {
        if (!audioCtx) return;
        const buf = await fetch('/api/audio/stream').then(r => r.arrayBuffer());
        if (buf.byteLength < 2) return;
        const pcm = new Int16Array(buf);
        const ab = audioCtx.createBuffer(1, pcm.length, 24000);
        const ch = ab.getChannelData(0);
        for (let i = 0; i < pcm.length; i++) ch[i] = pcm[i] / 32768.0;
        const src = audioCtx.createBufferSource();
        src.buffer = ab;
        src.connect(audioCtx.destination);
        src.start();
      }, 200);
    };

    const submit = async () => {
      const input = document.getElementById('prompt');
      if (!input.value.trim()) return;
      timeline.textContent += `\n> ${input.value}\n`;
      await sendCmd({ type: 'submit_prompt', text: input.value, attachments: [], mode: null });
      input.value = '';
    };
    document.getElementById('send').onclick = submit;
    document.getElementById('prompt').onkeydown = (e) => { if (e.key === 'Enter') submit(); };
  </script>
</body>
</html>
"#;

#[derive(Debug, Clone, Serialize)]
pub struct HealthPayload {
    pub status: &'static str,
    pub provider: String,
    pub model: String,
    pub default_voice: String,
    pub stt_model: String,
    pub voice_count: usize,
}

#[derive(Default)]
struct HubInner {
    next_seq: u64,
    events: VecDeque<(u64, HarnessEvent)>,
    diffs: std::collections::BTreeMap<String, String>,
    audio_pcm: VecDeque<i16>,
}

/// Shared broadcast event ring buffer & PCM audio hub feeding persistent `/api/events` (SSE),
/// `/api/diff?path=...`, and `/api/audio/stream`. Multiple SSE clients each receive every event
/// independently using their own cursor.
#[derive(Clone, Default)]
pub struct EventHub {
    inner: Arc<(Mutex<HubInner>, Condvar)>,
}

impl EventHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_seq(&self) -> u64 {
        let (lock, _) = &*self.inner;
        lock.lock().expect("event hub poisoned").next_seq
    }

    pub fn push_event(&self, event: HarnessEvent) {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        if let HarnessEvent::AudioChunk { pcm_i16, .. } = &event {
            guard.audio_pcm.extend(pcm_i16.iter().copied());
            while guard.audio_pcm.len() > 24_000 * 5 {
                guard.audio_pcm.pop_front();
            }
            // Do not duplicate large raw PCM arrays into the JSON SSE stream.
            return;
        }
        if let HarnessEvent::DiffUpdated { path, unified_diff } = &event {
            guard.diffs.insert(path.clone(), unified_diff.clone());
        }
        let seq = guard.next_seq;
        guard.next_seq += 1;
        guard.events.push_back((seq, event));
        while guard.events.len() > 512 {
            guard.events.pop_front();
        }
        cvar.notify_all();
    }

    pub fn get_diff(&self, path: &str) -> Option<String> {
        let (lock, _) = &*self.inner;
        lock.lock().expect("event hub poisoned").diffs.get(path).cloned()
    }

    /// Reads all events with sequence >= `cursor` without destroying them for other clients.
    pub fn read_sse_from(&self, cursor: &mut u64) -> String {
        let (lock, _) = &*self.inner;
        let guard = lock.lock().expect("event hub poisoned");
        let mut out = String::new();
        for (seq, ev) in &guard.events {
            if *seq >= *cursor {
                out.push_str(&format_sse_event_with_id(*seq, ev));
                *cursor = seq + 1;
            }
        }
        out
    }

    pub fn drain_sse(&self) -> String {
        let mut cursor = 0u64;
        self.read_sse_from(&mut cursor)
    }

    pub fn wait_sse_from(&self, cursor: &mut u64, timeout: Duration) -> String {
        let (lock, cvar) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        if guard.events.back().is_none_or(|(seq, _)| *seq < *cursor) {
            let (g, _) = cvar
                .wait_timeout(guard, timeout)
                .expect("event hub poisoned");
            guard = g;
        }
        let mut out = String::new();
        for (seq, ev) in &guard.events {
            if *seq >= *cursor {
                out.push_str(&format_sse_event_with_id(*seq, ev));
                *cursor = seq + 1;
            }
        }
        out
    }

    pub fn drain_pcm_le_bytes(&self) -> Vec<u8> {
        let (lock, _) = &*self.inner;
        let mut guard = lock.lock().expect("event hub poisoned");
        let mut bytes = Vec::with_capacity(guard.audio_pcm.len() * 2);
        while let Some(sample) = guard.audio_pcm.pop_front() {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    pub fn flush_audio(&self) {
        let (lock, _) = &*self.inner;
        lock.lock().expect("event hub poisoned").audio_pcm.clear();
    }
}

/// Streaming `Read` adapter that keeps `GET /api/events` open as a persistent broadcast SSE stream.
struct SseStreamReader {
    hub: EventHub,
    cursor: u64,
    pending: Vec<u8>,
    offset: usize,
}

impl Read for SseStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.offset >= self.pending.len() {
            let chunk = self.hub.wait_sse_from(&mut self.cursor, Duration::from_secs(15));
            self.pending = if chunk.is_empty() {
                b": keep-alive\n\n".to_vec()
            } else {
                chunk.into_bytes()
            };
            self.offset = 0;
        }
        let n = (self.pending.len() - self.offset).min(buf.len());
        buf[..n].copy_from_slice(&self.pending[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
}

pub fn health_payload(cfg: &Config) -> HealthPayload {
    let resolved = cfg.resolve_provider(None, None).ok();
    HealthPayload {
        status: "ok",
        provider: resolved
            .as_ref()
            .map(|r| r.id.clone())
            .unwrap_or_else(|| cfg.provider.default.clone()),
        model: resolved.map(|r| r.model).unwrap_or_default(),
        default_voice: cfg.voice.default_voice.clone(),
        stt_model: cfg.voice.stt_model.clone(),
        voice_count: catalog::builtin_voices().len(),
    }
}

pub fn format_sse_event(event: &HarnessEvent) -> String {
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    format!("data: {payload}\n\n")
}

pub fn format_sse_event_with_id(seq: u64, event: &HarnessEvent) -> String {
    let payload = serde_json::to_string(event).unwrap_or_else(|_| "{}".to_string());
    format!("id: {seq}\ndata: {payload}\n\n")
}

fn generate_session_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("sc-{nanos:x}-{:x}", std::process::id())
}

fn is_loopback_origin(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let host = if authority.starts_with('[') {
        authority.split(']').next().map(|h| format!("{h}]")).unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or("").to_string()
    };
    matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

fn list_workspace_files() -> Vec<String> {
    let Ok(cwd) = std::env::current_dir() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    fn walk(root: &std::path::Path, dir: &std::path::Path, depth: usize, out: &mut Vec<String>) {
        if depth > 3 || out.len() >= 150 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if matches!(name.as_str(), ".git" | "target" | "node_modules") {
                continue;
            }
            if p.is_dir() {
                walk(root, &p, depth + 1, out);
            } else if let Ok(rel) = p.strip_prefix(root) {
                out.push(rel.to_string_lossy().to_string());
            }
        }
    }
    walk(&cwd, &cwd, 0, &mut out);
    out.sort();
    out
}

/// Runs the embedded WebUI HTTP server bound strictly to `127.0.0.1` by default.
/// Flips `cancel_flag` immediately on `CancelTurn` without waiting for the worker thread.
/// When `bearer_token` is `Some`, every API endpoint requires `Authorization: Bearer <token>`
/// (or `?token=<token>` for `EventSource` / audio).
pub fn serve_blocking(
    bind_addr: &str,
    cfg: Config,
    hub: EventHub,
    on_command: Arc<Mutex<Vec<HarnessCommand>>>,
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    bearer_token: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let server = tiny_http::Server::http(bind_addr).map_err(|e| e.to_string())?;
    let token = generate_session_token();
    let html_with_token = INDEX_HTML.replace("__SYNTHCODE_TOKEN__", &token);
    let health_json = serde_json::to_string(&health_payload(&cfg))?;
    let voices_dir = synthcode_voice::cache::VoicePaths::default_locations().voices_dir;
    let voices_json = serde_json::to_string(&catalog::list_catalog(&voices_dir))?;

    for mut req in server.incoming_requests() {
        let raw_url = req.url().to_string();
        let (url, query) = raw_url
            .split_once('?')
            .unwrap_or((raw_url.as_str(), ""));

        // Enforce bearer token on all API routes when remote auth is enabled.
        if let Some(expected) = &bearer_token
            && url.starts_with("/api/")
        {
            let header_ok = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("Authorization"))
                .is_some_and(|h| {
                    h.value
                        .as_str()
                        .strip_prefix("Bearer ")
                        .is_some_and(|t| t == expected)
                });
            let query_ok = query
                .split('&')
                .any(|kv| kv.strip_prefix("token=").is_some_and(|t| t == expected));
            if !header_ok && !query_ok {
                let _ = req.respond(
                    tiny_http::Response::from_string(r#"{"ok":false,"error":"unauthorized"}"#)
                        .with_status_code(401),
                );
                continue;
            }
        }

        match (req.method().as_str(), url) {
            ("GET", "/") | ("GET", "/index.html") => {
                let resp = tiny_http::Response::from_string(html_with_token.clone())
                    .with_header(
                        tiny_http::Header::from_bytes(
                            &b"Content-Type"[..],
                            &b"text/html; charset=utf-8"[..],
                        )
                        .unwrap(),
                    )
                    .with_header(
                        tiny_http::Header::from_bytes(
                            &b"Content-Security-Policy"[..],
                            &b"default-src 'self' 'unsafe-inline'"[..],
                        )
                        .unwrap(),
                    );
                let _ = req.respond(resp);
            }
            ("GET", "/api/health") => {
                let resp = tiny_http::Response::from_string(health_json.clone()).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("GET", "/api/files") => {
                let files_json =
                    serde_json::to_string(&list_workspace_files()).unwrap_or_else(|_| "[]".into());
                let resp = tiny_http::Response::from_string(files_json).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("GET", "/api/diff") => {
                let path = query
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("path="))
                    .unwrap_or("");
                match hub.get_diff(path) {
                    Some(d) => {
                        let resp = tiny_http::Response::from_string(d).with_header(
                            tiny_http::Header::from_bytes(
                                &b"Content-Type"[..],
                                &b"text/plain; charset=utf-8"[..],
                            )
                            .unwrap(),
                        );
                        let _ = req.respond(resp);
                    }
                    None => {
                        let _ = req.respond(
                            tiny_http::Response::from_string("diff not found").with_status_code(404),
                        );
                    }
                }
            }
            ("GET", "/api/events") => {
                let start_cursor = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Last-Event-ID"))
                    .and_then(|h| h.value.as_str().parse::<u64>().ok())
                    .map(|id| id.saturating_add(1))
                    .unwrap_or(0);
                let reader = SseStreamReader {
                    hub: hub.clone(),
                    cursor: start_cursor,
                    pending: Vec::new(),
                    offset: 0,
                };
                let _ = std::thread::Builder::new()
                    .name("synthcode-sse-client".to_string())
                    .spawn(move || {
                        let resp = tiny_http::Response::new(
                            tiny_http::StatusCode(200),
                            vec![
                                tiny_http::Header::from_bytes(
                                    &b"Content-Type"[..],
                                    &b"text/event-stream"[..],
                                )
                                .unwrap(),
                                tiny_http::Header::from_bytes(
                                    &b"Cache-Control"[..],
                                    &b"no-cache"[..],
                                )
                                .unwrap(),
                            ],
                            reader,
                            None,
                            None,
                        );
                        let _ = req.respond(resp);
                    });
            }
            ("GET", "/api/audio/stream") => {
                let pcm = hub.drain_pcm_le_bytes();
                let resp = tiny_http::Response::from_data(pcm).with_header(
                    tiny_http::Header::from_bytes(
                        &b"Content-Type"[..],
                        &b"audio/L16; rate=24000; channels=1"[..],
                    )
                    .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("GET", "/api/voices") => {
                let resp = tiny_http::Response::from_string(voices_json.clone()).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .unwrap(),
                );
                let _ = req.respond(resp);
            }
            ("POST", "/api/command") => {
                let origin_ok = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Origin"))
                    .is_none_or(|h| is_loopback_origin(h.value.as_str()));
                if !origin_ok {
                    let _ = req.respond(
                        tiny_http::Response::from_string(r#"{"ok":false,"error":"origin rejected"}"#)
                            .with_status_code(403),
                    );
                    continue;
                }
                let supplied = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("X-Synthcode-Token"))
                    .map(|h| h.value.as_str());
                if supplied != Some(token.as_str()) {
                    let _ = req.respond(
                        tiny_http::Response::from_string(r#"{"ok":false,"error":"invalid token"}"#)
                            .with_status_code(403),
                    );
                    continue;
                }
                let mut body = String::new();
                let _ = req.as_reader().take(256 * 1024).read_to_string(&mut body);
                match serde_json::from_str::<HarnessCommand>(&body) {
                    Ok(cmd) => {
                        if matches!(cmd, HarnessCommand::CancelTurn) {
                            cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
                            hub.flush_audio();
                        } else if matches!(cmd, HarnessCommand::StopSpeech) {
                            hub.flush_audio();
                        }
                        on_command.lock().expect("cmd queue").push(cmd);
                        let _ = req.respond(tiny_http::Response::from_string(r#"{"ok":true}"#));
                    }
                    Err(e) => {
                        let msg = serde_json::json!({
                            "ok": false,
                            "error": e.to_string(),
                        })
                        .to_string();
                        let _ = req
                            .respond(tiny_http::Response::from_string(msg).with_status_code(400));
                    }
                }
            }
            _ => {
                let _ = req
                    .respond(tiny_http::Response::from_string("not found").with_status_code(404));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_sse_and_audio_hub_work() {
        let cfg = Config::default();
        let h = health_payload(&cfg);
        assert_eq!(h.status, "ok");
        assert_eq!(h.default_voice, "Zoey");
        assert_eq!(h.stt_model, "moonshine-base");
        assert!(h.voice_count >= 30);
        assert!(INDEX_HTML.contains("EventSource('/api/events')"));
        assert!(INDEX_HTML.contains("X-Synthcode-Token"));

        let hub = EventHub::new();
        hub.push_event(HarnessEvent::TokenDelta {
            turn_id: 1,
            text: "hi".into(),
        });
        hub.push_event(HarnessEvent::AudioChunk {
            seq: 1,
            sample_rate: 24_000,
            pcm_i16: vec![1, -1],
        });
        let sse = hub.drain_sse();
        assert!(sse.contains("token_delta"));
        assert!(!sse.contains("audio_chunk"));
        assert_eq!(hub.drain_pcm_le_bytes().len(), 4);

        // Broadcast: two independent SSE clients each receive every event.
        let mut c1 = 0u64;
        let mut c2 = 0u64;
        assert!(hub.read_sse_from(&mut c1).contains("token_delta"));
        assert!(hub.read_sse_from(&mut c2).contains("token_delta"));
        assert!(hub.read_sse_from(&mut c1).is_empty());
        assert!(is_loopback_origin("http://127.0.0.1:7878"));
        assert!(is_loopback_origin("http://localhost:7878"));
        assert!(!is_loopback_origin("http://localhost.evil.com"));
        assert!(!is_loopback_origin("http://127.0.0.1.evil.com"));
    }
}
