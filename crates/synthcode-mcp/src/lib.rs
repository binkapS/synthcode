//! Minimal stdio JSON-RPC 2.0 MCP client (Apache-2.0).
//! Zero external SDK dependencies — newline-delimited JSON-RPC over child stdin/stdout.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESULT_BYTES: usize = 256 * 1024;
const MAX_STDERR_BYTES: usize = 16 * 1024;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("rpc error: {0}")]
    Rpc(String),
    #[error("timeout waiting for MCP response id {0}")]
    Timeout(u64),
}

impl McpError {
    /// True when the error indicates the transport/child process is broken and
    /// the client should be considered dead (eligible for reconnect+retry).
    pub fn is_transport(&self) -> bool {
        match self {
            McpError::Io(_) => true,
            McpError::Rpc(msg) => {
                let m = msg.to_lowercase();
                m.contains("closed stdout")
                    || m.contains("broken pipe")
                    || m.contains("pipe")
                    || m.contains("connection reset")
            }
            McpError::Json(_) | McpError::Timeout(_) => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
}

impl McpToolInfo {
    /// Heuristic mutability classification for permission gating.
    /// Core should consult this (or `is_mutating_tool_name_desc`) before dispatch.
    pub fn is_mutating(&self) -> bool {
        is_mutating_tool_name_desc(&self.name, &self.description)
    }
}

/// Conservative heuristic: treat tools as mutating when name/description suggests side effects.
pub fn is_mutating_tool_name_desc(name: &str, description: &str) -> bool {
    let hay = format!("{} {}", name, description).to_lowercase();
    let mutating_markers = [
        "write", "edit", "delete", "remove", "create", "update", "patch", "apply",
        "set", "put", "post", "send", "exec", "run", "shell", "command", "install",
        "uninstall", "move", "rename", "mkdir", "rm", "git", "commit", "push",
        "upload", "publish", "deploy", "start", "stop", "kill", "restart",
    ];
    let read_only_markers = [
        "read", "get", "list", "search", "find", "show", "view", "describe",
        "status", "log", "diff", "inspect", "query", "fetch",
    ];
    let has_mutating = mutating_markers.iter().any(|m| contains_token(&hay, m));
    let has_read_only = read_only_markers.iter().any(|m| contains_token(&hay, m));
    if has_mutating {
        return true;
    }
    if has_read_only {
        return false;
    }
    // Unknown tools default to mutating so permission checks stay safe.
    true
}

fn contains_token(hay: &str, needle: &str) -> bool {
    hay.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|t| t == needle)
}

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout_rx: Receiver<std::io::Result<String>>,
    next_id: u64,
    stderr_tail: Arc<Mutex<VecDeque<u8>>>,
}

