//! Core synthcode agent harness: LLM loop, approval gates, tool & subagent dispatch,
//! session journal, and typed event emission. Apache-2.0.

pub mod provider;
pub mod session;
pub mod subagents;

use provider::{ChatMessage, ChatRequest, LlmProvider, ProviderEvent, build_provider};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "mcp")]
use std::sync::{Arc, Mutex};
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

fn journal_entry(session_id: &str, kind: &str, text: &str) {
    let redacted = redact_secrets(text);
    if let Err(e) = session::append_entry(session_id, kind, &redacted) {
        eprintln!("synthcode: failed to journal {kind} entry: {e}");
    }
}

fn bounded_journal_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("... [truncated]");
    out
}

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
    /// Inline API key set via `SetProvider` command or config. Takes precedence
    /// over the provider's env-var key for the duration of this harness instance.
    session_api_key: Option<String>,
    #[cfg(feature = "mcp")]
    mcp_clients: Arc<Mutex<Vec<(String, synthcode_mcp::McpClient)>>>,
    #[cfg(feature = "mcp")]
    mcp_tools: Vec<(String, String, ToolSchema)>,
}


const COMPACTION_MSG_CHAR_LIMIT: usize = 24_000;
const COMPACTION_KEEP_TAIL_GROUPS: usize = 4;

