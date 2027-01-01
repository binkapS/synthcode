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
use synthcode_config::{Config, PermissionMode};
use synthcode_tools::{ToolContext, execute_tool, is_mutating_tool, tool_schemas};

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
        })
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

        let schemas = tool_schemas(self.depth < self.config.subagents.max_depth);

        for _ in 0..max_steps {
            let req = ChatRequest {
                messages: self.messages.clone(),
                tools: schemas.clone(),
            };

            let resp = match self.provider.complete(&req, cancel, &mut |pe| {
                let ProviderEvent::TextDelta(text) = pe;
                on_event(HarnessEvent::TokenDelta { turn_id, text });
            }) {
                Ok(r) => r,
                Err(e) => {
                    on_event(HarnessEvent::Error {
                        code: "provider_error".to_string(),
                        message: e.to_string(),
                        recoverable: true,
                    });
                    break;
                }
            };

            stats.prompt_tokens += resp.prompt_tokens;
            stats.completion_tokens += resp.completion_tokens;

            if !resp.text.is_empty() {
                let _ = session::append_entry(&self.session_id, "assistant", &resp.text);
            }
            self.messages
                .push(ChatMessage::assistant(resp.text.clone(), resp.tool_calls.clone()));

            if resp.tool_calls.is_empty() {
                stats.duration_ms = started.elapsed().as_millis() as u64;
                on_event(HarnessEvent::TurnFinished {
                    turn_id,
                    summary: resp.text,
                    stats: stats.clone(),
                });
                return stats;
            }

            for tc in resp.tool_calls {
                stats.tool_calls += 1;
                let summary = format!("{}({})", tc.name, tc.arguments);
                on_event(HarnessEvent::ToolRequested {
                    call_id: tc.id.clone(),
                    tool: tc.name.clone(),
                    summary: summary.clone(),
                    diff_preview: None,
                });

                let result_text = self.dispatch_tool(&tc.id, &tc.name, &tc.arguments, on_event, approve);
                self.messages
                    .push(ChatMessage::tool_result(tc.id, result_text));
            }
        }

        stats.duration_ms = started.elapsed().as_millis() as u64;
        on_event(HarnessEvent::TurnFinished {
            turn_id,
            summary: "max steps reached or interrupted".to_string(),
            stats: stats.clone(),
        });
        stats
    }

    fn dispatch_tool(
        &mut self,
        call_id: &str,
        name: &str,
        args: &Value,
        on_event: &mut dyn FnMut(HarnessEvent),
        approve: &mut dyn FnMut(&str, &str, &str) -> bool,
    ) -> String {
        // Subagent management tools
        match name {
            "spawn_subagent" => return self.handle_spawn_subagent(args, on_event),
            "list_subagents" => {
                let list = self.subagents.list();
                return serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into());
            }
            "stop_subagent" => {
                let id = args.get("subagent_id").and_then(Value::as_str).unwrap_or("");
                return match self.subagents.stop(id) {
                    Ok(rec) => {
                        on_event(HarnessEvent::SubagentEvent {
                            subagent_id: rec.id.clone(),
                            role: rec.role,
                            status: "stopped".to_string(),
                            summary: rec.summary.clone(),
                            touched_files: rec.touched_files,
                        });
                        rec.summary
                    }
                    Err(e) => format!("error: {e}"),
                };
            }
            "send_to_subagent" => {
                let id = args.get("subagent_id").and_then(Value::as_str).unwrap_or("");
                return match self.subagents.get(id) {
                    Some(rec) => json!({
                        "subagent_id": rec.id,
                        "status": rec.status,
                        "note": "follow-up queued"
                    })
                    .to_string(),
                    None => format!("error: unknown subagent '{id}'"),
                };
            }
            _ => {}
        }

        // Permission check for mutating tools
        if is_mutating_tool(name) {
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
                    let preview = args.to_string();
                    on_event(HarnessEvent::ApprovalRequired {
                        call_id: call_id.to_string(),
                        reason: format!("tool '{name}' mutates workspace"),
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
                PermissionMode::AutoEdit | PermissionMode::Trusted => {}
            }
        }

        match execute_tool(&mut self.tool_ctx, name, args) {
            Ok(out) => {
                if let Some(diff) = &out.diff
                    && let Some(path) = out.changed_files.first()
                {
                    on_event(HarnessEvent::DiffUpdated {
                        path: path.clone(),
                        unified_diff: diff.clone(),
                    });
                }
                on_event(HarnessEvent::ToolCompleted {
                    call_id: call_id.to_string(),
                    ok: out.ok,
                    output_summary: out.text.chars().take(200).collect(),
                    changed_files: out.changed_files,
                });
                out.text
            }
            Err(e) => {
                let msg = format!("error: {e}");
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

        match self.subagents.register(
            &self.workspace_root,
            role,
            prompt,
            requested_mode,
            self.mode,
            self.depth,
            opt_in_worktree,
        ) {
            Ok((rec, _cancel)) => {
                on_event(HarnessEvent::SubagentEvent {
                    subagent_id: rec.id.clone(),
                    role: rec.role.clone(),
                    status: "running".to_string(),
                    summary: "subagent registered".to_string(),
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