impl McpClient {
    pub fn spawn(command: &str, args: &[&str]) -> Result<Self, McpError> {
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Rpc("failed to open child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Rpc("failed to open child stdout".into()))?;
        let (tx, rx) = mpsc::channel::<std::io::Result<String>>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        });
        let stderr_tail: Arc<Mutex<VecDeque<u8>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            std::thread::spawn(move || drain_stderr(stderr, tail));
        }
        Ok(Self {
            child,
            stdin,
            stdout_rx: rx,
            next_id: 1,
            stderr_tail,
        })
    }

    /// Returns a bounded tail of recent stderr output for diagnostics.
    pub fn stderr_tail(&self) -> String {
        let mut buf = self.stderr_tail.lock().expect("stderr tail poisoned");
        String::from_utf8_lossy(buf.make_contiguous()).to_string()
    }

    /// Returns true when the child process is still running.
    pub fn is_alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => false,
            Err(_) => false,
        }
    }

    /// Performs the MCP `initialize` + `notifications/initialized` handshake.
    pub fn initialize(&mut self) -> Result<Value, McpError> {
        let res = self.call_raw(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "synthcode", "version": env!("CARGO_PKG_VERSION") }
            }),
        )?;
        let note = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        })
        .to_string();
        writeln!(self.stdin, "{note}")?;
        self.stdin.flush()?;
        Ok(res)
    }

    pub fn call_raw(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        self.call_raw_with_timeout(method, params, DEFAULT_CALL_TIMEOUT)
    }

    pub fn call_raw_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = build_jsonrpc_request(id, method, params);
        writeln!(self.stdin, "{payload}")?;
        self.stdin.flush()?;

        let started = Instant::now();
        // Read lines until we see the matching response id. Handle server-initiated
        // requests (method + id) by replying, and ignore server notifications.
        loop {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(McpError::Timeout(id));
            }
            let line = match self.stdout_rx.recv_timeout(remaining) {
                Ok(Ok(line)) => line,
                Ok(Err(e)) => return Err(McpError::Io(e)),
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(McpError::Timeout(id)),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(McpError::Rpc(format!(
                        "MCP server closed stdout waiting for response id {id}"
                    )));
                }
            };
            if line.is_empty() {
                return Err(McpError::Rpc(format!(
                    "MCP server closed stdout waiting for response id {id}"
                )));
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };

            if let Some(method_name) = v.get("method").and_then(Value::as_str) {
                // Server -> client request (has method and id): reply and continue.
                if let Some(req_id) = v.get("id") {
                    if !req_id.is_null() {
                        let reply = build_server_request_reply(method_name, req_id.clone());
                        writeln!(self.stdin, "{reply}")?;
                        self.stdin.flush()?;
                    }
                    // id missing/null with method is treated as notification-like; ignore.
                }
                // Notification (method, no id) or handled request: keep waiting.
                continue;
            }

            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            let result = parse_jsonrpc_response(&line)?;
            return Ok(cap_result_size(result, MAX_RESULT_BYTES));
        }
    }

    pub fn list_tools(&mut self) -> Result<Vec<McpToolInfo>, McpError> {
        let res = self.call_raw("tools/list", json!({}))?;
        let tools_val = res.get("tools").cloned().unwrap_or_else(|| json!([]));
        Ok(serde_json::from_value(tools_val)?)
    }

    pub fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value, McpError> {
        self.call_raw(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }

    pub fn call_tool_with_timeout(
        &mut self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        self.call_raw_with_timeout(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            timeout,
        )
    }
}

fn drain_stderr(mut stderr: impl Read, tail: Arc<Mutex<VecDeque<u8>>>) {
    let mut buf = [0u8; 1024];
    loop {
        match stderr.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut g = tail.lock().expect("stderr tail poisoned");
                for &b in &buf[..n] {
                    if g.len() == MAX_STDERR_BYTES {
                        g.pop_front();
                    }
                    g.push_back(b);
                }
            }
        }
    }
}

fn cap_result_size(value: Value, max_bytes: usize) -> Value {
    let s = value.to_string();
    if s.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    json!({
        "_truncated": true,
        "_bytes": s.len(),
        "preview": &s[..end],
    })
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn build_jsonrpc_request(id: u64, method: &str, params: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
    .to_string()
}

/// Builds a JSON-RPC reply for a server-initiated request. Preserves the
/// request id type (number/string) as received.
pub fn build_server_request_reply(method: &str, id: Value) -> String {
    match method {
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })
        .to_string(),
        "roots/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "roots": [] }
        })
        .to_string(),
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": "method not supported by synthcode"
            }
        })
        .to_string(),
    }
}