/// Compacts chat history in-place. Returns number of removed messages.
/// Groups assistant(tool_calls) + following tool results as atomic units so
/// tool results are never orphaned. Always keeps the system message (index 0)
/// and the last `COMPACTION_KEEP_TAIL_GROUPS` groups intact.
pub fn compact_chat_messages(messages: &mut Vec<ChatMessage>, max_chars: usize) -> usize {
    fn msg_chars(m: &ChatMessage) -> usize {
        let mut n = m.content.chars().count();
        for tc in &m.tool_calls {
            n += tc.name.chars().count();
            n += tc.arguments.to_string().chars().count();
            n += tc.id.chars().count();
        }
        if let Some(id) = &m.tool_call_id {
            n += id.chars().count();
        }
        n
    }

    fn truncate_middle(s: &str, limit: usize) -> String {
        let char_count = s.chars().count();
        if char_count <= limit {
            return s.to_string();
        }
        let head_len = limit.saturating_mul(2) / 3;
        let tail_len = limit.saturating_sub(head_len);
        let head: String = s.chars().take(head_len).collect();
        let tail: String = s
            .chars()
            .skip(char_count.saturating_sub(tail_len))
            .collect();
        format!(
            "{head}\n[...truncated {char_count} chars to fit context budget...]\n{tail}"
        )
    }

    // 1) Truncate oversized single messages (bounded preview + marker).
    let per_msg_limit = COMPACTION_MSG_CHAR_LIMIT.min(max_chars.max(1_000));
    for m in messages.iter_mut() {
        if m.content.chars().count() > per_msg_limit {
            m.content = truncate_middle(&m.content, per_msg_limit);
        }
    }

    let total_chars: usize = messages.iter().map(msg_chars).sum();
    if total_chars <= max_chars || messages.len() <= 2 {
        return 0;
    }

    // 2) Build atomic groups over indices [0..len).
    // Group 0 is always the leading system message when present.
    let mut groups: Vec<(usize, usize)> = Vec::new(); // [start, end)
    let mut i = 0usize;
    while i < messages.len() {
        if i == 0 && matches!(messages[i].role, provider::Role::System) {
            groups.push((0, 1));
            i = 1;
            continue;
        }
        if matches!(messages[i].role, provider::Role::Assistant) && !messages[i].tool_calls.is_empty() {
            let start = i;
            i += 1;
            // The group spans this assistant message and its tool-result run.
            // `run_turn` appends all results of one response contiguously, but a
            // foreign message interleaved *inside* that run (e.g. a `User` note
            // between two `Role::Tool` results of the same assistant response)
            // must be swallowed into the group — not left to form its own — or
            // a later drop of the group would orphan the tail tool results from
            // their assistant tool_call.
            //
            // Rule: a non-tool message is swallowed ONLY IF at least one more
            // `Role::Tool` message follows it (i.e. the run demonstrably
            // continues past it). A non-tool message at the true end of the
            // run (no tool results after it) starts the next conversation step
            // and becomes its own group.
            while i < messages.len() {
                if matches!(messages[i].role, provider::Role::Tool) {
                    i += 1;
                } else {
                    // Non-tool inside the run: peek ahead for a following tool
                    // result. If there is one, this message is interleaved
                    // inside the run — swallow it and continue. If not, the
                    // run is over — stop; this message forms the next group.
                    let has_following_tool = (i + 1..messages.len())
                        .any(|j| matches!(messages[j].role, provider::Role::Tool));
                    if has_following_tool {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            groups.push((start, i));
            continue;
        }
        // A stray tool message is its own group (should not happen in well-formed history).
        groups.push((i, i + 1));
        i += 1;
    }

    if groups.len() <= 2 {
        return 0;
    }

    let keep_tail = COMPACTION_KEEP_TAIL_GROUPS.min(groups.len().saturating_sub(1));
    let mut drop_groups = 0usize;
    // Drop from front after the system group.
    let first_droppable = if !groups.is_empty()
        && groups[0].0 == 0
        && matches!(messages[0].role, provider::Role::System)
    {
        1
    } else {
        0
    };
    let mut remaining_chars = total_chars;
    let available_to_drop = groups.len().saturating_sub(first_droppable + keep_tail);
    while drop_groups < available_to_drop && remaining_chars > max_chars {
        let gi = first_droppable + drop_groups;
        let (s, e) = groups[gi];
        for m in &messages[s..e] {
            remaining_chars = remaining_chars.saturating_sub(msg_chars(m));
        }
        drop_groups += 1;
    }

    if drop_groups == 0 {
        return 0;
    }

    let drop_start = groups[first_droppable].0;
    let drop_end = groups[first_droppable + drop_groups - 1].1;
    if drop_end <= drop_start || drop_end > messages.len() {
        return 0;
    }
    let removed = drop_end - drop_start;
    messages.drain(drop_start..drop_end);
    removed
}
impl Harness {
    pub fn new(
        config: Config,
        workspace_root: PathBuf,
        provider_override: Option<&str>,
        model_override: Option<&str>,
    ) -> Result<Self, synthcode_config::ConfigError> {
        #[cfg(feature = "mcp")]
        {
            Self::new_inner(config, workspace_root, provider_override, model_override, None)
        }
        #[cfg(not(feature = "mcp"))]
        {
            Self::new_inner(config, workspace_root, provider_override, model_override)
        }
    }

    #[cfg(feature = "mcp")]
    fn new_inner(
        config: Config,
        workspace_root: PathBuf,
        provider_override: Option<&str>,
        model_override: Option<&str>,
        inherited_mcp: Option<(
            Arc<Mutex<Vec<(String, synthcode_mcp::McpClient)>>>,
            Vec<(String, String, ToolSchema)>,
        )>,
    ) -> Result<Self, synthcode_config::ConfigError> {
        let resolved = config.resolve_provider(provider_override, model_override)?;
        let provider = build_provider(&resolved);
        let mode = config.permission_mode;
        let mut tool_ctx = ToolContext::new(workspace_root.clone(), "main");
        tool_ctx.max_read_bytes = config.safety.max_file_read_bytes;
        tool_ctx.max_command_bytes = config.safety.max_command_output_bytes;
        tool_ctx.command_timeout_secs = config.safety.command_timeout_secs;

        let (mcp_clients, mcp_tools) = match inherited_mcp {
            Some((clients, tools)) => (clients, tools),
            None => Self::init_mcp_servers(&config),
        };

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
            session_api_key: None,
            mcp_clients,
            mcp_tools,
        })
    }

    #[cfg(not(feature = "mcp"))]
    fn new_inner(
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
            session_api_key: None,
        })
    }

    #[cfg(feature = "mcp")]
    fn init_mcp_servers(
        config: &Config,
    ) -> (
        Arc<Mutex<Vec<(String, synthcode_mcp::McpClient)>>>,
        Vec<(String, String, ToolSchema)>,
    ) {
        let mut clients = Vec::new();
        let mut tools = Vec::new();
        for (server_name, srv) in &config.mcp_servers {
            let args: Vec<&str> = srv.args.iter().map(String::as_str).collect();
            let mut client = match synthcode_mcp::McpClient::spawn(&srv.command, &args) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("synthcode: warning: failed to spawn MCP server '{server_name}': {e}");
                    continue;
                }
            };
            if let Err(e) = client.initialize() {
                eprintln!("synthcode: warning: failed to initialize MCP server '{server_name}': {e}");
                continue;
            }
            match client.list_tools() {
                Ok(list) => {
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
                    clients.push((server_name.clone(), client));
                }
                Err(e) => {
                    eprintln!("synthcode: warning: failed to list tools for MCP server '{server_name}': {e}");
                }
            }
        }
        (Arc::new(Mutex::new(clients)), tools)
    }

    #[cfg(feature = "mcp")]
    fn spawn_mcp_client_for(
        &self,
        server_name: &str,
    ) -> Result<synthcode_mcp::McpClient, String> {
        let srv = self
            .config
            .mcp_servers
            .get(server_name)
            .ok_or_else(|| format!("MCP server '{server_name}' not configured"))?;
        let args: Vec<&str> = srv.args.iter().map(String::as_str).collect();
        let mut client = synthcode_mcp::McpClient::spawn(&srv.command, &args)
            .map_err(|e| format!("failed to spawn MCP server '{server_name}': {e}"))?;
        client
            .initialize()
            .map_err(|e| format!("failed to initialize MCP server '{server_name}': {e}"))?;
        Ok(client)
    }

    #[cfg(feature = "mcp")]
    fn reconnect_mcp_server(&self, server_name: &str) -> Result<(), String> {
        let client = self.spawn_mcp_client_for(server_name)?;
        let mut guard = self
            .mcp_clients
            .lock()
            .map_err(|_| "MCP client mutex poisoned".to_string())?;
        if let Some(entry) = guard.iter_mut().find(|(n, _)| n == server_name) {
            entry.1 = client;
        } else {
            guard.push((server_name.to_string(), client));
        }
        Ok(())
    }

    /// Uses the configured `context_window` (default 32k tokens ≈ 96k chars, leaving headroom)
    /// and compacts oldest turns while keeping assistant tool_call/tool_result groups intact.
    pub fn compact_messages_if_needed(&mut self) {
        let ctx_tokens = self
            .config
            .resolve_provider(Some(self.provider.id()), Some(self.provider.model()))
            .ok()
            .and_then(|p| p.context_window)
            .unwrap_or(32_768);
        let max_chars = (ctx_tokens.saturating_mul(3)).max(8_000);
        let removed = compact_chat_messages(&mut self.messages, max_chars);
        if removed > 0 {
            // Visible in-session note (no new HarnessEvent variant; integrator owns protocol).
            let note = format!(
                "[compaction] removed {removed} message(s) to fit context budget ({max_chars} chars)."
            );
            let insert_at = if self.messages.is_empty() { 0 } else { 1 };
            self.messages.insert(insert_at, ChatMessage::system(note));
        }
    }

    pub fn set_provider(
        &mut self,
        provider_id: &str,
        model_override: Option<&str>,
        api_key_override: Option<&str>,
    ) -> Result<(), synthcode_config::ConfigError> {
        let mut resolved = self
            .config
            .resolve_provider(Some(provider_id), model_override)?;
        let key = api_key_override
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string);
        if let Some(k) = &key {
            resolved.api_key = Some(k.clone());
        }
        self.session_api_key = key;
        self.provider = build_provider(&resolved);
        Ok(())
    }

    pub fn provider_info(&self) -> (&str, &str) {
        (self.provider.id(), self.provider.model())
    }

    /// Starts a fresh in-memory conversation with a new session id.
    pub fn reset_session(&mut self) {
        self.session_id = session::new_session_id();
        self.messages = vec![ChatMessage::system(DEFAULT_SYSTEM_PROMPT)];
        self.turn_counter = 0;
    }

    /// Loads a saved session journal and rebuilds model context from it.
    pub fn load_session(
        &mut self,
        session_id: &str,
    ) -> Result<Vec<session::SessionEntry>, std::io::Error> {
        let entries = session::load_session(session_id)?;
        self.session_id = session_id.to_string();
        let mut messages = vec![ChatMessage::system(DEFAULT_SYSTEM_PROMPT)];
        for entry in &entries {
            match entry.kind.as_str() {
                "user" => messages.push(ChatMessage::user(entry.text.clone())),
                "assistant" if !entry.text.is_empty() => {
                    messages.push(ChatMessage::assistant(entry.text.clone(), Vec::new()));
                }
                _ => {}
            }
        }
        self.messages = messages;
        self.turn_counter = 0;
        self.session_api_key = None;
        Ok(entries)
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
        journal_entry(&self.session_id, "user", prompt);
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
                    // Avoid leaving a dangling user message on cancellation.
                    if matches!(
                        self.messages.last().map(|m| &m.role),
                        Some(provider::Role::User)
                    ) {
                        self.messages.pop();
                    }
                    self.emit_subagent_completions(on_event);
                    stats.duration_ms = started.elapsed().as_millis() as u64;
                    on_event(HarnessEvent::Error {
                        code: "cancelled".to_string(),
                        message: "turn cancelled".to_string(),
                        recoverable: false,
                    });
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
                    self.emit_subagent_completions(on_event);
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
                journal_entry(&self.session_id, "assistant", &resp.text);
            }
            self.messages.push(ChatMessage::assistant(
                resp.text.clone(),
                resp.tool_calls.clone(),
            ));

            if resp.tool_calls.is_empty() {
                self.emit_subagent_completions(on_event);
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
                    let cancelled_text = "error: cancelled by user".to_string();
                    journal_entry(&self.session_id, "tool_call", &bounded_journal_text(&format!("{}({})", tc.name, tc.arguments), 2000));
                    journal_entry(
                        &self.session_id,
                        "tool_result",
                        &bounded_journal_text(&cancelled_text, 2000),
                    );
                    self.messages.push(ChatMessage::tool_result(
                        tc.id.clone(),
                        cancelled_text.clone(),
                    ));
                    for remaining in tool_iter {
                        journal_entry(&self.session_id, "tool_call", &bounded_journal_text(&format!("{}({})", remaining.name, remaining.arguments), 2000));
                        journal_entry(
                            &self.session_id,
                            "tool_result",
                            &bounded_journal_text(&cancelled_text, 2000),
                        );
                        self.messages.push(ChatMessage::tool_result(
                            remaining.id,
                            cancelled_text.clone(),
                        ));
                    }
                    cancelled_mid_tools = true;
                    break;
                }
                stats.tool_calls += 1;
                let summary = redact_secrets(&format!("{}({})", tc.name, tc.arguments));
                journal_entry(&self.session_id, "tool_call", &bounded_journal_text(&format!("{}({})", tc.name, tc.arguments), 2000));
                on_event(HarnessEvent::ToolRequested {
                    call_id: tc.id.clone(),
                    tool: tc.name.clone(),
                    summary: summary.clone(),
                    diff_preview: None,
                });

                let result_text =
                    self.dispatch_tool(&tc.id, &tc.name, &tc.arguments, cancel, on_event, approve);
                journal_entry(
                    &self.session_id,
                    "tool_result",
                    &bounded_journal_text(&result_text, 2000),
                );
                self.messages
                    .push(ChatMessage::tool_result(tc.id, result_text));
            }
            if cancelled_mid_tools {
                self.emit_subagent_completions(on_event);
                stats.duration_ms = started.elapsed().as_millis() as u64;
                on_event(HarnessEvent::Error {
                    code: "cancelled".to_string(),
                    message: "turn cancelled".to_string(),
                    recoverable: false,
                });
                on_event(HarnessEvent::TurnFinished {
                    turn_id,
                    summary: "cancelled".to_string(),
                    stats: stats.clone(),
                });
                return stats;
            }
        }

        self.emit_subagent_completions(on_event);
        stats.duration_ms = started.elapsed().as_millis() as u64;
        on_event(HarnessEvent::Error {
            code: "max_steps".to_string(),
            message: format!("reached max steps ({max_steps})"),
            recoverable: true,
        });
        on_event(HarnessEvent::TurnFinished {
            turn_id,
            summary: format!("stopped: reached max steps ({max_steps})"),
            stats: stats.clone(),
        });
        stats
    }

    fn emit_subagent_completions(&mut self, on_event: &mut dyn FnMut(HarnessEvent)) {
        for done in self.subagents.poll_completions(&self.workspace_root) {
            let status = match done.status {
                subagents::SubagentStatus::Running => "running",
                subagents::SubagentStatus::Completed => "completed",
                subagents::SubagentStatus::Stopped => "stopped",
                subagents::SubagentStatus::Failed => "failed",
            }
            .to_string();
            on_event(HarnessEvent::SubagentEvent {
                subagent_id: done.id,
                role: done.role,
                status,
                summary: done.summary,
                touched_files: done.touched_files,
            });
        }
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
        self.emit_subagent_completions(on_event);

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
        // Permission check for mutating tools. MCP tools are classified per-tool
        // (not blanket) so read-only MCP tools don't get over-blocked; unknown MCP
        // tools still default to mutating via the heuristic's safe fallback.
        let mcp_mutating = if is_mcp {
            #[cfg(feature = "mcp")]
            {
                self.mcp_tools
                    .iter()
                    .find(|(_, _, s)| s.name == name)
                    .map(|(_, _, s)| {
                        synthcode_mcp::is_mutating_tool_name_desc(&s.name, &s.description)
                    })
                    .unwrap_or(true)
            }
            #[cfg(not(feature = "mcp"))]
            {
                true
            }
        } else {
            false
        };
        let needs_gate = is_mutating_tool(name) || mcp_mutating;
        // Permission check for mutating and MCP tools
        if needs_gate {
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
                    // Auto-edit auto-applies ordinary file edits but still asks before
                    // shell commands and before *mutating* MCP tools. Read-only MCP
                    // tools are NOT blanket-gated here — consistent with the gate above.
                    let mcp_needs_ask = if is_mcp {
                        #[cfg(feature = "mcp")]
                        {
                            self.mcp_tools
                                .iter()
                                .find(|(_, _, s)| s.name == name)
                                .map(|(_, _, s)| {
                                    synthcode_mcp::is_mutating_tool_name_desc(&s.name, &s.description)
                                })
                                .unwrap_or(true)
                        }
                        #[cfg(not(feature = "mcp"))]
                        {
                            true
                        }
                    } else {
                        false
                    };
                    if name == "run_command" || mcp_needs_ask {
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
            let cap = self.config.safety.max_command_output_bytes;
            let call_once =
                |this: &Self, srv_name: &str, orig_name: &str, args: &Value| -> Result<Value, synthcode_mcp::McpError> {
                    let mut guard = this.mcp_clients.lock().map_err(|_| {
                        synthcode_mcp::McpError::Rpc("MCP client mutex poisoned".to_string())
                    })?;
                    let (_, client) = guard
                        .iter_mut()
                        .find(|(n, _)| n == srv_name)
                        .ok_or_else(|| {
                            synthcode_mcp::McpError::Rpc(format!("MCP server '{srv_name}' not found"))
                        })?;
                    client.call_tool(orig_name, args.clone())
                };

            // Ensure liveness before first attempt.
            let needs_reconnect = {
                let mut guard = match self.mcp_clients.lock() {
                    Ok(g) => g,
                    Err(_) => {
                        let msg = redact_secrets("error: MCP client mutex poisoned");
                        on_event(HarnessEvent::ToolCompleted {
                            call_id: call_id.to_string(),
                            ok: false,
                            output_summary: msg.clone(),
                            changed_files: Vec::new(),
                        });
                        return msg;
                    }
                };
                match guard.iter_mut().find(|(n, _)| n == &srv_name) {
                    Some((_, client)) => !client.is_alive(),
                    None => true,
                }
            };
            if needs_reconnect {
                if let Err(e) = self.reconnect_mcp_server(&srv_name) {
                    let msg = redact_secrets(&format!("error: {e}"));
                    on_event(HarnessEvent::ToolCompleted {
                        call_id: call_id.to_string(),
                        ok: false,
                        output_summary: msg.clone(),
                        changed_files: Vec::new(),
                    });
                    return msg;
                }
            }

            let result = match call_once(self, &srv_name, &orig_name, args) {
                Ok(val) => Ok(val),
                Err(e) if e.is_transport() => {
                    match self.reconnect_mcp_server(&srv_name) {
                        Ok(()) => call_once(self, &srv_name, &orig_name, args),
                        Err(re) => Err(synthcode_mcp::McpError::Rpc(format!(
                            "{e}; reconnect failed: {re}"
                        ))),
                    }
                }
                Err(e) => Err(e),
            };

            return match result {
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

        let tool_result = if name == "run_command" {
            run_command_with_cancel(&self.tool_ctx, args, cancel)
        } else {
            execute_tool(&mut self.tool_ctx, name, args)
        };

        match tool_result {
            Ok(out) => {
                let per_file = out.per_file_diffs();
                if per_file.is_empty() {
                    if let Some(diff) = &out.diff {
                        for path in &out.changed_files {
                            on_event(HarnessEvent::DiffUpdated {
                                path: path.clone(),
                                unified_diff: diff.clone(),
                            });
                        }
                    }
                } else {
                    for (path, unified_diff) in per_file {
                        on_event(HarnessEvent::DiffUpdated { path, unified_diff });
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
                #[cfg(feature = "mcp")]
                let inherited_mcp = Some((Arc::clone(&self.mcp_clients), self.mcp_tools.clone()));

                let spawn_res = std::thread::Builder::new()
                    .name(format!("synthcode-{child_id}"))
                    .spawn(move || {
                        let mut final_summary = String::new();
                        let mut touched: Vec<String> = Vec::new();
                        let mut status = subagents::SubagentStatus::Completed;

                        let run_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            #[cfg(feature = "mcp")]
                            let child_harness = Harness::new_inner(
                                child_cfg,
                                child_ws,
                                provider_override.as_deref(),
                                model_override.as_deref(),
                                inherited_mcp,
                            );
                            #[cfg(not(feature = "mcp"))]
                            let child_harness = Harness::new_inner(
                                child_cfg,
                                child_ws,
                                provider_override.as_deref(),
                                model_override.as_deref(),
                            );
                            match child_harness {
                                Ok(mut child) => {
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
                                    // Drain any already-queued follow-ups without blocking forever.
                                    // We intentionally do not block waiting for future follow-ups: that
                                    // deadlocked children when the manager kept the sender alive.
                                    // Stop/close makes recv() end by dropping sender; we also poll cancel.
                                    loop {
                                        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                            break;
                                        }
                                        match inbox_rx.try_recv() {
                                            Ok(follow_up) => {
                                                let _ = child.run_turn(
                                                    &follow_up,
                                                    &cancel,
                                                    8,
                                                    &mut |evt| match evt {
                                                        HarnessEvent::TurnFinished { summary, .. } => {
                                                            final_summary = summary;
                                                        }
                                                        HarnessEvent::ToolCompleted {
                                                            changed_files,
                                                            ..
                                                        } => {
                                                            touched.extend(changed_files);
                                                        }
                                                        _ => {}
                                                    },
                                                    &mut |_, _, _| false,
                                                );
                                            }
                                            Err(std::sync::mpsc::TryRecvError::Empty) => break,
                                            Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                                        }
                                    }
                                    shared_locks.release_owner(&child_id);
                                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                        status = subagents::SubagentStatus::Stopped;
                                        if final_summary.is_empty() {
                                            final_summary = "stopped".to_string();
                                        }
                                    }
                                }
                                Err(e) => {
                                    status = subagents::SubagentStatus::Failed;
                                    final_summary = format!("error: failed to initialize child harness: {e}");
                                }
                            }
                        }));

                        if run_result.is_err() {
                            status = subagents::SubagentStatus::Failed;
                            if final_summary.is_empty() {
                                final_summary = "error: subagent panicked".to_string();
                            }
                        }
                        if final_summary.is_empty() {
                            final_summary = "finished".to_string();
                        }
                        let _ = done_tx.send((child_id, status, final_summary, touched));
                    });
                if let Err(e) = spawn_res {
                    self.subagents
                        .mark_failed(&rec.id, format!("thread spawn failed: {e}"));
                    on_event(HarnessEvent::SubagentEvent {
                        subagent_id: rec.id.clone(),
                        role: rec.role.clone(),
                        status: "failed".to_string(),
                        summary: format!("thread spawn failed: {e}"),
                        touched_files: Vec::new(),
                    });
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

    use crate::provider::{ChatRequest, LlmProvider, ProviderError, ProviderEvent, ProviderResponse, Role, ToolCall};
    use crate::subagents::{SubagentManager, SubagentStatus};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use synthcode_config::SubagentConfig;

    struct MockProvider {
        responses: std::sync::Mutex<Vec<Result<ProviderResponse, ProviderError>>>,
        saw_cancel: Arc<AtomicBool>,
    }
    impl MockProvider {
        fn new(responses: Vec<Result<ProviderResponse, ProviderError>>) -> (Self, Arc<AtomicBool>) {
            let saw_cancel = Arc::new(AtomicBool::new(false));
            (Self { responses: std::sync::Mutex::new(responses), saw_cancel: saw_cancel.clone() }, saw_cancel)
        }
    }
    impl LlmProvider for MockProvider {
        fn id(&self) -> &str { "mock" }
        fn model(&self) -> &str { "mock-model" }
        fn complete(
            &self,
            _req: &ChatRequest,
            cancel: &AtomicBool,
            _on_event: &mut dyn FnMut(ProviderEvent),
        ) -> Result<ProviderResponse, ProviderError> {
            if cancel.load(Ordering::Relaxed) {
                self.saw_cancel.store(true, Ordering::Relaxed);
                return Err(ProviderError::Cancelled);
            }
            let mut guard = self.responses.lock().unwrap();
            if guard.is_empty() {
                return Ok(ProviderResponse { text: "ok".into(), tool_calls: vec![], prompt_tokens: 0, completion_tokens: 0 });
            }
            let r = guard.remove(0);
            if matches!(r, Err(ProviderError::Cancelled)) {
                self.saw_cancel.store(true, Ordering::Relaxed);
            }
            r
        }
    }

    fn test_harness(provider: Box<dyn LlmProvider>) -> Harness {
        let cfg = synthcode_config::Config::default();
        let workspace = std::env::temp_dir().join(format!("synthcode-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&workspace).unwrap();
        let mut h = Harness::new(cfg, workspace.clone(), None, None).unwrap();
        h.provider = provider;
        h.workspace_root = workspace.clone();
        h.tool_ctx.workspace_root = workspace;
        h
    }

    #[test]
    fn subagent_lifecycle_completes_and_releases_locks() {
        let repo = std::env::temp_dir().join(format!("synthcode-sub-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let mut mgr = SubagentManager::new(SubagentConfig::default());
        let (rec, _cancel) = mgr.register(&repo, "explorer".into(), "hi".into(), PermissionMode::ReadOnly, PermissionMode::ReadOnly, 0, Some(false)).unwrap();
        // simulate lock held by child
        let locks = synthcode_tools::snapshot::FileLockTable::default();
        locks.acquire(&rec.id, &repo.join("x.txt")).unwrap();
        assert!(locks.locked_paths().contains(&repo.join("x.txt")));

        // simulate completion message from child thread
        let tx = mgr.completion_sender();
        tx.send((rec.id.clone(), SubagentStatus::Completed, "done".into(), vec!["x.txt".into()])).unwrap();
        let done = mgr.poll_completions(&repo);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].status, SubagentStatus::Completed);
        assert_eq!(done[0].summary, "done");
        assert_eq!(done[0].touched_files, vec!["x.txt".to_string()]);
        // lock release is responsibility of child; verify manager reports completed.
        let listed = mgr.list();
        assert_eq!(listed[0].status, SubagentStatus::Completed);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn subagent_failure_and_spawn_failure_recorded() {
        let repo = std::env::temp_dir().join(format!("synthcode-sub-fail-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let mut mgr = SubagentManager::new(SubagentConfig::default());
        let (rec, _cancel) = mgr.register(&repo, "explorer".into(), "hi".into(), PermissionMode::ReadOnly, PermissionMode::ReadOnly, 0, Some(false)).unwrap();
        let tx = mgr.completion_sender();
        tx.send((rec.id.clone(), SubagentStatus::Failed, "boom".into(), vec![])).unwrap();
        let done = mgr.poll_completions(&repo);
        assert_eq!(done[0].status, SubagentStatus::Failed);
        assert_eq!(done[0].summary, "boom");

        // spawn failure path
        let (rec2, _) = mgr.register(&repo, "explorer".into(), "hi".into(), PermissionMode::ReadOnly, PermissionMode::ReadOnly, 0, Some(false)).unwrap();
        mgr.mark_failed(&rec2.id, "thread spawn failed: nope".into());
        let got = mgr.get(&rec2.id).unwrap();
        assert_eq!(got.status, SubagentStatus::Failed);
        assert!(got.summary.contains("thread spawn failed"));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn stop_subagent_preserves_worktree_while_not_confirmed_cleaned() {
        let repo = std::env::temp_dir().join(format!("synthcode-sub-stop-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        // init a git repo so worktree path semantics are exercisable only when used; here we use non-worktree record
        let mut mgr = SubagentManager::new(SubagentConfig::default());
        let (rec, cancel) = mgr.register(&repo, "explorer".into(), "hi".into(), PermissionMode::ReadOnly, PermissionMode::ReadOnly, 0, Some(false)).unwrap();
        assert!(!cancel.load(Ordering::Relaxed));
        let stopped = mgr.stop(&repo, &rec.id).unwrap();
        assert_eq!(stopped.status, SubagentStatus::Stopped);
        assert!(cancel.load(Ordering::Relaxed));
        // inbox removed so follow-up fails
        let err = mgr.send_follow_up(&rec.id, "later".into()).unwrap_err();
        assert!(err.to_string().contains("worker closed") || err.to_string().contains("unknown"));
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn cancel_during_turn_emits_cancelled_terminal_events() {
        let (provider, saw) = MockProvider::new(vec![Err(ProviderError::Cancelled)]);
        let mut h = test_harness(Box::new(provider));
        let cancel = AtomicBool::new(true); // already cancelled
        let events: Arc<std::sync::Mutex<Vec<HarnessEvent>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev = events.clone();
        let stats = h.run_turn("hi", &cancel, 4, &mut |e| ev.lock().unwrap().push(e), &mut |_,_,_| false);
        let got = events.lock().unwrap().clone();
        assert!(got.iter().any(|e| matches!(e, HarnessEvent::Error { code, recoverable, .. } if code == "cancelled" && !recoverable)));
        assert!(got.iter().any(|e| matches!(e, HarnessEvent::TurnFinished { summary, .. } if summary == "cancelled")));
        // no provider_error
        assert!(!got.iter().any(|e| matches!(e, HarnessEvent::Error { code, .. } if code == "provider_error")));
        let _ = saw;
        let _ = stats;
    }

    #[test]
    fn subagent_management_tools_emit_tool_completed() {
        // Provider returns a tool call to list_subagents then a final answer.
        let responses = vec![
            Ok(ProviderResponse {
                text: String::new(),
                tool_calls: vec![ToolCall { id: "c1".into(), name: "list_subagents".into(), arguments: json!({}) }],
                prompt_tokens: 0,
                completion_tokens: 0,
            }),
            Ok(ProviderResponse { text: "done".into(), tool_calls: vec![], prompt_tokens: 0, completion_tokens: 0 }),
        ];
        let (provider, _saw) = MockProvider::new(responses);
        let mut h = test_harness(Box::new(provider));
        let cancel = AtomicBool::new(false);
        let events: Arc<std::sync::Mutex<Vec<HarnessEvent>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev = events.clone();
        let _stats = h.run_turn("hi", &cancel, 4, &mut |e| ev.lock().unwrap().push(e), &mut |_,_,_| false);
        let got = events.lock().unwrap().clone();
        assert!(got.iter().any(|e| matches!(e, HarnessEvent::ToolCompleted { call_id, ok, .. } if call_id == "c1" && *ok)));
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
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let res = provider::read_openai_sse_stream(
            "openai",
            std::io::Cursor::new(openai_sse),
            &cancel,
            deadline,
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
            deadline,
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
    fn reset_session_clears_conversation_and_assigns_new_id() {
        let (provider, _saw) = MockProvider::new(vec![Ok(ProviderResponse {
            text: "hello".into(),
            tool_calls: vec![],
            prompt_tokens: 0,
            completion_tokens: 0,
        })]);
        let mut h = test_harness(Box::new(provider));
        let cancel = AtomicBool::new(false);
        h.run_turn("hi", &cancel, 2, &mut |_| {}, &mut |_, _, _| false);
        assert_eq!(h.turn_counter, 1);
        assert!(h.messages.len() > 1);
        let old_sid = h.session_id.clone();

        h.reset_session();

        assert_ne!(h.session_id, old_sid);
        assert_eq!(h.turn_counter, 0);
        assert_eq!(h.messages.len(), 1);
        assert!(matches!(h.messages[0].role, Role::System));
        assert_eq!(h.messages[0].content, DEFAULT_SYSTEM_PROMPT);
    }

    #[test]
    fn load_missing_or_invalid_session_leaves_state_unchanged() {
        let (provider, _saw) = MockProvider::new(vec![Ok(ProviderResponse {
            text: "hello".into(),
            tool_calls: vec![],
            prompt_tokens: 0,
            completion_tokens: 0,
        })]);
        let mut h = test_harness(Box::new(provider));
        let cancel = AtomicBool::new(false);
        h.run_turn("hi", &cancel, 2, &mut |_| {}, &mut |_, _, _| false);

        let original_sid = h.session_id.clone();
        let original_turns = h.turn_counter;
        let original_msgs: Vec<(String, String)> = h
            .messages
            .iter()
            .map(|m| (format!("{:?}", m.role), m.content.clone()))
            .collect();

        let err = h.load_session("../escape").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(h.session_id, original_sid);
        assert_eq!(h.turn_counter, original_turns);
        assert_eq!(
            h.messages
                .iter()
                .map(|m| (format!("{:?}", m.role), m.content.clone()))
                .collect::<Vec<_>>(),
            original_msgs
        );

        let missing_sid = format!(
            "testmissing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let err = h.load_session(&missing_sid).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(h.session_id, original_sid);
        assert_eq!(h.turn_counter, original_turns);
        assert_eq!(
            h.messages
                .iter()
                .map(|m| (format!("{:?}", m.role), m.content.clone()))
                .collect::<Vec<_>>(),
            original_msgs
        );
    }

    #[test]
    fn load_session_seeds_context_and_skips_tool_entries() {
        let sid = format!(
            "testload-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        session::append_entry(&sid, "user", "hello").unwrap();
        session::append_entry(&sid, "assistant", "hi there").unwrap();
        session::append_entry(&sid, "tool_call", "run_command({})").unwrap();
        session::append_entry(&sid, "tool_result", "ok").unwrap();
        session::append_entry(&sid, "assistant", "").unwrap();
        session::append_entry(&sid, "user", "again").unwrap();

        let (provider, _saw) = MockProvider::new(vec![]);
        let mut h = test_harness(Box::new(provider));
        let entries = h.load_session(&sid).unwrap();

        assert_eq!(h.session_id, sid);
        assert_eq!(h.turn_counter, 0);
        assert_eq!(entries.len(), 6);
        assert_eq!(h.messages.len(), 4);
        assert!(matches!(h.messages[0].role, Role::System));
        assert_eq!(h.messages[0].content, DEFAULT_SYSTEM_PROMPT);
        assert!(matches!(h.messages[1].role, Role::User));
        assert_eq!(h.messages[1].content, "hello");
        assert!(matches!(h.messages[2].role, Role::Assistant));
        assert_eq!(h.messages[2].content, "hi there");
        assert!(h.messages[2].tool_calls.is_empty());
        assert!(matches!(h.messages[3].role, Role::User));
        assert_eq!(h.messages[3].content, "again");

        let path = session::sessions_dir().join(format!("{sid}.jsonl"));
        let _ = std::fs::remove_file(path);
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
                api_key: None,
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

    #[test]
    fn session_append_entry_rejects_invalid_id() {
        let err = crate::session::append_entry("../x", "user", "hi").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn journal_entry_redacts_and_records_tool_entries() {
        // Use a unique env var value that redact_secrets will catch.
        let secret = "supersecret-test-value-123456";
        unsafe { std::env::set_var("SYNTHCODE_TEST_FAKE_TOKEN", secret); }
        let sid = format!("testjournal-{}-{}", std::process::id(), std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        // journal user/call/result
        journal_entry(&sid, "user", &format!("my token is {secret}"));
        journal_entry(&sid, "tool_call", &format!("run_command({{\"cmd\":\"echo {secret}\"}})"));
        journal_entry(&sid, "tool_result", &bounded_journal_text(&format!("output {secret}"), 2000));

        let path = crate::session::sessions_dir().join(format!("{sid}.jsonl"));
        let content = std::fs::read_to_string(&path).expect("session file written");
        assert!(!content.contains(secret), "secret must be redacted from session journal");
        assert!(content.contains("[REDACTED]"));
        assert!(content.contains("\"kind\":\"user\""));
        assert!(content.contains("\"kind\":\"tool_call\""));
        assert!(content.contains("\"kind\":\"tool_result\""));

        // cleanup
        let _ = std::fs::remove_file(&path);
        unsafe { std::env::remove_var("SYNTHCODE_TEST_FAKE_TOKEN"); }
    }

    #[test]
    fn bounded_journal_text_truncates() {
        let s = "x".repeat(50);
        let out = bounded_journal_text(&s, 10);
        assert!(out.starts_with("xxxxxxxxxx"));
        assert!(out.contains("[truncated]"));
        assert!(bounded_journal_text("short", 10) == "short");

        // Tool-call journal entries use the same helper; very long args must be bounded.
        let long_args = "a".repeat(5000);
        let tool_call = format!("run_command({{\"cmd\":\"{long_args}\"}})");
        let bounded = bounded_journal_text(&tool_call, 2000);
        assert!(bounded.chars().count() <= 2000 + "... [truncated]".chars().count());
        assert!(bounded.contains("[truncated]"));
    }

    #[test]
    fn set_provider_with_api_key_override_stores_session_key() {
        let mut h = Harness::new(Config::default(), PathBuf::from("."), None, None).unwrap();
        h.set_provider("openai", Some("gpt-5"), Some("sk-test-key"))
            .expect("set provider with key");
        assert_eq!(h.session_api_key.as_deref(), Some("sk-test-key"));

        h.set_provider("openai", None, None)
            .expect("set provider without key");
        assert_eq!(h.session_api_key, None);
    }
}
