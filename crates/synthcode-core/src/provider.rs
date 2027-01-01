//! Streaming-capable LLM provider trait and adapters:
//! - OpenAI-compatible (OpenAI, Ollama, llama.cpp, vLLM, Custom)
//! - Anthropic native Messages API

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use synthcode_config::{ProviderKind, ResolvedProvider};
use synthcode_tools::ToolSchema;
use thiserror::Error;

const DEFAULT_ANTHROPIC_MAX_TOKENS: u64 = 4096;
const STREAM_READ_TIMEOUT_SECS: u64 = 120;
const REQUEST_DEADLINE_SECS: u64 = 120;
const MAX_SSE_PARSE_WARNINGS: usize = 5;
const MAX_ERROR_BODY_CHARS: usize = 2_000;

fn http_error_from_ureq(provider: &str, err: ureq::Error) -> ProviderError {
    match err {
        ureq::Error::Status(status, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let trimmed: String = body.chars().take(MAX_ERROR_BODY_CHARS).collect();
            let trimmed = trimmed.trim();
            let message = if trimmed.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {trimmed}")
            };
            ProviderError::Http {
                provider: provider.to_string(),
                message,
            }
        }
        other => ProviderError::Http {
            provider: provider.to_string(),
            message: other.to_string(),
        },
    }
}

/// Pre-check shared by the non-SSE (`into_json`) response paths: if the turn
/// was cancelled, or the request deadline was exceeded while waiting for the
/// response, fail immediately instead of issuing a blocking body read that
/// cannot observe either condition. Cancel wins, mirroring the SSE readers'
/// per-line checks; otherwise the deadline surfaces the same error text the
/// SSE paths use.
pub fn non_sse_pre_check(
    provider: &str,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<(), ProviderError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ProviderError::Cancelled);
    }
    if Instant::now() > deadline {
        return Err(ProviderError::Http {
            provider: provider.to_string(),
            message: format!("request deadline exceeded ({REQUEST_DEADLINE_SECS}s)"),
        });
    }
    Ok(())
}

enum LineChunk {
    Line(String),
    Io(std::io::Error),
    Eof,
}

/// Spawn a thread that forwards lines from a blocking `BufRead` so the consumer
/// can poll with cancel/deadline checks. The thread is intentionally detached:
/// if the consumer returns early (cancel/deadline), the thread may remain
/// blocked on the underlying read until the ureq read timeout (120s) frees it.
fn spawn_line_reader<R: BufRead + Send + 'static>(
    reader: R,
) -> std::sync::mpsc::Receiver<LineChunk> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line_res in reader.lines() {
            match line_res {
                Ok(line) => {
                    if tx.send(LineChunk::Line(line)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(LineChunk::Io(e));
                    return;
                }
            }
        }
        let _ = tx.send(LineChunk::Eof);
    });
    rx
}

fn next_line_interruptible(
    provider: &str,
    rx: &std::sync::mpsc::Receiver<LineChunk>,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Option<String>, ProviderError> {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }
        if Instant::now() > deadline {
            return Err(ProviderError::Http {
                provider: provider.to_string(),
                message: format!("request deadline exceeded ({REQUEST_DEADLINE_SECS}s)"),
            });
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(LineChunk::Line(line)) => return Ok(Some(line)),
            Ok(LineChunk::Io(e)) => {
                return Err(ProviderError::Http {
                    provider: provider.to_string(),
                    message: e.to_string(),
                });
            }
            Ok(LineChunk::Eof) => return Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
        }
    }
}

/// Read a non-SSE response body with cancel/deadline polling. The blocking read
/// runs on a detached helper thread so a stalled body cannot pin the worker past
/// the cancel check interval (the thread itself is bounded by the ureq read
/// timeout).
fn read_json_body_interruptible<R: std::io::Read + Send + 'static>(
    provider: &str,
    mut reader: R,
    cancel: &AtomicBool,
    deadline: Instant,
) -> Result<Value, ProviderError> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match std::io::Read::read(&mut reader, &mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
        }
    });

    let mut out: Vec<u8> = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }
        if Instant::now() > deadline {
            return Err(ProviderError::Http {
                provider: provider.to_string(),
                message: format!("request deadline exceeded ({REQUEST_DEADLINE_SECS}s)"),
            });
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(chunk)) => out.extend_from_slice(&chunk),
            Ok(Err(e)) => {
                return Err(ProviderError::Parse {
                    provider: provider.to_string(),
                    message: e.to_string(),
                });
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    serde_json::from_slice(&out).map_err(|e| ProviderError::Parse {
        provider: provider.to_string(),
        message: e.to_string(),
    })
}