pub fn parse_jsonrpc_response(line: &str) -> Result<Value, McpError> {
    let v: Value = serde_json::from_str(line)?;
    if let Some(err) = v.get("error") {
        return Err(McpError::Rpc(err.to_string()));
    }
    Ok(v.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonrpc_request_and_response_roundtrip() {
        let req = build_jsonrpc_request(7, "tools/list", json!({}));
        let parsed: Value = serde_json::from_str(&req).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["method"], "tools/list");

        let ok =
            parse_jsonrpc_response(r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[]}}"#).unwrap();
        assert!(ok.get("tools").is_some());

        let err = parse_jsonrpc_response(r#"{"jsonrpc":"2.0","id":7,"error":{"code":-32601}}"#);
        assert!(matches!(err, Err(McpError::Rpc(_))));
    }

    #[test]
    fn caps_large_result() {
        let big = json!({"data": "x".repeat(1024)});
        let capped = cap_result_size(big, 128);
        assert_eq!(capped["_truncated"], true);
        assert!(capped["preview"].as_str().unwrap().len() <= 128);
    }

    #[test]
    fn classifies_mutating_tools() {
        assert!(is_mutating_tool_name_desc("write_file", "Write a file"));
        assert!(is_mutating_tool_name_desc("run_command", ""));
        assert!(!is_mutating_tool_name_desc("read_file", "Read a file"));
        assert!(!is_mutating_tool_name_desc("list_tools", "List available tools"));
        // unknown defaults to mutating
        assert!(is_mutating_tool_name_desc("frobnicate", ""));
    }

    #[test]
    fn server_request_reply_preserves_id_and_methods() {
        let ping: Value = serde_json::from_str(&build_server_request_reply("ping", json!(99))).unwrap();
        assert_eq!(ping["jsonrpc"], "2.0");
        assert_eq!(ping["id"], 99);
        assert_eq!(ping["result"], json!({}));
        assert!(ping.get("error").is_none());

        let roots: Value =
            serde_json::from_str(&build_server_request_reply("roots/list", json!("s1"))).unwrap();
        assert_eq!(roots["id"], "s1");
        assert_eq!(roots["result"], json!({"roots": []}));

        let unknown: Value =
            serde_json::from_str(&build_server_request_reply("nope/method", json!(7))).unwrap();
        assert_eq!(unknown["id"], 7);
        assert_eq!(unknown["error"]["code"], -32601);
        assert_eq!(unknown["error"]["message"], "method not supported by synthcode");
    }

    #[test]
    fn transport_error_detection() {
        assert!(McpError::Io(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "broken pipe")).is_transport());
        assert!(McpError::Rpc("MCP server closed stdout waiting for response id 1".into()).is_transport());
        assert!(McpError::Rpc("broken pipe".into()).is_transport());
        assert!(!McpError::Timeout(1).is_transport());
        assert!(!McpError::Rpc("some other rpc error".into()).is_transport());
    }

    #[cfg(unix)]
    #[test]
    fn handles_server_requests_notifications_and_response() {
        // Fake MCP server: responds to initialize, then for the next request it emits
        // a notification, a ping request, a roots/list request (string id), an unknown
        // request, waits for our replies (echoed to stderr), then returns the real response.
        let script = r#"
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fake","version":"1"}}}'
read line
read line
printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/progress","params":{"x":1}}'
printf '%s\n' '{"jsonrpc":"2.0","id":99,"method":"ping","params":{}}'
read reply1
printf 'REPLY1:%s\n' "$reply1" >&2
printf '%s\n' '{"jsonrpc":"2.0","id":"s1","method":"roots/list","params":{}}'
read reply2
printf 'REPLY2:%s\n' "$reply2" >&2
printf '%s\n' '{"jsonrpc":"2.0","id":100,"method":"something/else"}'
read reply3
printf 'REPLY3:%s\n' "$reply3" >&2
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"ok":true}}'
"#;
        let mut client = McpClient::spawn("sh", &["-c", script]).expect("spawn fake mcp");
        let init = client.initialize().expect("init");
        assert_eq!(init["protocolVersion"], "2024-11-05");
        let res = client
            .call_raw_with_timeout("tools/list", json!({}), Duration::from_secs(5))
            .expect("call should complete despite server requests");
        assert_eq!(res["ok"], true);
        // Give stderr drain a moment to capture replies.
        std::thread::sleep(Duration::from_millis(50));
        let err = client.stderr_tail();
        assert!(err.contains("REPLY1:"), "stderr tail: {err}");
        assert!(err.contains(r#""id":99"#), "stderr tail: {err}");
        assert!(err.contains(r#""result":{}"#), "stderr tail: {err}");
        assert!(err.contains("REPLY2:"), "stderr tail: {err}");
        assert!(err.contains(r#""id":"s1""#), "stderr tail: {err}");
        assert!(err.contains(r#""roots":[]"#), "stderr tail: {err}");
        assert!(err.contains("REPLY3:"), "stderr tail: {err}");
        assert!(err.contains(r#""code":-32601"#), "stderr tail: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn is_alive_detects_exited_child() {
        let mut client = McpClient::spawn("sh", &["-c", "exit 0"]).expect("spawn");
        // wait for exit
        std::thread::sleep(Duration::from_millis(50));
        assert!(!client.is_alive());
    }
}
