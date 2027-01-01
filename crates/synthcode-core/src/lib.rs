//! Core synthcode agent harness: LLM loop, approval gates, tool & subagent dispatch,
//! session journal, and typed event emission. Apache-2.0.

pub mod provider;
pub mod session;
pub mod subagents;

use provider::{ChatMessage, ChatRequest, LlmProvider, ProviderEvent, build_provider};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use subagents::SubagentManager;
use synthcode_channels::{HarnessEvent, TurnStats};
use synthcode_config::{Config, PermissionMode, redact_secrets};
#[cfg(feature = "mcp")]
use synthcode_tools::ToolSchema;
use synthcode_tools::{
    ToolContext, execute_tool, is_mutating_tool, run_command_with_cancel, tool_schemas,
};

pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are synthcode, a minimal, precise code-editing assistant. \
Read before editing, make minimal atomic edits, verify changes with tools, \
and delegate parallel or isolated exploration to subagents when helpful.";

pub struct Harness {
    pub config: Config,
    pub workspace_root: PathBuf,
    pub session_id: String,
    pub mode: PermissionMode,
    pub tool_ctx: ToolContext,
    pub subagents: SubagentManager,
    messages: Vec<ChatMessage>,
    provider: Box<dyn LlmProvider>,
    turn_counter: u64,
    depth: usize,
    #[cfg(feature = "mcp")]
    mcp_clients: Vec<(String, synthcode_mcp::McpClient)>,
    #[cfg(feature = "mcp")]
    mcp_tools: Vec<(String, String, ToolSchema)>,
}