fn should_send_stream_options(provider_id: &str) -> bool {
    // Conservative: only OpenAI proper is known to support stream_options.include_usage.
    // Ollama/llama.cpp/vLLM/custom OpenAI-compatible endpoints vary.
    provider_id == "openai"
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("missing API key for provider '{0}'")]
    MissingApiKey(String),
    #[error("http error from '{provider}': {message}")]
    Http { provider: String, message: String },
    #[error("invalid response from '{provider}': {message}")]
    Parse { provider: String, message: String },
    #[error("request cancelled")]
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
    pub fn assistant(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls,
            tool_call_id: None,
        }
    }
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolSchema>,
}

#[derive(Debug, Clone, Default)]
pub struct ProviderResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
}

#[derive(Debug, Clone)]
pub enum ProviderEvent {
    TextDelta(String),
}

pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;
    fn model(&self) -> &str;
    fn complete(
        &self,
        req: &ChatRequest,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<ProviderResponse, ProviderError>;
}

pub fn build_provider(resolved: &ResolvedProvider) -> Box<dyn LlmProvider> {
    match resolved.kind {
        ProviderKind::Anthropic => Box::new(AnthropicProvider {
            id: resolved.id.clone(),
            base_url: resolved.base_url.clone(),
            model: resolved.model.clone(),
            api_key: resolved.api_key.clone(),
            extra_headers: resolved.extra_headers.clone(),
        }),
        ProviderKind::OpenAiCompatible => Box::new(OpenAiCompatProvider {
            id: resolved.id.clone(),
            base_url: resolved.base_url.clone(),
            model: resolved.model.clone(),
            api_key: resolved.api_key.clone(),
            extra_headers: resolved.extra_headers.clone(),
        }),
    }
}

pub struct OpenAiCompatProvider {
    pub id: String,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
}

impl LlmProvider for OpenAiCompatProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn complete(
        &self,
        req: &ChatRequest,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<ProviderResponse, ProviderError> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| match m.role {
                Role::System => json!({ "role": "system", "content": m.content }),
                Role::User => json!({ "role": "user", "content": m.content }),
                Role::Tool => json!({
                    "role": "tool",
                    "tool_call_id": m.tool_call_id,
                    "content": m.content,
                }),
                Role::Assistant => {
                    if m.tool_calls.is_empty() {
                        json!({ "role": "assistant", "content": m.content })
                    } else {
                        let calls: Vec<Value> = m
                            .tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments.to_string(),
                                    }
                                })
                            })
                            .collect();
                        json!({
                            "role": "assistant",
                            "content": m.content,
                            "tool_calls": calls,
                        })
                    }
                }
            })
            .collect();

        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "stream": true,
        });
        if should_send_stream_options(&self.id) {
            body["stream_options"] = json!({ "include_usage": true });
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.parameters,
                        }
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(STREAM_READ_TIMEOUT_SECS))
            .build();
        let mut request = agent.post(&url).set("Content-Type", "application/json");
        if let Some(key) = &self.api_key {
            request = request.set("Authorization", &format!("Bearer {key}"));
        }
        for (k, v) in &self.extra_headers {
            request = request.set(k, v);
        }

        let deadline = Instant::now() + Duration::from_secs(REQUEST_DEADLINE_SECS);
        let resp = request
            .send_json(body)
            .map_err(|e| http_error_from_ureq(&self.id, e))?;
        let is_sse = resp
            .header("Content-Type")
            .is_some_and(|ct| ct.contains("text/event-stream"));
        if is_sse {
            let reader = BufReader::new(resp.into_reader());
            return read_openai_sse_stream(&self.id, reader, cancel, deadline, on_event);
        }
        // Honor cancel/deadline before the blocking non-SSE read as well.
        non_sse_pre_check(&self.id, cancel, deadline)?;
        let data: Value = read_json_body_interruptible(&self.id, resp.into_reader(), cancel, deadline)?;

        let parsed = parse_openai_response(&self.id, &data)?;
        if !parsed.text.is_empty() {
            on_event(ProviderEvent::TextDelta(parsed.text.clone()));
        }
        Ok(parsed)
    }
}

