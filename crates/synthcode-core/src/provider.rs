//! Streaming-capable LLM provider trait and adapters:
//! - OpenAI-compatible (OpenAI, Ollama, llama.cpp, vLLM, Custom)
//! - Anthropic native Messages API

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::sync::atomic::AtomicBool;
use synthcode_config::{ProviderKind, ResolvedProvider};
use synthcode_tools::ToolSchema;
use thiserror::Error;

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
            "stream_options": { "include_usage": true },
        });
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
            .timeout_connect(std::time::Duration::from_secs(15))
            .timeout_read(std::time::Duration::from_secs(120))
            .build();
        let mut request = agent.post(&url).set("Content-Type", "application/json");
        if let Some(key) = &self.api_key {
            request = request.set("Authorization", &format!("Bearer {key}"));
        }
        for (k, v) in &self.extra_headers {
            request = request.set(k, v);
        }

        let resp = request.send_json(body).map_err(|e| ProviderError::Http {
            provider: self.id.clone(),
            message: e.to_string(),
        })?;
        let is_sse = resp
            .header("Content-Type")
            .is_some_and(|ct| ct.contains("text/event-stream"));
        if is_sse {
            let reader = BufReader::new(resp.into_reader());
            return read_openai_sse_stream(&self.id, reader, cancel, on_event);
        }
        let data: Value = resp.into_json().map_err(|e| ProviderError::Parse {
            provider: self.id.clone(),
            message: e.to_string(),
        })?;

        let parsed = parse_openai_response(&self.id, &data)?;
        if !parsed.text.is_empty() {
            on_event(ProviderEvent::TextDelta(parsed.text.clone()));
        }
        Ok(parsed)
    }
}

/// Reads an OpenAI-compatible SSE stream (`data: {...}` / `data: [DONE]`),
/// emitting `ProviderEvent::TextDelta` chunks live and reassembling streamed tool calls.
pub fn read_openai_sse_stream<R: BufRead>(
    provider: &str,
    reader: R,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(ProviderEvent),
) -> Result<ProviderResponse, ProviderError> {
    let mut text = String::new();
    let mut partial_calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut prompt_tokens = 0usize;
    let mut completion_tokens = 0usize;

    for line_res in reader.lines() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }
        let line = line_res.map_err(|e| ProviderError::Http {
            provider: provider.to_string(),
            message: e.to_string(),
        })?;
        let Some(data_str) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = data_str.trim();
        if payload.is_empty() {
            continue;
        }
        if payload == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(payload) else {
            continue;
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

    let tool_calls = partial_calls
        .into_values()
        .map(|(id, name, raw_args)| ToolCall {
            id,
            name,
            arguments: serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({})),
        })
        .collect();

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
                Role::User => messages.push(json!({ "role": "user", "content": m.content })),
                Role::Tool => {
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": m.tool_call_id,
                        "content": m.content,
                    });
                    // Group consecutive tool_result blocks into a single user message.
                    if let Some(last) = messages.last_mut()
                        && last.get("role").and_then(Value::as_str) == Some("user")
                        && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
                    {
                        arr.push(block);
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
                    messages.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
        }

        let mut body = json!({
            "model": self.model,
            "max_tokens": 4096,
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
            .timeout_connect(std::time::Duration::from_secs(15))
            .timeout_read(std::time::Duration::from_secs(120))
            .build();
        let mut request = agent
            .post(&self.base_url)
            .set("Content-Type", "application/json")
            .set("x-api-key", api_key)
            .set("anthropic-version", "2023-06-01");
        for (k, v) in &self.extra_headers {
            request = request.set(k, v);
        }

        let resp = request.send_json(body).map_err(|e| ProviderError::Http {
            provider: self.id.clone(),
            message: e.to_string(),
        })?;
        let is_sse = resp
            .header("Content-Type")
            .is_some_and(|ct| ct.contains("text/event-stream"));
        if is_sse {
            let reader = BufReader::new(resp.into_reader());
            return read_anthropic_sse_stream(&self.id, reader, cancel, on_event);
        }
        let data: Value = resp.into_json().map_err(|e| ProviderError::Parse {
            provider: self.id.clone(),
            message: e.to_string(),
        })?;

        let parsed = parse_anthropic_response(&self.id, &data)?;
        if !parsed.text.is_empty() {
            on_event(ProviderEvent::TextDelta(parsed.text.clone()));
        }
        Ok(parsed)
    }
}

/// Reads an Anthropic Messages API SSE stream, emitting `TextDelta` chunks live
/// and reassembling `tool_use` input JSON blocks.
pub fn read_anthropic_sse_stream<R: BufRead>(
    provider: &str,
    reader: R,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(ProviderEvent),
) -> Result<ProviderResponse, ProviderError> {
    let mut text = String::new();
    let mut partial_calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
    let mut prompt_tokens = 0usize;
    let mut completion_tokens = 0usize;

    for line_res in reader.lines() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(ProviderError::Cancelled);
        }
        let line = line_res.map_err(|e| ProviderError::Http {
            provider: provider.to_string(),
            message: e.to_string(),
        })?;
        let Some(data_str) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(data_str.trim()) else {
            continue;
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

    let tool_calls = partial_calls
        .into_values()
        .map(|(id, name, raw_args)| ToolCall {
            id,
            name,
            arguments: serde_json::from_str(&raw_args).unwrap_or_else(|_| json!({})),
        })
        .collect();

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