impl Harness {
    pub fn new(
        config: Config,
        workspace_root: PathBuf,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<Self, synthcode_config::ConfigError> {
        let resolved = config.resolve_provider(provider_override, model_override)?;
        let provider = build_provider(&resolved);
        let mode = config.permission_mode;
        let mut tool_ctx = ToolContext::new(workspace_root.clone(), "main");
        tool_ctx.max_read_bytes = config.safety.max_file_read_bytes;
        tool_ctx.max_command_bytes = config.safety.max_command_output_bytes;
        tool_ctx.command_timeout_secs = config.safety.command_timeout_secs;

        #[cfg(feature = "mcp")]
        let (mcp_clients, mcp_tools) = Self::init_mcp_servers(&config);

        Ok(Self {
            subagents: SubagentManager::new(config.subagents.clone()),
            config,
            workspace_root,
            session_id: session::new_session_id(),
            mode,
            tool_ctx,
            messages: vec![ChatMessage::system(DEFAULT_SYSTEM_PROMPT)],
            provider,
            turn_counter: 0,
            depth: 0,
            #[cfg(feature = "mcp")]
            mcp_clients,
            #[cfg(feature = "mcp")]
            mcp_tools,
        })
    }

    #[cfg(feature = "mcp")]
    fn init_mcp_servers(
        config: &Config,
    ) -> (
        Vec<(String, synthcode_mcp::McpClient)>,
        Vec<(String, String, ToolSchema)>,
    ) {
        let mut clients = Vec::new();
        let mut tools = Vec::new();
        for (server_name, srv) in &config.mcp_servers {
            let args: Vec<&str> = srv.args.iter().map(String::as_str).collect();
            let Ok(mut client) = synthcode_mcp::McpClient::spawn(&srv.command, &args) else {
                continue;
            };
            let _ = client.initialize();
            if let Ok(list) = client.list_tools() {
                for t in list {
                    let namespaced = format!("mcp__{server_name}__{}", t.name);
                    tools.push((
                        server_name.clone(),
                        t.name,
                        ToolSchema {
                            name: namespaced,
                            description: t.description,
                            parameters: t.input_schema,
                        },
                    ));
                }
            }
            clients.push((server_name.clone(), client));
        }
        (clients, tools)
    }

    /// Uses the configured `context_window` (default 32k tokens ≈ 96k chars, leaving headroom)
    /// and elides oldest non-system turns while keeping tool_calls/tool_result pairs intact.
    pub fn compact_messages_if_needed(&mut self) {
        let ctx_tokens = self
            .config
            .resolve_provider(Some(self.provider.id()), Some(self.provider.model()))
            .ok()
            .and_then(|p| p.context_window)
            .unwrap_or(32_768);
        let max_chars = (ctx_tokens.saturating_mul(3)).max(8_000);
        let total_chars: usize = self.messages.iter().map(|m| m.content.len()).sum();
        if total_chars <= max_chars || self.messages.len() <= 4 {
            return;
        }
        // Find a safe cut boundary >= 1 that does not orphan a Role::Tool message.
        let keep_tail = 6usize.min(self.messages.len() - 1);
        let mut drop_end = self.messages.len() - keep_tail;
        while drop_end > 1
            && drop_end < self.messages.len()
            && matches!(self.messages[drop_end].role, provider::Role::Tool)
        {
            drop_end -= 1;
        }
        if drop_end > 1 {
            self.messages.drain(1..drop_end);
        }
    }

    pub fn set_provider(
        &mut self,
        provider_id: &str,
        model_override: Option<&str>,
    ) -> Result<(), synthcode_config::ConfigError> {
        let resolved = self
            .config
            .resolve_provider(Some(provider_id), model_override)?;
        self.provider = build_provider(&resolved);
        Ok(())
    }

    pub fn provider_info(&self) -> (&str, &str) {
        (self.provider.id(), self.provider.model())
    }

    /// Runs a single user prompt through the tool-calling loop, emitting `HarnessEvent`s.
    pub fn run_turn(
        &mut self,
        prompt: &str,
        cancel: &AtomicBool,
        max_steps: usize,
        on_event: &mut dyn FnMut(HarnessEvent),
        approve: &mut dyn FnMut(&str, &str, &str) -> bool,
    ) -> TurnStats {
        self.turn_counter += 1;
        let turn_id = self.turn_counter;
        self.tool_ctx.turn_id = turn_id;
        let started = Instant::now();
        let mut stats = TurnStats::default();

        on_event(HarnessEvent::TurnStarted { turn_id });
        let _ = session::append_entry(&self.session_id, "user", prompt);
        self.messages.push(ChatMessage::user(prompt));

        #[cfg_attr(not(feature = "mcp"), allow(unused_mut))]
        let mut schemas = tool_schemas(self.depth < self.config.subagents.max_depth);
        #[cfg(feature = "mcp")]
        for (_, _, schema) in &self.mcp_tools {
            schemas.push(schema.clone());
        }

        for _ in 0..max_steps {
            self.compact_messages_if_needed();
            let req = ChatRequest {
                messages: self.messages.clone(),
                tools: schemas.clone(),
            };

            let resp = match self.provider.complete(&req, cancel, &mut |pe| {
                let ProviderEvent::TextDelta(text) = pe;
                on_event(HarnessEvent::TokenDelta { turn_id, text });
            }) {
                Ok(r) => r,
                Err(provider::ProviderError::Cancelled) => {
                    on_event(HarnessEvent::Error {
                        code: "cancelled".to_string(),
                        message: "turn cancelled".to_string(),
                        recoverable: true,
                    });
                    // Avoid leaving a dangling user message on cancellation.
                    if matches!(
                        self.messages.last().map(|m| &m.role),
                        Some(provider::Role::User)
                    ) {
                        self.messages.pop();
                    }
                    stats.duration_ms = started.elapsed().as_millis() as u64;
                    on_event(HarnessEvent::TurnFinished {
                        turn_id,
                        summary: "cancelled".to_string(),
                        stats: stats.clone(),
                    });
                    return stats;
                }
                Err(e) => {
                    on_event(HarnessEvent::Error {
                        code: "provider_error".to_string(),
                        message: redact_secrets(&e.to_string()),
                        recoverable: true,
                    });
                    if matches!(
                        self.messages.last().map(|m| &m.role),
                        Some(provider::Role::User)
                    ) {
                        self.messages.pop();
                    }
                    stats.duration_ms = started.elapsed().as_millis() as u64;
                    on_event(HarnessEvent::TurnFinished {
                        turn_id,
                        summary: "provider error".to_string(),
                        stats: stats.clone(),
                    });
                    return stats;
                }
            };

            stats.prompt_tokens += resp.prompt_tokens;
            stats.completion_tokens += resp.completion_tokens;

            if !resp.text.is_empty() {
                let _ = session::append_entry(&self.session_id, "assistant", &resp.text);
            }
            self.messages.push(ChatMessage::assistant(
                resp.text.clone(),
                resp.tool_calls.clone(),
            ));

            if resp.tool_calls.is_empty() {
                for done in self.subagents.poll_completions(&self.workspace_root) {
                    on_event(HarnessEvent::SubagentEvent {
                        subagent_id: done.id,
                        role: done.role,
                        status: "completed".to_string(),
                        summary: done.summary,
                        touched_files: done.touched_files,
                    });
                }
                stats.duration_ms = started.elapsed().as_millis() as u64;
                on_event(HarnessEvent::TurnFinished {
                    turn_id,
                    summary: resp.text,
                    stats: stats.clone(),
                });
                return stats;
            }

            let mut cancelled_mid_tools = false;
            let mut tool_iter = resp.tool_calls.into_iter();
            while let Some(tc) = tool_iter.next() {
                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    self.messages.push(ChatMessage::tool_result(
                        tc.id.clone(),
                        "error: cancelled by user".to_string(),
                    ));
                    for remaining in tool_iter {
                        self.messages.push(ChatMessage::tool_result(
                            remaining.id,
                            "error: cancelled by user".to_string(),
                        ));
                    }
                    cancelled_mid_tools = true;
                    break;
                }
                stats.tool_calls += 1;
                let summary = redact_secrets(&format!("{}({})", tc.name, tc.arguments));
                on_event(HarnessEvent::ToolRequested {
                    call_id: tc.id.clone(),
                    tool: tc.name.clone(),
                    summary: summary.clone(),
                    diff_preview: None,
                });

                let result_text =
                    self.dispatch_tool(&tc.id, &tc.name, &tc.arguments, cancel, on_event, approve);
                self.messages
                    .push(ChatMessage::tool_result(tc.id, result_text));
            }
            if cancelled_mid_tools {
                stats.duration_ms = started.elapsed().as_millis() as u64;
                on_event(HarnessEvent::Error {
                    code: "cancelled".to_string(),
                    message: "turn cancelled".to_string(),
                    recoverable: true,
                });
                on_event(HarnessEvent::TurnFinished {
                    turn_id,
                    summary: "cancelled".to_string(),
                    stats: stats.clone(),
                });
                return stats;
            }
        }

        stats.duration_ms = started.elapsed().as_millis() as u64;
        on_event(HarnessEvent::Error {
            code: "max_steps".to_string(),
            message: format!("reached max steps ({max_steps})"),
            recoverable: true,
        });
        on_event(HarnessEvent::TurnFinished {
            turn_id,
            summary: format!("reached max steps ({max_steps})"),
            stats: stats.clone(),
        });
        stats
    }