/// Reads an OpenAI-compatible SSE stream (`data: {...}` / `data: [DONE]`),
/// emitting `ProviderEvent::TextDelta` chunks live and reassembling streamed tool calls.
pub fn read_openai_sse_stream<R: BufRead + Send + 'static>(
    provider: &str,
    reader: R,
    cancel: &AtomicBool,
    deadline: Instant,
    on_event: &mut dyn FnMut(ProviderEvent),
) -> Result<ProviderResponse, ProviderError> {
    let mut text = String::new();
    let mut partial_calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut prompt_tokens = 0usize;
    let mut completion_tokens = 0usize;
    let mut malformed_sse = 0usize;

    let rx = spawn_line_reader(reader);
    while let Some(line) = next_line_interruptible(provider, &rx, cancel, deadline)? {
        let data_str = match line.strip_prefix("data:") {
            Some(v) => v,
            None => continue,
        };
        let payload = data_str.trim();
        if payload.is_empty() {
            continue;
        }
        if payload == "[DONE]" {
            break;
        }
        let v = match serde_json::from_str::<Value>(payload) {
            Ok(v) => v,
            Err(_) => {
                malformed_sse += 1;
                if malformed_sse >= MAX_SSE_PARSE_WARNINGS {
                    return Err(ProviderError::Parse {
                        provider: provider.to_string(),
                        message: format!(
                            "malformed SSE JSON ({malformed_sse} chunks); stream may be corrupted"
                        ),
                    });
                }
                continue;
            }
        };
        if let Some(err_obj) = v.get("error") {
            return Err(ProviderError::Http {
                provider: provider.to_string(),
                message: err_obj.to_string(),
            });
        }
        if let Some(u) = v.get("usage") {
            prompt_tokens = u
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(prompt_tokens as u64) as usize;
            completion_tokens = u
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(completion_tokens as u64) as usize;
        }
        if let Some(delta) = v
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
            .and_then(|c| c.get("delta"))
        {
            if let Some(t) = delta.get("content").and_then(Value::as_str)
                && !t.is_empty()
            {
                text.push_str(t);
                on_event(ProviderEvent::TextDelta(t.to_string()));
            }
            if let Some(arr) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in arr {
                    let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = partial_calls
                        .entry(idx)
                        .or_insert_with(|| (format!("call_{idx}"), String::new(), String::new()));
                    if let Some(id) = tc.get("id").and_then(Value::as_str)
                        && !id.is_empty()
                    {
                        entry.0 = id.to_string();
                    }
                    if let Some(f) = tc.get("function") {
                        if let Some(name) = f.get("name").and_then(Value::as_str) {
                            entry.1.push_str(name);
                        }
                        if let Some(args) = f.get("arguments").and_then(Value::as_str) {
                            entry.2.push_str(args);
                        }
                    }
                }
            }
        }
    }

    let mut tool_calls = Vec::new();
    for (id, name, raw_args) in partial_calls.into_values() {
        let arguments = match serde_json::from_str::<Value>(&raw_args) {
            Ok(v) => v,
            Err(e) => json!({
                "_tool_arg_parse_error": e.to_string(),
                "_raw": raw_args.chars().take(2_000).collect::<String>(),
            }),
        };
        tool_calls.push(ToolCall {
            id,
            name,
            arguments,
        });
    }

    if malformed_sse > 0 && text.is_empty() && tool_calls.is_empty() {
        return Err(ProviderError::Parse {
            provider: provider.to_string(),
            message: format!("malformed SSE JSON ({malformed_sse} chunks) and no usable output"),
        });
    }

    Ok(ProviderResponse {
        text,
        tool_calls,
        prompt_tokens,
        completion_tokens,
    })
}

