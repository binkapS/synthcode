//! Minimal stdio JSON-RPC 2.0 MCP client (Apache-2.0).
//! Zero external SDK dependencies — newline-delimited JSON-RPC over child stdin/stdout.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("rpc error: {0}")]
    Rpc(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Value,
}

pub struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    pub fn spawn(command: &str, args: &[&str]) -> Result<Self, McpError> {
        let mut child = Command::new(command)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Rpc("failed to open child stdin".into()))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| McpError::Rpc("failed to open child stdout".into()))?,
        );
        Ok(Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        })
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
        let id = self.next_id;
        self.next_id += 1;
        let payload = build_jsonrpc_request(id, method, params);
        writeln!(self.stdin, "{payload}")?;
        self.stdin.flush()?;

        // Skip notifications / unrelated lines until we see the matching response id.
        loop {
            let mut line = String::new();
            let n = self.stdout.read_line(&mut line)?;
            if n == 0 {
                return Err(McpError::Rpc(format!(
                    "MCP server closed stdout waiting for response id {id}"
                )));
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            return parse_jsonrpc_response(&line);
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
}