    fn dispatch_tool(
        &mut self,
        call_id: &str,
        name: &str,
        args: &Value,
        cancel: &AtomicBool,
        on_event: &mut dyn FnMut(HarnessEvent),
        approve: &mut dyn FnMut(&str, &str, &str) -> bool,
    ) -> String {
        // Surface any completed subagents and clean up clean worktrees.
        for done in self.subagents.poll_completions(&self.workspace_root) {
            on_event(HarnessEvent::SubagentEvent {
                subagent_id: done.id,
                role: done.role,
                status: "completed".to_string(),
                summary: done.summary,
                touched_files: done.touched_files,
            });
        }

        // Subagent management tools (emit ToolCompleted for every call)
        match name {
            "spawn_subagent" => {
                let text = self.handle_spawn_subagent(args, on_event);
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok: !text.starts_with("error:"),
                    output_summary: text.chars().take(200).collect(),
                    changed_files: Vec::new(),
                });
                return text;
            }
            "list_subagents" => {
                let list = self.subagents.list();
                let text = serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into());
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok: true,
                    output_summary: format!("{} subagent(s)", list.len()),
                    changed_files: Vec::new(),
                });
                return text;
            }
            "stop_subagent" => {
                let id = args
                    .get("subagent_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let (ok, text) = match self.subagents.stop(&self.workspace_root, id) {
                    Ok(rec) => {
                        on_event(HarnessEvent::SubagentEvent {
                            subagent_id: rec.id.clone(),
                            role: rec.role,
                            status: "stopped".to_string(),
                            summary: rec.summary.clone(),
                            touched_files: rec.touched_files,
                        });
                        (true, rec.summary)
                    }
                    Err(e) => (false, format!("error: {e}")),
                };
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok,
                    output_summary: text.chars().take(200).collect(),
                    changed_files: Vec::new(),
                });
                return text;
            }
            "send_to_subagent" => {
                let id = args
                    .get("subagent_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let message = args
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let (ok, text) = match self.subagents.send_follow_up(id, message) {
                    Ok(()) => (
                        true,
                        json!({ "subagent_id": id, "status": "delivered" }).to_string(),
                    ),
                    Err(e) => (false, format!("error: {e}")),
                };
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok,
                    output_summary: text.chars().take(200).collect(),
                    changed_files: Vec::new(),
                });
                return text;
            }
            _ => {}
        }

        let is_mcp = name.starts_with("mcp__");
        // Permission check for mutating and MCP tools
        if is_mutating_tool(name) || is_mcp {
            match self.mode {
                PermissionMode::ReadOnly => {
                    on_event(HarnessEvent::ToolCompleted {
                        call_id: call_id.to_string(),
                        ok: false,
                        output_summary: "blocked in read-only mode".to_string(),
                        changed_files: Vec::new(),
                    });
                    return "error: tool blocked in read-only mode".to_string();
                }
                PermissionMode::Ask => {
                    let preview = redact_secrets(&args.to_string());
                    on_event(HarnessEvent::ApprovalRequired {
                        call_id: call_id.to_string(),
                        reason: format!("tool '{name}' requires approval"),
                        preview: preview.clone(),
                    });
                    if !approve(call_id, name, &preview) {
                        on_event(HarnessEvent::ToolCompleted {
                            call_id: call_id.to_string(),
                            ok: false,
                            output_summary: "denied by user".to_string(),
                            changed_files: Vec::new(),
                        });
                        return "error: denied by user".to_string();
                    }
                }
                PermissionMode::AutoEdit => {
                    if name == "run_command" || is_mcp {
                        let preview = redact_secrets(&args.to_string());
                        on_event(HarnessEvent::ApprovalRequired {
                            call_id: call_id.to_string(),
                            reason: format!("'{name}' requires approval in auto-edit mode"),
                            preview: preview.clone(),
                        });
                        if !approve(call_id, name, &preview) {
                            on_event(HarnessEvent::ToolCompleted {
                                call_id: call_id.to_string(),
                                ok: false,
                                output_summary: "denied by user".to_string(),
                                changed_files: Vec::new(),
                            });
                            return "error: denied by user".to_string();
                        }
                    }
                }
                PermissionMode::Trusted => {}
            }
        }

        // Dispatch MCP tools after permission checks, honoring `isError` and bounding output.
        #[cfg(feature = "mcp")]
        if let Some((srv_name, orig_name, _)) = self
            .mcp_tools
            .iter()
            .find(|(_, _, s)| s.name == name)
            .cloned()
        {
            if let Some((_, client)) = self.mcp_clients.iter_mut().find(|(n, _)| *n == srv_name) {
                return match client.call_tool(&orig_name, args.clone()) {
                    Ok(val) => {
                        let is_err = val.get("isError").and_then(Value::as_bool).unwrap_or(false);
                        let extracted = val
                            .get("content")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|c| c.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| val.to_string());
                        let mut text = redact_secrets(&extracted);
                        let cap = self.config.safety.max_command_output_bytes;
                        if text.len() > cap {
                            let mut end = cap;
                            while end > 0 && !text.is_char_boundary(end) {
                                end -= 1;
                            }
                            text.truncate(end);
                            text.push_str("\n... [truncated]");
                        }
                        on_event(HarnessEvent::ToolCompleted {
                            call_id: call_id.to_string(),
                            ok: !is_err,
                            output_summary: text.chars().take(200).collect(),
                            changed_files: Vec::new(),
                        });
                        text
                    }
                    Err(e) => {
                        let msg = redact_secrets(&format!("error: {e}"));
                        on_event(HarnessEvent::ToolCompleted {
                            call_id: call_id.to_string(),
                            ok: false,
                            output_summary: msg.clone(),
                            changed_files: Vec::new(),
                        });
                        msg
                    }
                };
            }
        }

        let tool_result = if name == "run_command" {
            run_command_with_cancel(&self.tool_ctx, args, cancel)
        } else {
            execute_tool(&mut self.tool_ctx, name, args)
        };

        match tool_result {
            Ok(out) => {
                if let Some(diff) = &out.diff {
                    for path in &out.changed_files {
                        on_event(HarnessEvent::DiffUpdated {
                            path: path.clone(),
                            unified_diff: diff.clone(),
                        });
                    }
                }
                let safe_text = redact_secrets(&out.text);
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok: out.ok,
                    output_summary: safe_text.chars().take(200).collect(),
                    changed_files: out.changed_files,
                });
                safe_text
            }
            Err(e) => {
                let msg = redact_secrets(&format!("error: {e}"));
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok: false,
                    output_summary: msg.clone(),
                    changed_files: Vec::new(),
                });
                msg
            }
        }
    }

    fn handle_spawn_subagent(
        &mut self,
        args: &Value,
        on_event: &mut dyn FnMut(HarnessEvent),
    ) -> String {
        let role = args
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("assistant")
            .to_string();
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let requested_mode = match args.get("mode").and_then(Value::as_str) {
            Some("auto-edit") => PermissionMode::AutoEdit,
            Some("ask") => PermissionMode::Ask,
            _ => PermissionMode::ReadOnly,
        };
        let opt_in_worktree = args.get("worktree").and_then(Value::as_bool);

        let provider_override = args
            .get("provider")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let model_override = args
            .get("model")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        match self.subagents.register(
            &self.workspace_root,
            role,
            prompt,
            requested_mode,
            self.mode,
            self.depth,
            opt_in_worktree,
        ) {
            Ok((rec, cancel)) => {
                let (inbox_tx, inbox_rx) = std::sync::mpsc::channel::<String>();
                self.subagents.attach_inbox(&rec.id, inbox_tx);

                let child_ws = rec
                    .worktree_path
                    .clone()
                    .unwrap_or_else(|| self.workspace_root.clone());
                let mut child_cfg = self.config.clone();
                child_cfg.permission_mode = rec.mode;
                let child_depth = rec.depth;
                let child_id = rec.id.clone();
                let child_prompt = rec.prompt.clone();
                let child_role = rec.role.clone();
                let shared_locks = self.tool_ctx.locks.clone();
                let done_tx = self.subagents.completion_sender();

                let spawn_res = std::thread::Builder::new()
                    .name(format!("synthcode-{child_id}"))
                    .spawn(move || {
                        let mut final_summary = String::new();
                        let mut touched: Vec<String> = Vec::new();
                        if let Ok(mut child) = Harness::new(
                            child_cfg,
                            child_ws,
                            provider_override.as_deref(),
                            model_override.as_deref(),
                        ) {
                            child.depth = child_depth;
                            child.tool_ctx.owner_id = child_id.clone();
                            child.tool_ctx.locks = shared_locks.clone();
                            let _ = child.run_turn(
                                &child_prompt,
                                &cancel,
                                8,
                                &mut |evt| match evt {
                                    HarnessEvent::TurnFinished { summary, .. } => {
                                        final_summary = summary;
                                    }
                                    HarnessEvent::ToolCompleted { changed_files, .. } => {
                                        touched.extend(changed_files);
                                    }
                                    _ => {}
                                },
                                &mut |_, _, _| false,
                            );
                            // Drain any already-queued follow-ups without deadlocking on open sender.
                            while let Ok(follow_up) = inbox_rx.try_recv() {
                                if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                    break;
                                }
                                let _ = child.run_turn(
                                    &follow_up,
                                    &cancel,
                                    8,
                                    &mut |evt| match evt {
                                        HarnessEvent::TurnFinished { summary, .. } => {
                                            final_summary = summary;
                                        }
                                        HarnessEvent::ToolCompleted { changed_files, .. } => {
                                            touched.extend(changed_files);
                                        }
                                        _ => {}
                                    },
                                    &mut |_, _, _| false,
                                );
                            }
                            shared_locks.release_owner(&child_id);
                        } else {
                            final_summary = "error: failed to initialize child harness".to_string();
                        }
                        if final_summary.is_empty() {
                            final_summary = "finished".to_string();
                        }
                        let _ = done_tx.send((child_id, final_summary, touched));
                    });
                if let Err(e) = spawn_res {
                    self.subagents
                        .mark_failed(&rec.id, format!("thread spawn failed: {e}"));
                    return format!("error: failed to spawn subagent thread: {e}");
                }

                on_event(HarnessEvent::SubagentEvent {
                    subagent_id: rec.id.clone(),
                    role: child_role,
                    status: "running".to_string(),
                    summary: "subagent worker started".to_string(),
                    touched_files: Vec::new(),
                });
                serde_json::to_string_pretty(&rec).unwrap_or_else(|_| rec.id)
            }
            Err(e) => format!("error: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider::parse_anthropic_response;
    use provider::parse_openai_response;

    #[test]
    fn parses_openai_tool_call() {
        let sample = json!({
            "choices": [{
                "message": {
                    "content": "Checking file",
                    "tool_calls": [{
                        "id": "call_1",
                        "function": {
                            "name": "read_file",
                            "arguments": "{\"path\":\"src/lib.rs\"}"
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 8 }
        });
        let parsed = parse_openai_response("openai", &sample).unwrap();
        assert_eq!(parsed.text, "Checking file");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "read_file");
        assert_eq!(parsed.prompt_tokens, 12);
    }

    #[test]
    fn parses_anthropic_tool_use() {
        let sample = json!({
            "content": [
                { "type": "text", "text": "Reading." },
                { "type": "tool_use", "id": "tu_1", "name": "list_dir", "input": { "path": "." } }
            ],
            "usage": { "input_tokens": 20, "output_tokens": 5 }
        });
        let parsed = parse_anthropic_response("anthropic", &sample).unwrap();
        assert_eq!(parsed.text, "Reading.");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "list_dir");
        assert_eq!(parsed.completion_tokens, 5);
    }

    #[test]
    fn parses_openai_and_anthropic_sse_streams() {
        let openai_sse = "\
data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\
data: {\"choices\":[{\"delta\":{\"content\":\"lo\",\"tool_calls\":[{\"index\":0,\"id\":\"call_7\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\
data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a.rs\\\"}\"}}]}}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":3}}\n\
data: [DONE]\n";
        let mut deltas = Vec::new();
        let cancel = AtomicBool::new(false);
        let res = provider::read_openai_sse_stream(
            "openai",
            std::io::Cursor::new(openai_sse),
            &cancel,
            &mut |e| {
                let ProviderEvent::TextDelta(t) = e;
                deltas.push(t);
            },
        )
        .unwrap();
        assert_eq!(deltas, vec!["Hel", "lo"]);
        assert_eq!(res.text, "Hello");
        assert_eq!(res.tool_calls.len(), 1);
        assert_eq!(res.tool_calls[0].arguments["path"], "a.rs");
        assert_eq!(res.prompt_tokens, 5);

        let anthropic_sse = "\
data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":9}}}\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_2\",\"name\":\"list_dir\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\".\\\"}\"}}\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Done.\"}}\n\
data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\
data: {\"type\":\"message_stop\"}\n";
        let mut a_deltas = Vec::new();
        let a_res = provider::read_anthropic_sse_stream(
            "anthropic",
            std::io::Cursor::new(anthropic_sse),
            &cancel,
            &mut |e| {
                let ProviderEvent::TextDelta(t) = e;
                a_deltas.push(t);
            },
        )
        .unwrap();
        assert_eq!(a_deltas, vec!["Done."]);
        assert_eq!(a_res.tool_calls[0].name, "list_dir");
        assert_eq!(a_res.tool_calls[0].arguments["path"], ".");
        assert_eq!(a_res.prompt_tokens, 9);
        assert_eq!(a_res.completion_tokens, 4);
    }

    #[test]
    fn session_id_rejects_path_traversal() {
        assert!(session::is_valid_session_id("session-1234-ab"));
        assert!(!session::is_valid_session_id("../../etc/passwd"));
        assert!(!session::is_valid_session_id("foo/bar"));
        assert!(session::load_session("../escape").is_err());
    }

    #[test]
    fn end_to_end_harness_edit_loop_over_mock_http_sse() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!("synthcode_e2e_{nanos}"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hello world\n").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // Mock OpenAI-compatible SSE server:
        // Step 1: calls edit_file on hello.txt
        // Step 2: replies with final summary
        let server = std::thread::spawn(move || {
            for step in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let body = if step == 0 {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"edit_file\",\"arguments\":\"{\\\"path\\\":\\\"hello.txt\\\",\\\"target\\\":\\\"world\\\",\\\"replacement\\\":\\\"synthcode\\\"}\"}}]}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                } else {
                    concat!(
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Updated hello.txt successfully.\"}}]}\n\n",
                        "data: [DONE]\n\n"
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let mut cfg = Config::default();
        cfg.permission_mode = PermissionMode::AutoEdit;
        cfg.provider.custom.insert(
            "mock".to_string(),
            synthcode_config::EndpointConfig {
                base_url: format!("http://{addr}/v1"),
                model: "mock-coder".to_string(),
                api_key_env: None,
                context_window: Some(16_384),
                extra_headers: std::collections::BTreeMap::new(),
            },
        );

        let mut harness = Harness::new(cfg, ws.clone(), Some("custom.mock"), None).unwrap();
        let cancel = AtomicBool::new(false);
        let mut saw_diff = false;
        let mut saw_done = false;
        let mut final_text = String::new();

        harness.run_turn(
            "replace world with synthcode in hello.txt",
            &cancel,
            4,
            &mut |evt| match evt {
                HarnessEvent::DiffUpdated { path, .. } if path == "hello.txt" => saw_diff = true,
                HarnessEvent::TokenDelta { text, .. } => final_text.push_str(&text),
                HarnessEvent::TurnFinished { .. } => saw_done = true,
                _ => {}
            },
            &mut |_, _, _| false,
        );

        server.join().unwrap();
        assert!(saw_diff);
        assert!(saw_done);
        assert_eq!(final_text, "Updated hello.txt successfully.");
        assert_eq!(
            std::fs::read_to_string(ws.join("hello.txt")).unwrap(),
            "hello synthcode\n"
        );

        // Undo restores original bytes
        let reverted = harness.tool_ctx.snapshots.undo_last().unwrap();
        assert_eq!(std::fs::read_to_string(reverted).unwrap(), "hello world\n");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn subagent_caps_permissions_and_depth() {
        let mut cfg = synthcode_config::SubagentConfig::default();
        cfg.max_depth = 1;
        let mut mgr = SubagentManager::new(cfg);
        let dir = std::env::temp_dir();

        let (rec, _) = mgr
            .register(
                &dir,
                "reviewer".into(),
                "check diffs".into(),
                PermissionMode::Trusted,
                PermissionMode::ReadOnly,
                0,
                Some(false),
            )
            .unwrap();
        assert_eq!(rec.mode, PermissionMode::ReadOnly);
        assert!(rec.worktree_path.is_none());

        let err = mgr
            .register(
                &dir,
                "nested".into(),
                "too deep".into(),
                PermissionMode::ReadOnly,
                PermissionMode::ReadOnly,
                1,
                Some(false),
            )
            .unwrap_err();
        assert!(matches!(err, subagents::SubagentError::MaxDepth(1)));
    }
}