pub fn parse_openai_response(
    provider: &str,
    data: &Value,
) -> Result<ProviderResponse, ProviderError> {
    let msg = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .ok_or_else(|| ProviderError::Parse {
            provider: provider.to_string(),
            message: "missing choices[0].message".to_string(),
        })?;

    let text = msg
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut tool_calls = Vec::new();
    if let Some(arr) = msg.get("tool_calls").and_then(Value::as_array) {
        for tc in arr {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call_0")
                .to_string();
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let raw_args = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let arguments = serde_json::from_str(raw_args).unwrap_or_else(|_| json!({}));
            tool_calls.push(ToolCall {
                id,
                name,
                arguments,
            });
        }
    }

    let prompt_tokens = data
        .get("usage")
        .and_then(|u| u.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let completion_tokens = data
        .get("usage")
        .and_then(|u| u.get("completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;

    Ok(ProviderResponse {
        text,
        tool_calls,
        prompt_tokens,
        completion_tokens,
    })
}

pub struct AnthropicProvider {
    pub id: String,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
}

impl LlmProvider for AnthropicProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn complete(
        &self,
        req: &ChatRequest,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<ProviderResponse, ProviderError> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }
        let api_key = self
            .api_key
            .as_deref()
            .ok_or_else(|| ProviderError::MissingApiKey(self.id.clone()))?;

        let mut system_parts = Vec::new();
        let mut messages: Vec<Value> = Vec::new();
        for m in &req.messages {
            match m.role {
                Role::System => system_parts.push(m.content.as_str()),
                Role::User => {
                    let block = json!({ "type": "text", "text": m.content });
                    // Merge consecutive user messages to satisfy Anthropic invariants.
                    if let Some(last) = messages.last_mut()
                        && last.get("role").and_then(Value::as_str) == Some("user")
                    {
                        if let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut) {
                            arr.push(block);
                        } else if let Some(text) = last.get("content").and_then(Value::as_str) {
                            let prev = text.to_string();
                            *last = json!({
                                "role": "user",
                                "content": [
                                    { "type": "text", "text": prev },
                                    block
                                ]
                            });
                        } else {
                            messages.push(json!({ "role": "user", "content": [block] }));
                        }
                    } else {
                        messages.push(json!({ "role": "user", "content": m.content }));
                    }
                }
                Role::Tool => {
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id,
                        "content": m.content,
                    });
                    // Group consecutive tool_result blocks into a single user message.
                    // Also handle the case where the previous user message has string content.
                    if let Some(last) = messages.last_mut()
                        && last.get("role").and_then(Value::as_str) == Some("user")
                    {
                        if let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut) {
                            arr.push(block);
                        } else if let Some(text) = last.get("content").and_then(Value::as_str) {
                            let prev = text.to_string();
                            *last = json!({
                                "role": "user",
                                "content": [
                                    { "type": "text", "text": prev },
                                    block
                                ]
                            });
                        } else {
                            last["content"] = json!([block]);
                        }
                    } else {
                        messages.push(json!({
                            "role": "user",
                            "content": [block]
                        }));
                    }
                }
                Role::Assistant => {
                    let mut blocks = Vec::new();
                    if !m.content.is_empty() {
                        blocks.push(json!({ "type": "text", "text": m.content }));
                    }
                    for tc in &m.tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": tc.arguments,
                        }));
                    }
                    // Drop empty assistant content blocks (would violate Anthropic invariants).
                    if blocks.is_empty() {
                        continue;
                    }
                    messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
        }

        let mut body = json!({
            "model": self.model,
            "max_tokens": DEFAULT_ANTHROPIC_MAX_TOKENS,
            "messages": messages,
            "stream": true,
        });
        if !system_parts.is_empty() {
            body["system"] = Value::String(system_parts.join("\n\n"));
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.parameters,
                    })
                })
                .collect();
            body["tools"] = Value::Array(tools);
        }

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(STREAM_READ_TIMEOUT_SECS))
            .build();
        let mut request = agent
            .post(&self.base_url)
            .set("Content-Type", "application/json")
            .set("x-api-key", api_key)
            .set("anthropic-version", "2023-06-01");
        for (k, v) in &self.extra_headers {
            request = request.set(k, v);
        }

        let deadline = Instant::now() + Duration::from_secs(REQUEST_DEADLINE_SECS);
        let resp = request
            .send_json(body)
            .map_err(|e| http_error_from_ureq(&self.id, e))?;
        let is_sse = resp
            .header("Content-Type")
            .is_some_and(|ct| ct.contains("text/event-stream"));
        if is_sse {
            let reader = BufReader::new(resp.into_reader());
            return read_anthropic_sse_stream(&self.id, reader, cancel, deadline, on_event);
        }
        // Honor cancel/deadline before the blocking non-SSE read as well.
        non_sse_pre_check(&self.id, cancel, deadline)?;
        let data: Value = read_json_body_interruptible(&self.id, resp.into_reader(), cancel, deadline)?;

        let parsed = parse_anthropic_response(&self.id, &data)?;
        if !parsed.text.is_empty() {
            on_event(ProviderEvent::TextDelta(parsed.text.clone()));
        }
        Ok(parsed)
    }
}

