//! Zero-bundler embedded WebUI served over localhost `127.0.0.1` via `tiny_http` (Apache-2.0).
//!
//! No Node.js, no npm, no build step — HTML/CSS/ES modules are embedded directly in the binary.

use serde::Serialize;
use std::sync::{Arc, Mutex};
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
    :root { --bg: #0f1115; --panel: #171a21; --border: #262b36; --fg: #e6e9ef; --muted: #8b93a7; --accent: #7aa2f7; }
    * { box-sizing: border-box; }
    body { margin: 0; font: 14px/1.45 system-ui, sans-serif; background: var(--bg); color: var(--fg); height: 100vh; display: flex; flex-direction: column; }
    header { padding: 10px 16px; border-bottom: 1px solid var(--border); background: var(--panel); display: flex; gap: 12px; align-items: center; }
    main { flex: 1; display: grid; grid-template-columns: 240px 1fr 360px; min-height: 0; }
    section { border-right: 1px solid var(--border); padding: 12px; overflow: auto; }
    section:last-child { border-right: 0; }
    h3 { margin: 0 0 8px; font-size: 12px; text-transform: uppercase; letter-spacing: .06em; color: var(--muted); }
    select, input, textarea, button { background: #101318; color: var(--fg); border: 1px solid var(--border); border-radius: 6px; padding: 6px 8px; font: inherit; }
    button { cursor: pointer; background: var(--accent); color: #0b0d12; font-weight: 600; border: 0; }
    .pill { font-size: 12px; color: var(--muted); border: 1px solid var(--border); padding: 2px 8px; border-radius: 999px; }
    #voices { list-style: none; padding: 0; margin: 0; }
    #voices li { padding: 4px 6px; border-radius: 4px; cursor: pointer; }
    #voices li:hover { background: #202530; }
    #composer { display: flex; gap: 8px; margin-top: 12px; }
    #composer input { flex: 1; }
  </style>
</head>
<body>
  <header>
    <strong>synthcode</strong>
    <span class="pill" id="provider-pill">loading...</span>
    <span class="pill" id="voice-pill">voice: Zoey</span>
    <span class="pill">STT: moonshine-base</span>
  </header>
  <main>
    <section>
      <h3>Phonon Voices</h3>
      <ul id="voices"></ul>
    </section>
    <section>
      <h3>Task Timeline</h3>
      <div id="timeline">Ready.</div>
      <div id="composer">
        <input id="prompt" placeholder="Ask synthcode to edit code..." />
        <button id="send">Send</button>
      </div>
    </section>
    <section>
      <h3>Diffs & Subagents</h3>
      <pre id="diffs">No changes yet.</pre>
    </section>
  </main>
  <script type="module">
    const health = await fetch('/api/health').then(r => r.json());
    document.getElementById('provider-pill').textContent = `${health.provider}: ${health.model}`;
    document.getElementById('voice-pill').textContent = `voice: ${health.default_voice}`;
    const voices = await fetch('/api/voices').then(r => r.json());
    const ul = document.getElementById('voices');
    for (const v of voices) {
      const li = document.createElement('li');
      li.textContent = `${v.id} (${v.group})`;
      li.onclick = () => fetch('/api/command', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ type: 'select_voice', voice_id: v.id })
      });
      ul.appendChild(li);
    }
    document.getElementById('send').onclick = async () => {
      const input = document.getElementById('prompt');
      if (!input.value.trim()) return;
      await fetch('/api/command', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ type: 'submit_prompt', text: input.value, attachments: [], mode: null })
      });
      document.getElementById('timeline').textContent = `Queued: ${input.value}`;
      input.value = '';
    };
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

/// Runs the embedded WebUI HTTP server bound strictly to `127.0.0.1` by default.
pub fn serve_blocking(
    bind_addr: &str,
    cfg: Config,
    on_command: Arc<Mutex<Vec<HarnessCommand>>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let server = tiny_http::Server::http(bind_addr).map_err(|e| e.to_string())?;
    let health_json = serde_json::to_string(&health_payload(&cfg))?;
    let voices_json = serde_json::to_string(&catalog::builtin_voices())?;

    for mut req in server.incoming_requests() {
        let url = req.url().split('?').next().unwrap_or("/");
        match (req.method().as_str(), url) {
            ("GET", "/") | ("GET", "/index.html") => {
                let resp = tiny_http::Response::from_string(INDEX_HTML)
                    .with_header(
                        tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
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
            ("GET", "/api/events") => {
                let body = format_sse_event(&HarnessEvent::TurnStarted { turn_id: 0 });
                let resp = tiny_http::Response::from_string(body).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/event-stream"[..])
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
                let mut body = String::new();
                let _ = req.as_reader().read_to_string(&mut body);
                match serde_json::from_str::<HarnessCommand>(&body) {
                    Ok(cmd) => {
                        on_command.lock().expect("cmd queue").push(cmd);
                        let _ = req.respond(tiny_http::Response::from_string(r#"{"ok":true}"#));
                    }
                    Err(e) => {
                        let msg = format!(r#"{{"ok":false,"error":"{e}"}}"#);
                        let _ = req.respond(tiny_http::Response::from_string(msg).with_status_code(400));
                    }
                }
            }
            _ => {
                let _ = req.respond(tiny_http::Response::from_string("not found").with_status_code(404));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_and_embedded_html_are_valid() {
        let cfg = Config::default();
        let h = health_payload(&cfg);
        assert_eq!(h.status, "ok");
        assert_eq!(h.default_voice, "Zoey");
        assert_eq!(h.stt_model, "moonshine-base");
        assert!(h.voice_count >= 30);
        assert!(INDEX_HTML.contains("synthcode WebUI"));
        assert!(INDEX_HTML.contains("/api/voices"));
    }
}