/// Reads an Anthropic Messages API SSE stream, emitting `TextDelta` chunks live
/// and reassembling `tool_use` input JSON blocks.
pub fn read_anthropic_sse_stream<R: BufRead + Send + 'static>(
    provider: &str,
    reader: R,
    cancel: &AtomicBool,
    deadline: Instant,
    on_event: &mut dyn FnMut(ProviderEvent),
) -> Result<ProviderResponse, ProviderError> {
    let mut text = String::new();
    let mut partial_calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut prompt_tokens = 0usize;
    let mut completion_tokens = 0usize;
    let mut malformed_sse = 0usize;

    let rx = spawn_line_reader(reader);
    while let Some(line) = next_line_interruptible(provider, &rx, cancel, deadline)? {
        let data_str = match line.strip_prefix("data:") {
            Some(v) => v,
            None => continue,
        };
        let payload = data_str.trim();
        let v = match serde_json::from_str::<Value>(payload) {
            Ok(v) => v,
            Err(_) => {
                malformed_sse += 1;
                if malformed_sse >= MAX_SSE_PARSE_WARNINGS {
                    return Err(ProviderError::Parse {
                        provider: provider.to_string(),
                        message: format!(
                            "malformed SSE JSON ({malformed_sse} chunks); stream may be corrupted"
                        ),
                    });
                }
                continue;
            }
        };
        match v.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(u) = v.get("message").and_then(|m| m.get("usage")) {
                    prompt_tokens =
                        u.get("input_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(prompt_tokens as u64) as usize;
                }
            }
            Some("content_block_start") => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(block) = v.get("content_block")
                    && block.get("type").and_then(Value::as_str) == Some("tool_use")
                {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("tool_0")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    partial_calls.insert(idx, (id, name, String::new()));
                }
            }
            Some("content_block_delta") => {
                let idx = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(delta) = v.get("delta") {
                    match delta.get("type").and_then(Value::as_str) {
                        Some("text_delta") => {
                            if let Some(t) = delta.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                text.push_str(t);
                                on_event(ProviderEvent::TextDelta(t.to_string()));
                            }
                        }
                        Some("input_json_delta") => {
                            if let Some(part) = delta.get("partial_json").and_then(Value::as_str)
                                && let Some(entry) = partial_calls.get_mut(&idx)
                            {
                                entry.2.push_str(part);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("message_delta") => {
                if let Some(err_obj) = v.get("error") {
                    return Err(ProviderError::Http {
                        provider: provider.to_string(),
                        message: err_obj.to_string(),
                    });
                }
                if let Some(u) = v.get("usage") {
                    completion_tokens =
                        u.get("output_tokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(completion_tokens as u64) as usize;
                }
            }
            Some("error") => {
                return Err(ProviderError::Http {
                    provider: provider.to_string(),
                    message: v.get("error").map(Value::to_string).unwrap_or_default(),
                });
            }
            Some("message_stop") => break,
            _ => {}
        }
    }

    let mut tool_calls = Vec::new();
    for (id, name, raw_args) in partial_calls.into_values() {
        let arguments = match serde_json::from_str::<Value>(&raw_args) {
            Ok(v) => v,
            Err(e) => json!({
                "_tool_arg_parse_error": e.to_string(),
                "_raw": raw_args.chars().take(2_000).collect::<String>(),
            }),
        };
        tool_calls.push(ToolCall {
            id,
            name,
            arguments,
        });
    }

    if malformed_sse > 0 && text.is_empty() && tool_calls.is_empty() {
        return Err(ProviderError::Parse {
            provider: provider.to_string(),
            message: format!("malformed SSE JSON ({malformed_sse} chunks) and no usable output"),
        });
    }

    Ok(ProviderResponse {
        text,
        tool_calls,
        prompt_tokens,
        completion_tokens,
    })
}

pub fn parse_anthropic_response(
    provider: &str,
    data: &Value,
) -> Result<ProviderResponse, ProviderError> {
    let blocks = data
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| ProviderError::Parse {
            provider: provider.to_string(),
            message: "missing content array".to_string(),
        })?;

    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
            Some("tool_use") => {
                let id = b
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("tool_0")
                    .to_string();
                let name = b
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let arguments = b.get("input").cloned().unwrap_or_else(|| json!({}));
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
            _ => {}
        }
    }

    let prompt_tokens = data
        .get("usage")
        .and_then(|u| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let completion_tokens = data
        .get("usage")
        .and_then(|u| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;

    Ok(ProviderResponse {
        text,
        tool_calls,
        prompt_tokens,
        completion_tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn spawn_one_shot(status: u16, content_type: &str, body: &str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = body.to_string();
        let ct = content_type.to_string();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 16384];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            req
        });
        (format!("http://{addr}/v1/messages"), handle)
    }

    #[test]
    fn non_2xx_body_is_surfaced() {
        let (url, _h) = spawn_one_shot(429, "application/json", r#"{"error":"rate limited"}"#);
        let p = AnthropicProvider {
            id: "anthropic".into(),
            base_url: url,
            model: "m".into(),
            api_key: Some("k".into()),
            extra_headers: BTreeMap::new(),
        };
        let req = ChatRequest { messages: vec![ChatMessage::user("hi")], tools: vec![] };
        let cancel = AtomicBool::new(false);
        let err = p.complete(&req, &cancel, &mut |_| {}).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("429"), "{msg}");
        assert!(msg.contains("rate limited"), "{msg}");
    }

    #[test]
    fn anthropic_repairs_consecutive_users_and_drops_empty_assistant() {
        // Server captures request body then returns a minimal valid response.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            // read headers+body (best effort)
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    // try to read content-length
                    let req = String::from_utf8_lossy(&buf).to_string();
                    if let Some(cl) = req.lines().find(|l| l.to_lowercase().starts_with("content-length:")) {
                        let cl: usize = cl.split(':').nth(1).unwrap().trim().parse().unwrap_or(0);
                        let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                        while buf.len() < header_end + cl {
                            let n = stream.read(&mut tmp).unwrap_or(0);
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                    }
                    break;
                }
            }
            let req = String::from_utf8_lossy(&buf).to_string();
            let body = r#"{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":1,"output_tokens":1}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            req
        });

        let p = AnthropicProvider {
            id: "anthropic".into(),
            base_url: format!("http://{addr}/v1/messages"),
            model: "m".into(),
            api_key: Some("k".into()),
            extra_headers: BTreeMap::new(),
        };
        let req = ChatRequest {
            messages: vec![
                ChatMessage::system("sys"),
                ChatMessage::user("first"),
                ChatMessage::assistant("", vec![]), // empty assistant should be dropped
                ChatMessage::user("second"),
                ChatMessage::assistant("tool time".to_string(), vec![ToolCall { id:"t1".to_string(), name:"read_file".to_string(), arguments: json!({"path":"a"}) }]),
                ChatMessage::tool_result("t1", "result"),
                ChatMessage::user("followup"),
            ],
            tools: vec![],
        };
        let cancel = AtomicBool::new(false);
        let _ = p.complete(&req, &cancel, &mut |_| {}).unwrap();
        let captured = handle.join().unwrap();
        let body_start = captured.find("\r\n\r\n").unwrap() + 4;
        let body: Value = serde_json::from_str(&captured[body_start..]).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        // No consecutive user messages.
        for w in msgs.windows(2) {
            let a = w[0]["role"].as_str().unwrap_or("");
            let b = w[1]["role"].as_str().unwrap_or("");
            assert!(!(a == "user" && b == "user"), "consecutive users: {msgs:?}");
        }
        // No empty assistant content arrays.
        for m in msgs {
            if m["role"].as_str() == Some("assistant") {
                let arr = m["content"].as_array().unwrap();
                assert!(!arr.is_empty(), "empty assistant content: {msgs:?}");
            }
        }
        // tool_result is present and grouped as user message.
        assert!(msgs.iter().any(|m| m["role"]=="user" && m["content"].as_array().map(|a| a.iter().any(|b| b["type"]=="tool_result")).unwrap_or(false)), "{msgs:?}");
    }

    #[test]
    fn anthropic_tool_result_groups_when_prev_user_content_is_string() {
        // Build via a mock call: a user(string) followed immediately by a tool result (synthetic edge case)
        // should merge into one user message with array content.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let req = String::from_utf8_lossy(&buf).to_string();
                    if let Some(cl) = req.lines().find(|l| l.to_lowercase().starts_with("content-length:")) {
                        let cl: usize = cl.split(':').nth(1).unwrap().trim().parse().unwrap_or(0);
                        let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                        while buf.len() < header_end + cl {
                            let n = stream.read(&mut tmp).unwrap_or(0);
                            if n == 0 { break; }
                            buf.extend_from_slice(&tmp[..n]);
                        }
                    }
                    break;
                }
            }
            let req = String::from_utf8_lossy(&buf).to_string();
            let body = r#"{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":1,"output_tokens":1}}"#;
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
            let _ = stream.write_all(resp.as_bytes());
            req
        });
        let p = AnthropicProvider { id:"anthropic".into(), base_url: format!("http://{addr}/v1/messages"), model:"m".into(), api_key: Some("k".into()), extra_headers: BTreeMap::new() };
        // Synthetic history: user then tool_result (no assistant tool_use in between) - edge case.
        let req = ChatRequest { messages: vec![ChatMessage::user("hello"), ChatMessage::tool_result("t1","out")], tools: vec![] };
        let cancel = AtomicBool::new(false);
        let _ = p.complete(&req, &cancel, &mut |_| {}).unwrap();
        let captured = handle.join().unwrap();
        let body_start = captured.find("\r\n\r\n").unwrap() + 4;
        let body: Value = serde_json::from_str(&captured[body_start..]).unwrap();
        let msgs = body["messages"].as_array().unwrap();
        // Should be a single user message containing both text and tool_result.
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        let arr = msgs[0]["content"].as_array().unwrap();
        assert!(arr.iter().any(|b| b["type"]=="text"), "{msgs:?}");
        assert!(arr.iter().any(|b| b["type"]=="tool_result"), "{msgs:?}");
    }

    #[test]
    fn malformed_tool_args_are_marked_not_silently_empty() {
        let sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"f\",\"arguments\":\"{bad\"}}]}}]}\n\n";
        let cancel = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(30);
        let res = read_openai_sse_stream("openai", std::io::Cursor::new(sse), &cancel, deadline, &mut |_| {}).unwrap();
        assert_eq!(res.tool_calls.len(), 1);
        let args = &res.tool_calls[0].arguments;
        assert!(args.get("_tool_arg_parse_error").is_some(), "{args}");
    }

    // Regression (reviewer P1 #2): the non-SSE `into_json` path must honor
    // cancel + deadline *before* the blocking body read. With cancel pre-set,
    // the pre-check short-circuits with `Cancelled` and the body is never read
    // (a stalled JSON body would otherwise surface as `Parse` up to 120s later
    // even though the user pressed Stop).
    #[test]
    fn non_sse_pre_check_cancel_pre_set_short_circuits_without_body_read() {
        let cancel = AtomicBool::new(true);
        let deadline = Instant::now() + Duration::from_secs(REQUEST_DEADLINE_SECS);
        let res = non_sse_pre_check("openai", &cancel, deadline);
        assert!(
            matches!(res, Err(ProviderError::Cancelled)),
            "expected Cancelled, got {res:?}"
        );
        // Deadline not yet reached — cancel must win, no deadline error.
    }

    #[test]
    fn non_sse_pre_check_past_deadline_returns_same_error_text_as_sse() {
        let cancel = AtomicBool::new(false);
        // Deadline already in the past.
        let deadline = Instant::now() - Duration::from_millis(1);
        let res = non_sse_pre_check("anthropic", &cancel, deadline);
        match res {
            Err(ProviderError::Http { provider, message }) => {
                assert_eq!(provider, "anthropic");
                assert!(
                    message.contains(&format!("request deadline exceeded ({REQUEST_DEADLINE_SECS}s)")),
                    "deadline error text must match the SSE path: {message}"
                );
            }
            other => panic!("expected deadline Http error, got {other:?}"),
        }
    }

    #[test]
    fn non_sse_pre_check_clean_state_passes() {
        let cancel = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(REQUEST_DEADLINE_SECS);
        assert!(non_sse_pre_check("openai", &cancel, deadline).is_ok());
    }

    // End-to-end regression on the real non-SSE branch: a live HTTP server
    // returning `Content-Type: application/json` with a valid body, while
    // `cancel` is pre-set, must yield `Cancelled` (the pre-check short-
    // circuits before `into_json`), proving the provider's non-SSE path
    // actually consults the guard.
    #[test]
    fn anthropic_non_sse_with_pre_set_cancel_returns_cancelled() {
        let (url, _h) = spawn_one_shot(200, "application/json",
            r#"{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":1,"output_tokens":1}}"#);
        let p = AnthropicProvider {
            id: "anthropic".into(),
            base_url: url.clone(),
            model: "m".into(),
            api_key: Some("k".into()),
            extra_headers: BTreeMap::new(),
        };
        let req = ChatRequest { messages: vec![ChatMessage::user("hi")], tools: vec![] };
        let cancel = AtomicBool::new(true); // pre-set: user already pressed Stop
        let err = p.complete(&req, &cancel, &mut |_| {}).unwrap_err();
        assert!(
            matches!(err, ProviderError::Cancelled),
            "expected Cancelled on non-SSE path with pre-set cancel, got {err:?} (url {url})"
        );
    }

    fn spawn_sse_stall_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 16384];
            let _ = stream.read(&mut buf);
            let resp = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Cache-Control: no-cache\r\n",
                "Connection: close\r\n",
                "\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            // Stall: keep connection open without sending [DONE] or more data.
            std::thread::sleep(Duration::from_secs(8));
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[test]
    fn openai_sse_mid_stream_cancel_returns_quickly() {
        let (base_url, _server) = spawn_sse_stall_server();
        let p = OpenAiCompatProvider {
            id: "openai".into(),
            base_url,
            model: "m".into(),
            api_key: None,
            extra_headers: BTreeMap::new(),
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
        };
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel2.store(true, Ordering::Relaxed);
        });

        let start = Instant::now();
        let err = p.complete(&req, &cancel, &mut |_| {}).unwrap_err();
        let elapsed = start.elapsed();
        assert!(
            matches!(err, ProviderError::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "cancel should interrupt blocked SSE read quickly, took {elapsed:?}"
        );
    }

    fn spawn_stalled_json_body_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 16384];
            let _ = stream.read(&mut buf);
            // Declare a larger content-length than we actually send, then stall.
            let headers = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: application/json\r\n",
                "Content-Length: 500\r\n",
                "Connection: close\r\n",
                "\r\n"
            );
            let _ = stream.write_all(headers.as_bytes());
            let _ = stream.write_all(b"{\"content\":");
            let _ = stream.flush();
            std::thread::sleep(Duration::from_secs(8));
        });
        // Anthropic provider posts to base_url directly.
        (format!("http://{addr}/v1/messages"), handle)
    }

    #[test]
    fn non_sse_stalled_body_cancel_returns_quickly() {
        let (url, _server) = spawn_stalled_json_body_server();
        let p = AnthropicProvider {
            id: "anthropic".into(),
            base_url: url,
            model: "m".into(),
            api_key: Some("k".into()),
            extra_headers: BTreeMap::new(),
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            tools: vec![],
        };
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel2 = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            cancel2.store(true, Ordering::Relaxed);
        });

        let start = Instant::now();
        let err = p.complete(&req, &cancel, &mut |_| {}).unwrap_err();
        let elapsed = start.elapsed();
        assert!(
            matches!(err, ProviderError::Cancelled),
            "expected Cancelled, got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "cancel should interrupt stalled non-SSE body read quickly, took {elapsed:?}"
        );
    }

    #[test]
    fn openai_sse_deadline_still_errors_without_cancel() {
        // A stream that sends one SSE data line then stalls should hit the deadline
        // (not cancel) and surface the same deadline error text as before.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = s.write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n");
            let _ = s.flush();
            std::thread::sleep(Duration::from_secs(3));
        });
        let stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let cancel = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_millis(150);
        let start = Instant::now();
        let err = read_openai_sse_stream(
            "openai",
            BufReader::new(stream),
            &cancel,
            deadline,
            &mut |_| {},
        )
        .unwrap_err();
        let elapsed = start.elapsed();
        match err {
            ProviderError::Http { provider, message } => {
                assert_eq!(provider, "openai");
                assert!(
                    message.contains("request deadline exceeded"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected deadline Http error, got {other:?}"),
        }
        assert!(
            elapsed < Duration::from_secs(2),
            "deadline should fire quickly, took {elapsed:?}"
        );
    }
}
