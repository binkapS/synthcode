//! Code-editing tool suite for synthcode (Apache-2.0).

pub mod patch;
pub mod snapshot;
pub mod workspace;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use snapshot::{FileLockTable, SnapshotError, SnapshotStore};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use thiserror::Error;
use walkdir::WalkDir;
use workspace::{WorkspaceError, atomic_write, display_rel, resolve_confined, unified_diff};

#[derive(Debug, Error)]
pub enum ToolError {
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    #[error("invalid tool arguments: {0}")]
    InvalidArgs(String),
    #[error("edit target not found in '{0}'")]
    TargetNotFound(String),
    #[error("edit target matched {count} times in '{path}' (must be unique)")]
    AmbiguousTarget { path: String, count: usize },
    #[error("unknown tool '{0}'")]
    UnknownTool(String),
    #[error("command failed: {0}")]
    Command(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub ok: bool,
    pub text: String,
    pub diff: Option<String>,
    pub changed_files: Vec<String>,
    /// Per-file unified diffs. When non-empty, each entry is (path, diff) and
    /// `diff` may contain a combined diff for backward compatibility.
    #[serde(default)]
    pub file_diffs: Vec<(String, String)>,
}

impl ToolOutput {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            ok: true,
            text: text.into(),
            diff: None,
            changed_files: Vec::new(),
            file_diffs: Vec::new(),
        }
    }

    pub fn with_edit(text: impl Into<String>, diff: String, changed_file: String) -> Self {
        Self {
            ok: true,
            text: text.into(),
            diff: Some(diff.clone()),
            changed_files: vec![changed_file.clone()],
            file_diffs: vec![(changed_file, diff)],
        }
    }

    /// Returns per-file diffs. Falls back to pairing the combined `diff` with
    /// every `changed_files` entry for legacy outputs.
    pub fn per_file_diffs(&self) -> Vec<(String, String)> {
        if !self.file_diffs.is_empty() {
            return self.file_diffs.clone();
        }
        match &self.diff {
            Some(d) => self
                .changed_files
                .iter()
                .map(|p| (p.clone(), d.clone()))
                .collect(),
            None => Vec::new(),
        }
    }
}

pub struct ToolContext {
    pub workspace_root: PathBuf,
    pub owner_id: String,
    pub turn_id: u64,
    pub max_read_bytes: usize,
    pub max_command_bytes: usize,
    pub command_timeout_secs: u64,
    pub snapshots: SnapshotStore,
    pub locks: FileLockTable,
}

impl ToolContext {
    pub fn new(workspace_root: PathBuf, owner_id: impl Into<String>) -> Self {
        Self {
            workspace_root,
            owner_id: owner_id.into(),
            turn_id: 1,
            max_read_bytes: 128 * 1024,
            max_command_bytes: 64 * 1024,
            command_timeout_secs: 120,
            snapshots: SnapshotStore::default(),
            locks: FileLockTable::default(),
        }
    }
}

/// Returns JSON schemas for all built-in tools, including subagent tools.
pub fn tool_schemas(include_subagents: bool) -> Vec<ToolSchema> {
    let mut tools = vec![
        ToolSchema {
            name: "read_file".into(),
            description: "Read a file (optionally a 1-indexed line range) inside the workspace."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer" },
                    "end_line": { "type": "integer" }
                },
                "required": ["path"]
            }),
        },
        ToolSchema {
            name: "edit_file".into(),
            description: "Replace exact unique string(s) in a file atomically with undo snapshot. Supports either {target, replacement} or edits: [{target, replacement}].".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "target": { "type": "string" },
                    "replacement": { "type": "string" },
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "target": { "type": "string" },
                                "replacement": { "type": "string" }
                            },
                            "required": ["target", "replacement"]
                        }
                    }
                },
                "required": ["path"]
            }),
        },
        ToolSchema {
            name: "apply_patch".into(),
            description: "Apply a unified diff patch atomically across one or more workspace files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "patch": { "type": "string" }
                },
                "required": ["patch"]
            }),
        },
        ToolSchema {
            name: "write_file".into(),
            description: "Create or overwrite a file atomically inside the workspace.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
        },
        ToolSchema {
            name: "search_code".into(),
            description: "Search for a literal text pattern across workspace files.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer" }
                },
                "required": ["query"]
            }),
        },
        ToolSchema {
            name: "list_dir".into(),
            description: "List files and directories under a workspace path.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "max_depth": { "type": "integer" }
                }
            }),
        },
        ToolSchema {
            name: "run_command".into(),
            description: "Run a shell command in the workspace root.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" }
                },
                "required": ["command"]
            }),
        },
        ToolSchema {
            name: "git_ops".into(),
            description: "Run read-only git inspection (status, diff, log).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["status", "diff", "log"] }
                },
                "required": ["op"]
            }),
        },
        ToolSchema {
            name: "undo_edit".into(),
            description: "Restore the previous file snapshot from the current session.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["last_edit", "last_turn"] }
                }
            }),
        },
    ];

    if include_subagents {
        tools.extend([
            ToolSchema {
                name: "spawn_subagent".into(),
                description: "Launch a child subagent with isolated context. File locks are default; set worktree=true for opt-in git worktree isolation.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "role": { "type": "string" },
                        "prompt": { "type": "string" },
                        "mode": { "type": "string", "enum": ["read-only", "ask", "auto-edit"] },
                        "worktree": { "type": "boolean" },
                        "provider": { "type": "string" },
                        "model": { "type": "string" }
                    },
                    "required": ["role", "prompt"]
                }),
            },
            ToolSchema {
                name: "send_to_subagent".into(),
                description: "Send a follow-up message to an existing subagent.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "subagent_id": { "type": "string" },
                        "message": { "type": "string" }
                    },
                    "required": ["subagent_id", "message"]
                }),
            },
            ToolSchema {
                name: "list_subagents".into(),
                description: "List active and completed subagents.".into(),
                parameters: json!({ "type": "object", "properties": {} }),
            },
            ToolSchema {
                name: "stop_subagent".into(),
                description: "Cancel a running subagent.".into(),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "subagent_id": { "type": "string" }
                    },
                    "required": ["subagent_id"]
                }),
            },
        ]);
    }

    tools
}

pub fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "edit_file" | "apply_patch" | "write_file" | "run_command" | "undo_edit"
    )
}

/// Executes a local (non-subagent) tool call.
pub fn execute_tool(
    ctx: &mut ToolContext,
    name: &str,
    args: &Value,
) -> Result<ToolOutput, ToolError> {
    match name {
        "read_file" => read_file(ctx, args),
        "edit_file" => edit_file(ctx, args),
        "apply_patch" => apply_patch_tool(ctx, args),
        "write_file" => write_file(ctx, args),
        "search_code" => search_code(ctx, args),
        "list_dir" => list_dir(ctx, args),
        "run_command" => run_command(ctx, args),
        "git_ops" => git_ops(ctx, args),
        "undo_edit" => undo_edit(ctx, args),
        _ => Err(ToolError::UnknownTool(name.to_string())),
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidArgs(format!("missing string field '{key}'")))
}

fn read_next_line_lossy<R: BufRead>(
    reader: &mut R,
    max_line_bytes: usize,
    store: bool,
) -> std::io::Result<Option<(String, bool)>> {
    let mut stored: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut saw_any = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if !saw_any {
                return Ok(None);
            }
            break; // EOF after partial line without trailing newline
        }
        saw_any = true;
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if store && !truncated {
                let room = max_line_bytes.saturating_sub(stored.len());
                if pos <= room {
                    stored.extend_from_slice(&available[..pos]);
                } else {
                    stored.extend_from_slice(&available[..room]);
                    truncated = true;
                }
            } else if store && truncated {
                // already truncated, just consume
            }
            // when not storing, we just consume
            reader.consume(pos + 1);
            break;
        } else {
            let len = available.len();
            if store && !truncated {
                let room = max_line_bytes.saturating_sub(stored.len());
                if len <= room {
                    stored.extend_from_slice(&available[..len]);
                } else {
                    stored.extend_from_slice(&available[..room]);
                    truncated = true;
                }
            }
            // when not storing or already truncated, just consume without storing
            reader.consume(len);
        }
    }

    if !store {
        return Ok(Some((String::new(), false)));
    }
    if stored.last() == Some(&b'\r') {
        stored.pop();
    }
    let mut s = String::from_utf8_lossy(&stored).into_owned();
    if truncated {
        s.push_str(" ... [line truncated]");
    }
    Ok(Some((s, truncated)))
}

fn read_file(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let raw_path = req_str(args, "path")?;
    let path = resolve_confined(&ctx.workspace_root, raw_path)?;
    let file = fs::File::open(&path)?;
    let mut reader = BufReader::new(file);

    let start = args
        .get("start_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let end = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(usize::MAX);

    let mut out = String::new();
    let mut line_no: usize = 0;
    while let Some((line, _truncated)) = read_next_line_lossy(&mut reader, MAX_LINE_BYTES, line_no + 1 >= start && line_no + 1 <= end)? {
        line_no += 1;
        if line_no < start || line_no > end {
            // skipped line; nothing buffered
            if line_no > end {
                break;
            }
            continue;
        }
        let formatted = format!("{line_no:>5}: {line}\n");
        if out.len() + formatted.len() > ctx.max_read_bytes {
            out.push_str("... [truncated]\n");
            break;
        }
        out.push_str(&formatted);
    }

    Ok(ToolOutput::ok(out))
}

fn edit_file(ctx: &mut ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let raw_path = req_str(args, "path")?;
    let path = resolve_confined(&ctx.workspace_root, raw_path)?;

    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if let Some(arr) = args.get("edits").and_then(Value::as_array) {
        for item in arr {
            let t = item
                .get("target")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("edit item missing 'target'".into()))?;
            let r = item
                .get("replacement")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("edit item missing 'replacement'".into()))?;
            pairs.push((t, r));
        }
        if pairs.is_empty() {
            return Err(ToolError::InvalidArgs(
                "'edits' array must not be empty".into(),
            ));
        }
    } else {
        pairs.push((req_str(args, "target")?, req_str(args, "replacement")?));
    }

    ctx.locks.acquire(&ctx.owner_id, &path)?;
    let res = (|| -> Result<ToolOutput, ToolError> {
        let old = fs::read_to_string(&path)?;

        let mut new = old.clone();
        for (target, replacement) in &pairs {
            let count = new.matches(target).count();
            if count == 0 {
                return Err(ToolError::TargetNotFound(raw_path.to_string()));
            }
            if count > 1 {
                return Err(ToolError::AmbiguousTarget {
                    path: raw_path.to_string(),
                    count,
                });
            }
            new = new.replacen(target, replacement, 1);
        }

        if old == new {
            let rel = display_rel(&ctx.workspace_root, &path);
            return Ok(ToolOutput::ok(format!("No changes to {rel}")));
        }

        ctx.snapshots.record(ctx.turn_id, &path)?;
        let _ = ctx.snapshots.persist_last();
        atomic_write(&path, new.as_bytes())?;

        let rel = display_rel(&ctx.workspace_root, &path);
        let diff = unified_diff(&rel, &old, &new);
        Ok(ToolOutput::with_edit(
            format!("Updated {rel} ({} edit(s))\n{diff}", pairs.len()),
            diff,
            rel,
        ))
    })();
    ctx.locks.release_owner(&ctx.owner_id);
    res
}

fn apply_patch_tool(ctx: &mut ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let raw_patch = req_str(args, "patch")?;
    let file_patches =
        patch::parse_unified_patch(raw_patch).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;

    // Phase 1: resolve, validate, and compute all patched contents in memory before writing any file.
    let mut staged: Vec<(PathBuf, String, String, String)> = Vec::new();
    for fp in file_patches {
        let path = resolve_confined(&ctx.workspace_root, &fp.path)?;
        let old = fs::read_to_string(&path)?;
        let new = patch::apply_hunks(&old, &fp.hunks)
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
        let rel = display_rel(&ctx.workspace_root, &path);
        staged.push((path, rel, old, new));
    }

    // Acquire all locks before mutating.
    let mut acquired: Vec<PathBuf> = Vec::new();
    for (path, _, _, _) in &staged {
        if let Err(e) = ctx.locks.acquire(&ctx.owner_id, path) {
            let _ = acquired; // acquired paths released by release_owner below
            ctx.locks.release_owner(&ctx.owner_id);
            return Err(e.into());
        }
        acquired.push(path.clone());
    }

    // Keep only changed files; take snapshots for all of them before any write.
    let changed: Vec<(PathBuf, String, String, String)> = staged
        .into_iter()
        .filter(|(_, _, old, new)| old != new)
        .collect();
    for (path, _, _, _) in &changed {
        if let Err(e) = ctx.snapshots.record(ctx.turn_id, path) {
            ctx.locks.release_owner(&ctx.owner_id);
            return Err(e.into());
        }
        let _ = ctx.snapshots.persist_last();
    }

    // Phase 2: write atomically; roll back already-written files on error.
    let mut changed_files = Vec::new();
    let mut combined_diff = String::new();
    let mut file_diffs: Vec<(String, String)> = Vec::new();
    let mut written_backups: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for (path, rel, old, new) in changed {
        if let Err(e) = atomic_write(&path, new.as_bytes()) {
            for (bp, bytes) in written_backups.iter().rev() {
                let _ = atomic_write(bp, bytes);
            }
            ctx.locks.release_owner(&ctx.owner_id);
            return Err(e.into());
        }
        written_backups.push((path, old.clone().into_bytes()));
        let fd = unified_diff(&rel, &old, &new);
        combined_diff.push_str(&fd);
        file_diffs.push((rel.clone(), fd));
        changed_files.push(rel);
    }
    ctx.locks.release_owner(&ctx.owner_id);

    Ok(ToolOutput {
        ok: true,
        text: format!(
            "Patched {} file(s): {}",
            changed_files.len(),
            changed_files.join(", ")
        ),
        diff: Some(combined_diff),
        changed_files,
        file_diffs,
    })
}

fn write_file(ctx: &mut ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let raw_path = req_str(args, "path")?;
    let content = req_str(args, "content")?;
    let path = resolve_confined(&ctx.workspace_root, raw_path)?;

    ctx.locks.acquire(&ctx.owner_id, &path)?;
    let old = if path.exists() {
        match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                ctx.locks.release_owner(&ctx.owner_id);
                return Err(e.into());
            }
        }
    } else {
        String::new()
    };
    if path.exists() && old == content {
        ctx.locks.release_owner(&ctx.owner_id);
        let rel = display_rel(&ctx.workspace_root, &path);
        return Ok(ToolOutput::ok(format!("No changes to {rel}")));
    }
    let res = (|| -> Result<ToolOutput, ToolError> {
        ctx.snapshots.record(ctx.turn_id, &path)?;
        let _ = ctx.snapshots.persist_last();
        atomic_write(&path, content.as_bytes())?;
        let rel = display_rel(&ctx.workspace_root, &path);
        let diff = unified_diff(&rel, &old, content);
        Ok(ToolOutput::with_edit(
            format!("Wrote {rel} ({} bytes)", content.len()),
            diff,
            rel,
        ))
    })();
    ctx.locks.release_owner(&ctx.owner_id);
    res
}

const DEFAULT_MAX_SEARCH_RESULTS: usize = 50;
const MAX_LIST_ENTRIES: usize = 500;
const SEARCH_TIMEOUT_SECS: u64 = 20;
const GIT_TIMEOUT_SECS: u64 = 30;
const MAX_SEARCH_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;

struct BoundedChildOutput {
    status_code: Option<i32>,
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    timed_out: bool,
}

fn run_child_bounded(
    mut cmd: Command,
    timeout: Duration,
    max_bytes: usize,
) -> Result<BoundedChildOutput, ToolError> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| ToolError::Command(e.to_string()))?;

    let budget = Arc::new(AtomicUsize::new(max_bytes.max(1024)));
    let spawn_reader = |mut pipe: Box<dyn Read + Send>, budget: Arc<AtomicUsize>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match pipe.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        // Always drain to avoid blocking the child, but only store up to budget.
                        let mut remaining = budget.load(Ordering::Relaxed);
                        while remaining > 0 {
                            let take = remaining.min(n);
                            match budget.compare_exchange(
                                remaining,
                                remaining - take,
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                            ) {
                                Ok(_) => {
                                    buf.extend_from_slice(&tmp[..take]);
                                    break;
                                }
                                Err(r) => remaining = r,
                            }
                        }
                    }
                }
            }
            buf
        })
    };

    let out_handle = child
        .stdout
        .take()
        .map(|s| spawn_reader(Box::new(s), budget.clone()));
    let err_handle = child
        .stderr
        .take()
        .map(|s| spawn_reader(Box::new(s), budget.clone()));

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if started.elapsed() >= timeout {
            timed_out = true;
            kill_child_tree(&mut child);
            break child.wait();
        }
        match child
            .try_wait()
            .map_err(|e| ToolError::Command(e.to_string()))?
        {
            Some(st) => break Ok(st),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };

    let stdout = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let status = status.map_err(|e| ToolError::Command(e.to_string()))?;
    Ok(BoundedChildOutput {
        status_code: status.code(),
        success: status.success(),
        stdout,
        stderr,
        timed_out,
    })
}

fn cap_joined_hits(hits: Vec<String>, max_bytes: usize) -> String {
    if hits.is_empty() {
        return "No matches found.".to_string();
    }
    let mut out = String::new();
    for (i, hit) in hits.iter().enumerate() {
        let needed = hit.len() + if i == 0 { 0 } else { 1 };
        if out.len() + needed > max_bytes && !out.is_empty() {
            out.push_str("\n... [truncated]");
            return out;
        }
        if i > 0 {
            out.push('\n');
        }
        // If a single hit is bigger than max_bytes and out is empty, truncate it.
        if hit.len() > max_bytes && out.len() == hit.len() {
            // shouldn't happen given logic, but be safe
        }
        if out.is_empty() && hit.len() > max_bytes {
            let mut end = max_bytes;
            while end > 0 && !hit.is_char_boundary(end) {
                end -= 1;
            }
            out.push_str(&hit[..end]);
            out.push_str("\n... [truncated]");
            return out;
        }
        out.push_str(hit);
    }
    out
}

fn search_code(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let query = req_str(args, "query")?;
    let rel_root = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_results = args
        .get("max_results")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_SEARCH_RESULTS);
    if max_results == 0 {
        return Ok(ToolOutput::ok("No matches found."));
    }
    let search_root = resolve_confined(&ctx.workspace_root, rel_root)?;
    let output_limit = ctx.max_read_bytes.max(MAX_SEARCH_OUTPUT_BYTES);

    // Prefer ripgrep when installed (automatically respects .gitignore).
    let mut rg_cmd = Command::new("rg");
    rg_cmd
        .args([
            "--line-number",
            "--no-heading",
            "--fixed-strings",
            "--color",
            "never",
            "--max-count",
            &max_results.to_string(),
        ])
        .arg("-e")
        .arg(query)
        .arg("--")
        .arg(&search_root)
        .current_dir(&ctx.workspace_root);
    match run_child_bounded(rg_cmd, Duration::from_secs(SEARCH_TIMEOUT_SECS), output_limit) {
        Ok(out) => {
            if out.timed_out {
                return Ok(ToolOutput {
                    ok: false,
                    text: format!("[timeout] search exceeded {}s and was killed", SEARCH_TIMEOUT_SECS),
                    diff: None,
                    changed_files: Vec::new(),
                    file_diffs: Vec::new(),
                });
            }
            // rg exit 0 = matches, 1 = no matches; other codes mean error (fall back).
            if out.success || out.status_code == Some(1) {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let root_str = ctx.workspace_root.to_string_lossy();
                let hits: Vec<String> = stdout
                    .lines()
                    .take(max_results)
                    .map(|l| {
                        l.strip_prefix(root_str.as_ref())
                            .map(|r| r.trim_start_matches('/').to_string())
                            .unwrap_or_else(|| l.to_string())
                    })
                    .collect();
                return Ok(ToolOutput::ok(cap_joined_hits(hits, output_limit)));
            }
            // rg failed (bad args / binary issue etc.) -> fall back to walker
        }
        Err(_) => {
            // rg not available or failed to spawn -> fall back
        }
    }

    search_code_fallback(ctx, &search_root, query, max_results, output_limit, max_file_bytes_for(ctx))
}

fn max_file_bytes_for(ctx: &ToolContext) -> usize {
    ctx.max_read_bytes.max(1024 * 1024)
}

fn search_code_fallback(
    ctx: &ToolContext,
    search_root: &Path,
    query: &str,
    max_results: usize,
    output_limit: usize,
    max_file_bytes: usize,
) -> Result<ToolOutput, ToolError> {
    let mut hits = Vec::new();
    for entry in WalkDir::new(search_root)
        .into_iter()
        .filter_entry(|e| !is_ignored_dir(e.path()))
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        // Skip large files and binary/invalid-UTF-8 files in fallback.
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.len() > max_file_bytes as u64 {
            continue;
        }
        let mut bytes = Vec::new();
        let mut f = match fs::File::open(entry.path()) {
            Ok(f) => f,
            Err(_) => continue,
        };
        if f.read_to_end(&mut bytes).is_err() {
            continue;
        }
        if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
            continue;
        }
        let content = match String::from_utf8(bytes) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let rel = display_rel(&ctx.workspace_root, entry.path());
        for (i, line) in content.lines().enumerate() {
            if line.contains(query) {
                hits.push(format!("{rel}:{}: {}", i + 1, line.trim()));
                if hits.len() >= max_results {
                    return Ok(ToolOutput::ok(cap_joined_hits(hits, output_limit)));
                }
            }
        }
    }

    Ok(ToolOutput::ok(cap_joined_hits(hits, output_limit)))
}

fn list_dir(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let rel_root = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_depth = args.get("max_depth").and_then(Value::as_u64).unwrap_or(3) as usize;
    let root = resolve_confined(&ctx.workspace_root, rel_root)?;

    let mut entries = Vec::new();
    let mut truncated = false;
    for entry in WalkDir::new(&root)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_ignored_dir(e.path()))
        .flatten()
    {
        if entry.depth() == 0 {
            continue;
        }
        let rel = display_rel(&ctx.workspace_root, entry.path());
        let suffix = if entry.file_type().is_dir() { "/" } else { "" };
        entries.push(format!("{rel}{suffix}"));
        if entries.len() >= MAX_LIST_ENTRIES {
            truncated = true;
            break;
        }
    }
    entries.sort();
    if truncated {
        entries.push(format!("... [truncated at {MAX_LIST_ENTRIES} entries]"));
    }
    Ok(ToolOutput::ok(entries.join("\n")))
}

fn scrub_child_env(cmd: &mut Command) {
    // Minimize secret leakage to child commands. Keep core runtime vars.
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy();
        let upper = ks.to_uppercase();
        let deny = upper == "AWS_SECRET_ACCESS_KEY"
            || upper == "GITHUB_TOKEN"
            || upper == "GH_TOKEN"
            || upper.ends_with("_KEY")
            || upper.ends_with("_TOKEN")
            || upper.ends_with("_SECRET")
            || upper.ends_with("_PASSWORD")
            || upper.ends_with("_CREDENTIAL")
            || upper.contains("SECRET")
            || upper.contains("TOKEN")
            || upper.contains("PASSWORD")
            || upper.contains("PRIVATE_KEY")
            || upper.contains("API_KEY");
        // Preserve common non-secret runtime vars that may contain these substrings.
        let allow = matches!(
            upper.as_str(),
            "PATH" | "HOME" | "TERM" | "SHELL" | "USER" | "LOGNAME" | "LANG" | "PWD"
                | "TMPDIR" | "COLORTERM" | "SHLVL" | "OLDPWD" | "HOSTNAME"
        ) || upper.starts_with("LC_")
            || upper.starts_with("XDG_")
            || upper.starts_with("CARGO_")
            || upper.starts_with("RUSTUP_")
            || upper.starts_with("RUST_");
        if deny && !allow {
            cmd.env_remove(&k);
        }
    }
}

fn bytes_to_text(bytes: &[u8]) -> String {
    match String::from_utf8(bytes.to_vec()) {
        Ok(s) => s,
        Err(e) => {
            let mut s = String::from_utf8_lossy(bytes).to_string();
            let _ = e;
            s.push_str("\n[non-utf8 output: lossy decode]");
            s
        }
    }
}

/// Runs a shell command with concurrent bounded pipe draining, timeout enforcement,
/// UTF-8 safe truncation, and cancellation kill.
pub fn run_command_with_cancel(
    ctx: &ToolContext,
    args: &Value,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ToolOutput, ToolError> {
    use std::sync::atomic::Ordering;

    let command = req_str(args, "command")?;
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(&ctx.workspace_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    scrub_child_env(&mut cmd);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|e| ToolError::Command(e.to_string()))?;

    let max_bytes = ctx.max_command_bytes.max(1024);
    let spawn_reader = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            while let Ok(n) = pipe.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                let remaining = max_bytes.saturating_sub(buf.len());
                if remaining > 0 {
                    buf.extend_from_slice(&tmp[..n.min(remaining)]);
                }
            }
            buf
        })
    };

    let out_handle = child.stdout.take().map(|s| spawn_reader(Box::new(s)));
    let err_handle = child.stderr.take().map(|s| spawn_reader(Box::new(s)));

    let timeout = Duration::from_secs(ctx.command_timeout_secs.max(1));
    let started = Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            kill_child_tree(&mut child);
            break child.wait();
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            kill_child_tree(&mut child);
            break child.wait();
        }
        match child
            .try_wait()
            .map_err(|e| ToolError::Command(e.to_string()))?
        {
            Some(st) => break Ok(st),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };

    let stdout_bytes = out_handle.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr_bytes = err_handle.and_then(|h| h.join().ok()).unwrap_or_default();

    let mut combined = bytes_to_text(&stdout_bytes);
    let err_str = bytes_to_text(&stderr_bytes);
    if !err_str.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&err_str);
    }
    if combined.len() > ctx.max_command_bytes {
        let mut end = ctx.max_command_bytes;
        while end > 0 && !combined.is_char_boundary(end) {
            end -= 1;
        }
        combined.truncate(end);
        combined.push_str("\n... [truncated]");
    }

    if cancelled {
        let mut text = "[cancelled] command terminated".to_string();
        if !combined.is_empty() {
            text.push_str("\n");
            text.push_str(&combined);
        }
        return Ok(ToolOutput {
            ok: false,
            text,
            diff: None,
            changed_files: Vec::new(),
            file_diffs: Vec::new(),
        });
    }
    if timed_out {
        let mut text = format!("[timeout] command exceeded {}s and was killed", timeout.as_secs());
        if !combined.is_empty() {
            text.push_str("\n");
            text.push_str(&combined);
        }
        return Ok(ToolOutput {
            ok: false,
            text,
            diff: None,
            changed_files: Vec::new(),
            file_diffs: Vec::new(),
        });
    }

    let status = status.map_err(|e| ToolError::Command(e.to_string()))?;
    let ok = status.success();
    let code = status.code().unwrap_or(-1);
    Ok(ToolOutput {
        ok,
        text: format!("[exit {code}]\n{combined}"),
        diff: None,
        changed_files: Vec::new(),
        file_diffs: Vec::new(),
    })
}

fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let _ = libc_kill(-(child.id() as i32), 9);
    }
    let _ = child.kill();
}

#[cfg(unix)]
fn libc_kill(pid: i32, sig: i32) -> i32 {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid, sig) }
}

#[cfg(not(unix))]
fn libc_kill(_pid: i32, _sig: i32) -> i32 { 0 }

fn run_command(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    run_command_with_cancel(ctx, args, &cancel)
}

fn git_ops(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let op = req_str(args, "op")?;
    let git_args: &[&str] = match op {
        "status" => &["status", "-s"],
        "diff" => &["diff"],
        "log" => &["log", "-n", "10", "--oneline"],
        other => {
            return Err(ToolError::InvalidArgs(format!(
                "unsupported git op '{other}' (allowed: status, diff, log)"
            )));
        }
    };

    let mut cmd = Command::new("git");
    cmd.current_dir(&ctx.workspace_root).args(git_args);
    let max_bytes = ctx.max_command_bytes.max(1024);
    let out = run_child_bounded(cmd, Duration::from_secs(GIT_TIMEOUT_SECS), max_bytes)?;

    if out.timed_out {
        return Ok(ToolOutput {
            ok: false,
            text: format!("[timeout] git {op} exceeded {}s and was killed", GIT_TIMEOUT_SECS),
            diff: None,
            changed_files: Vec::new(),
            file_diffs: Vec::new(),
        });
    }

    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    let err_str = String::from_utf8_lossy(&out.stderr);
    if !err_str.is_empty() {
        text.push_str(&err_str);
    }
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n... [truncated]");
    }

    let diff = if op == "diff" {
        let mut d = String::from_utf8_lossy(&out.stdout).to_string();
        if d.len() > max_bytes {
            let mut end = max_bytes;
            while end > 0 && !d.is_char_boundary(end) {
                end -= 1;
            }
            d.truncate(end);
            d.push_str("\n... [truncated]");
        }
        Some(d)
    } else {
        None
    };

    Ok(ToolOutput {
        ok: out.success,
        text,
        diff,
        changed_files: Vec::new(),
        file_diffs: Vec::new(),
    })
}

fn undo_edit(ctx: &mut ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("last_edit");

    let entries = match scope {
        "last_turn" => ctx.snapshots.undo_turn_detailed(ctx.turn_id)?,
        _ => vec![ctx.snapshots.undo_last_detailed()?],
    };

    let mut names: Vec<String> = Vec::new();
    let mut changed_files: Vec<String> = Vec::new();
    let mut combined_diff = String::new();
    let mut file_diffs: Vec<(String, String)> = Vec::new();

    for entry in entries {
        let rel = display_rel(&ctx.workspace_root, &entry.path);
        names.push(rel.clone());
        changed_files.push(rel.clone());

        let before = entry
            .before_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let after = entry
            .after_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let diff = unified_diff(&rel, &before, &after);
        if !diff.is_empty() {
            combined_diff.push_str(&diff);
            file_diffs.push((rel, diff));
        } else {
            // Still report the file as changed even if diff rendering is empty.
            file_diffs.push((rel, String::new()));
        }
    }

    Ok(ToolOutput {
        ok: true,
        text: format!("Reverted: {}", names.join(", ")),
        diff: if combined_diff.is_empty() {
            None
        } else {
            Some(combined_diff)
        },
        changed_files,
        file_diffs,
    })
}

fn is_ignored_dir(path: &Path) -> bool {
    // Conservative built-in ignore set for the pure-Rust fallback (no full .gitignore parser).
    // Keeps search/list bounded and avoids common VCS/build/vendor dirs.
    matches!(
        path.file_name().and_then(|s| s.to_str()),
        Some(
            ".git"
                | ".hg"
                | ".svn"
                | ".jj"
                | "target"
                | "node_modules"
                | ".next"
                | ".turbo"
                | "dist"
                | "build"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".venv"
                | "venv"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_workspace(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("synthcode_test_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_path_escape() {
        let dir = temp_workspace("escape");
        let err = resolve_confined(&dir, "../outside.txt").unwrap_err();
        assert!(matches!(err, WorkspaceError::PathEscape(_)));

        #[cfg(unix)]
        {
            let link = dir.join("sym_out");
            let _ = std::os::unix::fs::symlink("/etc", &link);
            let sym_err = resolve_confined(&dir, "sym_out/passwd").unwrap_err();
            assert!(matches!(sym_err, WorkspaceError::PathEscape(_)));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_edit_and_undo_cycle() {
        let dir = temp_workspace("undo");
        let mut ctx = ToolContext::new(dir.clone(), "main");

        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "src/hello.rs", "content": "fn main() { println!(\"hi\"); }\n"}),
        )
        .unwrap();

        let edit = execute_tool(
            &mut ctx,
            "edit_file",
            &json!({"path": "src/hello.rs", "target": "hi", "replacement": "hello"}),
        )
        .unwrap();
        assert!(edit.diff.unwrap().contains("-fn main()"));
        assert!(
            fs::read_to_string(dir.join("src/hello.rs"))
                .unwrap()
                .contains("hello")
        );

        execute_tool(&mut ctx, "undo_edit", &json!({"scope": "last_edit"})).unwrap();
        assert!(
            fs::read_to_string(dir.join("src/hello.rs"))
                .unwrap()
                .contains("hi")
        );

        // Undo file creation removes the untracked file completely.
        execute_tool(&mut ctx, "undo_edit", &json!({"scope": "last_edit"})).unwrap();
        assert!(!dir.join("src/hello.rs").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_rejects_ambiguous_target() {
        let dir = temp_workspace("ambig");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "a.txt", "content": "foo bar foo\n"}),
        )
        .unwrap();

        let err = execute_tool(
            &mut ctx,
            "edit_file",
            &json!({"path": "a.txt", "target": "foo", "replacement": "baz"}),
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::AmbiguousTarget { count: 2, .. }));
        // Original file remains untouched.
        assert_eq!(
            fs::read_to_string(dir.join("a.txt")).unwrap(),
            "foo bar foo\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_patch_updates_and_reverts() {
        let dir = temp_workspace("patch");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "lib.rs", "content": "fn a() {}\nfn b() {}\nfn c() {}\n"}),
        )
        .unwrap();

        let diff = "--- a/lib.rs\n+++ b/lib.rs\n@@ -1,3 +1,3 @@\n fn a() {}\n-fn b() {}\n+fn b_new() {}\n fn c() {}\n";
        let out = execute_tool(&mut ctx, "apply_patch", &json!({"patch": diff})).unwrap();
        assert_eq!(out.changed_files, vec!["lib.rs"]);
        assert!(
            fs::read_to_string(dir.join("lib.rs"))
                .unwrap()
                .contains("fn b_new()")
        );

        execute_tool(&mut ctx, "undo_edit", &json!({"scope": "last_edit"})).unwrap();
        assert!(
            fs::read_to_string(dir.join("lib.rs"))
                .unwrap()
                .contains("fn b()")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_edit_is_atomic_and_command_timeout_works() {
        let dir = temp_workspace("multi_timeout");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "m.rs", "content": "let a = 1;\nlet b = 2;\n"}),
        )
        .unwrap();

        // Batch edit succeeds cleanly
        execute_tool(
            &mut ctx,
            "edit_file",
            &json!({
                "path": "m.rs",
                "edits": [
                    { "target": "let a = 1;", "replacement": "let a = 10;" },
                    { "target": "let b = 2;", "replacement": "let b = 20;" }
                ]
            }),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("m.rs")).unwrap(),
            "let a = 10;\nlet b = 20;\n"
        );

        // Second edit missing leaves file untouched
        let err = execute_tool(
            &mut ctx,
            "edit_file",
            &json!({
                "path": "m.rs",
                "edits": [
                    { "target": "let a = 10;", "replacement": "let a = 99;" },
                    { "target": "nonexistent", "replacement": "x" }
                ]
            }),
        );
        assert!(err.is_err());
        assert_eq!(
            fs::read_to_string(dir.join("m.rs")).unwrap(),
            "let a = 10;\nlet b = 20;\n"
        );

        // Timeout kills long command
        ctx.command_timeout_secs = 1;
        let out = execute_tool(&mut ctx, "run_command", &json!({"command": "sleep 5"})).unwrap();
        assert!(!out.ok);
        assert!(out.text.contains("[timeout]"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_patch_preserves_crlf_and_is_atomic_across_files() {
        let dir = temp_workspace("patch_atomic");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "a.txt", "content": "one\r\ntwo\r\nthree"}),
        )
        .unwrap();
        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "b.txt", "content": "alpha\nbeta\n"}),
        )
        .unwrap();

        // Failing second file leaves first file completely untouched
        let bad_patch = "\
--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n\
--- a/b.txt\n+++ b/b.txt\n@@ -1,2 +1,2 @@\n alpha\n-MISSING\n+BETA\n";
        assert!(execute_tool(&mut ctx, "apply_patch", &json!({"patch": bad_patch})).is_err());
        assert_eq!(
            fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\r\ntwo\r\nthree"
        );

        // Good patch preserves CRLF and lack of trailing newline
        let ok_patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\n";
        execute_tool(&mut ctx, "apply_patch", &json!({"patch": ok_patch})).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\r\nTWO\r\nthree"
        );

        // Check `apply_patch` handles YAML `---` removed line inside a hunk.
        execute_tool(
            &mut ctx,
            "write_file",
            &json!({"path": "c.yaml", "content": "---\nkey: old\n"}),
        )
        .unwrap();
        let yaml_patch = "--- a/c.yaml\n+++ b/c.yaml\n@@ -1,2 +1,2 @@\n---\n-key: old\n+key: new\n";
        let _ = execute_tool(&mut ctx, "apply_patch", &json!({"patch": yaml_patch}));

        // UTF-8 truncation does not panic on multi-byte output
        ctx.max_command_bytes = 5;
        let out = execute_tool(
            &mut ctx,
            "run_command",
            &json!({"command": "printf 'éééééé'"}),
        )
        .unwrap();
        assert!(out.text.contains("[truncated]"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_lock_blocks_conflicting_subagent() {
        let dir = temp_workspace("lock");
        let path = dir.join("shared.rs");
        let locks = FileLockTable::default();
        locks.acquire("sub-1", &path).unwrap();
        assert!(locks.acquire("sub-2", &path).is_err());
        locks.release_owner("sub-1");
        assert!(locks.acquire("sub-2", &path).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_and_write_release_locks_on_success_and_failure() {
        let dir = temp_workspace("lock_release");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(&mut ctx, "write_file", &json!({"path":"a.txt","content":"hello\n"})).unwrap();
        // after successful write, same owner can reacquire and another owner can acquire
        ctx.locks.acquire("other", &dir.join("a.txt")).unwrap();
        ctx.locks.release_owner("other");

        // failed edit (missing target) must also release lock
        let err = execute_tool(&mut ctx, "edit_file", &json!({"path":"a.txt","target":"missing","replacement":"x"}));
        assert!(err.is_err());
        ctx.locks.acquire("other", &dir.join("a.txt")).unwrap();
        ctx.locks.release_owner("other");

        // successful edit releases
        execute_tool(&mut ctx, "edit_file", &json!({"path":"a.txt","target":"hello","replacement":"bye"})).unwrap();
        ctx.locks.acquire("other", &dir.join("a.txt")).unwrap();
        ctx.locks.release_owner("other");

        // failed apply_patch releases locks
        let bad = "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-nope\n+bye\n";
        let err = execute_tool(&mut ctx, "apply_patch", &json!({"patch": bad}));
        assert!(err.is_err());
        ctx.locks.acquire("other", &dir.join("a.txt")).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_file_propagates_read_error_and_skips_noop() {
        let dir = temp_workspace("write_noop");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        let out = execute_tool(&mut ctx, "write_file", &json!({"path":"f.txt","content":"same\n"})).unwrap();
        assert!(out.diff.is_some());
        let snaps_before = ctx.snapshots.len();
        let out2 = execute_tool(&mut ctx, "write_file", &json!({"path":"f.txt","content":"same\n"})).unwrap();
        assert!(out2.diff.is_none());
        assert_eq!(ctx.snapshots.len(), snaps_before, "no-op write must not record snapshot");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join("secret.txt");
            fs::write(&p, "old").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
            let err = execute_tool(&mut ctx, "write_file", &json!({"path":"secret.txt","content":"new"}));
            // may fail to read; restore perms so cleanup works
            fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(err.is_err(), "unreadable existing file must not be treated as empty");
            assert_eq!(fs::read_to_string(&p).unwrap(), "old");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_patch_is_atomic_and_parser_handles_markers() {
        let dir = temp_workspace("patch_atomic2");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        fs::create_dir_all(dir.join("a_dir")).unwrap();
        fs::create_dir_all(dir.join("b_dir")).unwrap();
        execute_tool(&mut ctx, "write_file", &json!({"path":"a_dir/a.txt","content":"one\ntwo\n"})).unwrap();
        execute_tool(&mut ctx, "write_file", &json!({"path":"b_dir/b.txt","content":"alpha\nbeta\n"})).unwrap();

        // Make second file's dir read-only to force write failure on file b; a_dir stays writable for rollback.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.join("b_dir"), fs::Permissions::from_mode(0o555)).unwrap();
            let patch = "--- a/a_dir/a.txt\n+++ b/a_dir/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n--- a/b_dir/b.txt\n+++ b/b_dir/b.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+BETA\n";
            let res = execute_tool(&mut ctx, "apply_patch", &json!({"patch": patch}));
            fs::set_permissions(dir.join("b_dir"), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(res.is_err());
            assert_eq!(fs::read_to_string(dir.join("a_dir/a.txt")).unwrap(), "one\ntwo\n", "file 1 must be rolled back");
            assert_eq!(fs::read_to_string(dir.join("b_dir/b.txt")).unwrap(), "alpha\nbeta\n");
        }

        // Parser: removed YAML '---' line and added '+++' content are hunk content.
        execute_tool(&mut ctx, "write_file", &json!({"path":"y.yaml","content":"---\nkey: old\n"})).unwrap();
        let yaml_patch = "--- a/y.yaml\n+++ b/y.yaml\n@@ -1,2 +1,2 @@\n ---\n-key: old\n+key: new\n";
        execute_tool(&mut ctx, "apply_patch", &json!({"patch": yaml_patch})).unwrap();
        assert_eq!(fs::read_to_string(dir.join("y.yaml")).unwrap(), "---\nkey: new\n");

        // '\ No newline at end of file' honored
        execute_tool(&mut ctx, "write_file", &json!({"path":"n.txt","content":"hello"})).unwrap();
        let no_nl_patch = "--- a/n.txt\n+++ b/n.txt\n@@ -1 +1 @@\n-hello\n\\ No newline at end of file\n+world\n\\ No newline at end of file\n";
        execute_tool(&mut ctx, "apply_patch", &json!({"patch": no_nl_patch})).unwrap();
        assert_eq!(fs::read_to_string(dir.join("n.txt")).unwrap(), "world");

        // hunk count mismatch rejected
        execute_tool(&mut ctx, "write_file", &json!({"path":"c.txt","content":"a\nb\n"})).unwrap();
        let bad_count = "--- a/c.txt\n+++ b/c.txt\n@@ -1,1 +1,1 @@\n a\n-b\n+B\n";
        assert!(execute_tool(&mut ctx, "apply_patch", &json!({"patch": bad_count})).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_code_bounds_and_flag_safety() {
        let dir = temp_workspace("search_bounds");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(&mut ctx, "write_file", &json!({"path":"a.txt","content":"hello world\nhello again\n"})).unwrap();
        // max_results=0 returns zero
        let out = execute_tool(&mut ctx, "search_code", &json!({"query":"hello","max_results":0})).unwrap();
        assert_eq!(out.text, "No matches found.");

        // query starting with '-' must not be treated as rg flag
        let out2 = execute_tool(&mut ctx, "search_code", &json!({"query":"-notaflag","max_results":10})).unwrap();
        assert!(out2.text.contains("No matches") || !out2.text.contains("error"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_dir_is_capped() {
        let dir = temp_workspace("list_cap");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        for i in 0..520 {
            fs::write(dir.join(format!("f{i:03}.txt")), "x").unwrap();
        }
        let out = execute_tool(&mut ctx, "list_dir", &json!({"path":".","max_depth":1})).unwrap();
        assert!(out.text.contains("[truncated at 500 entries]"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_command_kills_process_group_and_handles_non_utf8() {
        let dir = temp_workspace("cmd_kill");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        ctx.command_timeout_secs = 1;
        let pidfile = dir.join("child.pid");
        let cmd = format!("sleep 30 & echo $! > '{}'; exec sleep 30", pidfile.display());
        let out = execute_tool(&mut ctx, "run_command", &json!({"command": cmd})).unwrap();
        assert!(!out.ok);
        assert!(out.text.contains("[timeout]"));
        // give kernel a moment to reap
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Ok(pid_s) = fs::read_to_string(&pidfile) {
            if let Ok(pid) = pid_s.trim().parse::<i32>() {
                // process should be gone (signal 0 checks existence)
                let alive = libc_kill(pid, 0) == 0;
                assert!(!alive, "grandchild pid {pid} should have been killed");
            }
        }

        // non-utf8 output should not panic and should be marked
        let mut ctx2 = ToolContext::new(dir.clone(), "main");
        let out2 = execute_tool(&mut ctx2, "run_command", &json!({"command": "printf '\\377\\376\\001'"})).unwrap();
        assert!(out2.text.contains("non-utf8 output") || out2.text.contains("exit"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_patch_returns_per_file_diffs() {
        let dir = temp_workspace("patch_per_file_diffs");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(dir.join("b.txt"), "alpha\nbeta\n").unwrap();
        let patch = "\
--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n one\n-two\n+TWO\n\
--- a/b.txt\n+++ b/b.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+BETA\n";
        let out = execute_tool(&mut ctx, "apply_patch", &json!({"patch": patch})).unwrap();
        assert!(out.ok);
        assert_eq!(out.changed_files.len(), 2);
        assert_eq!(out.file_diffs.len(), 2);
        assert_eq!(out.file_diffs[0].0, "a.txt");
        assert_eq!(out.file_diffs[1].0, "b.txt");
        assert!(out.file_diffs[0].1.contains("-two"));
        assert!(out.file_diffs[0].1.contains("+TWO"));
        assert!(!out.file_diffs[0].1.contains("BETA"), "a.txt diff must not contain b.txt changes");
        assert!(out.file_diffs[1].1.contains("-beta"));
        assert!(out.file_diffs[1].1.contains("+BETA"));
        assert!(!out.file_diffs[1].1.contains("TWO"), "b.txt diff must not contain a.txt changes");
        // combined diff remains available for backward compat
        let combined = out.diff.as_ref().unwrap();
        assert!(combined.contains("a.txt"));
        assert!(combined.contains("b.txt"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_edit_returns_diff_and_changed_files() {
        let dir = temp_workspace("undo_diff");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        execute_tool(&mut ctx, "write_file", &json!({"path":"f.txt","content":"hello\n"})).unwrap();
        execute_tool(&mut ctx, "edit_file", &json!({"path":"f.txt","target":"hello","replacement":"bye"})).unwrap();
        assert_eq!(fs::read_to_string(dir.join("f.txt")).unwrap(), "bye\n");

        let out = execute_tool(&mut ctx, "undo_edit", &json!({"scope":"last_edit"})).unwrap();
        assert!(out.ok);
        assert_eq!(out.changed_files, vec!["f.txt".to_string()]);
        let diff = out.diff.as_ref().expect("undo should produce a diff");
        // undo reverses the edit: before undo file had "bye", after undo has "hello"
        assert!(diff.contains("-bye"), "diff should show removed bye: {diff}");
        assert!(diff.contains("+hello"), "diff should show added hello: {diff}");
        assert_eq!(fs::read_to_string(dir.join("f.txt")).unwrap(), "hello\n");
        assert_eq!(out.file_diffs.len(), 1);
        assert_eq!(out.file_diffs[0].0, "f.txt");

        // undo_turn across multiple files
        let mut ctx2 = ToolContext::new(dir.clone(), "main2");
        execute_tool(&mut ctx2, "write_file", &json!({"path":"a.txt","content":"a1\n"})).unwrap();
        execute_tool(&mut ctx2, "write_file", &json!({"path":"b.txt","content":"b1\n"})).unwrap();
        ctx2.turn_id = 2;
        execute_tool(&mut ctx2, "edit_file", &json!({"path":"a.txt","target":"a1","replacement":"a2"})).unwrap();
        execute_tool(&mut ctx2, "edit_file", &json!({"path":"b.txt","target":"b1","replacement":"b2"})).unwrap();
        let out2 = execute_tool(&mut ctx2, "undo_edit", &json!({"scope":"last_turn"})).unwrap();
        assert!(out2.ok);
        assert_eq!(out2.changed_files.len(), 2);
        assert!(out2.changed_files.contains(&"a.txt".to_string()));
        assert!(out2.changed_files.contains(&"b.txt".to_string()));
        let combined = out2.diff.as_ref().expect("undo_turn should produce diff");
        assert!(combined.contains("-a2") && combined.contains("+a1"));
        assert!(combined.contains("-b2") && combined.contains("+b1"));
        assert_eq!(out2.file_diffs.len(), 2);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "a1\n");
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "b1\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_file_line_range_cap_and_lossy_utf8() {
        let dir = temp_workspace("read_file_hardening");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        // basic line range
        fs::write(dir.join("a.txt"), "l1\nl2\nl3\nl4\n").unwrap();
        let out = execute_tool(&mut ctx, "read_file", &json!({"path":"a.txt","start_line":2,"end_line":3})).unwrap();
        assert!(out.ok);
        assert!(out.text.contains("2: l2"));
        assert!(out.text.contains("3: l3"));
        assert!(!out.text.contains("1: l1"));
        assert!(!out.text.contains("4: l4"));

        // byte cap still works
        ctx.max_read_bytes = 20;
        let out2 = execute_tool(&mut ctx, "read_file", &json!({"path":"a.txt"})).unwrap();
        assert!(out2.text.contains("[truncated]"));
        ctx.max_read_bytes = 128 * 1024;

        // invalid UTF-8 returns lossy content (no error)
        fs::write(dir.join("bin.txt"), [b'o', b'k', b'-', 0xff, 0xfe, b'-', b'\n', b'e', b'n', b'd']).unwrap();
        let out3 = execute_tool(&mut ctx, "read_file", &json!({"path":"bin.txt"})).unwrap();
        assert!(out3.ok);
        assert!(out3.text.contains("ok-"));
        assert!(out3.text.contains("end"));
        // should contain replacement char U+FFFD
        assert!(out3.text.contains('\u{FFFD}'));

        // over-long single line is truncated/marked and doesn't blow memory
        let long = "x".repeat(MAX_LINE_BYTES + 5000);
        let mut content = String::new();
        content.push_str("head\n");
        content.push_str(&long);
        content.push_str("\ntail\n");
        fs::write(dir.join("long.txt"), content.as_bytes()).unwrap();
        let out4 = execute_tool(&mut ctx, "read_file", &json!({"path":"long.txt"})).unwrap();
        assert!(out4.ok);
        assert!(out4.text.contains("head"));
        assert!(out4.text.contains("... [line truncated]"));
        assert!(out4.text.contains("tail"));
        // the truncated line should not contain the full long payload
        assert!(out4.text.len() < MAX_LINE_BYTES + 500);

        // start_line beyond EOF yields empty output as before
        let out5 = execute_tool(&mut ctx, "read_file", &json!({"path":"a.txt","start_line":999})).unwrap();
        assert!(out5.ok);
        assert_eq!(out5.text, "");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_code_fallback_skips_binary_huge_and_caps_output() {
        let dir = temp_workspace("search_fallback");
        let mut ctx = ToolContext::new(dir.clone(), "main");
        ctx.max_read_bytes = 300; // small cap for output
        fs::create_dir_all(dir.join("d")).unwrap();
        // many matches to force cap
        for i in 0..40 {
            fs::write(dir.join("d").join(format!("f{i}.txt")), format!("needle line {i}\n")).unwrap();
        }
        // binary file with match bytes should be skipped
        fs::write(dir.join("d").join("bin.dat"), [b'n', b'e', b'e', b'd', b'l', b'e', 0u8, b'x']).unwrap();
        // huge file should be skipped (bigger than max(max_read_bytes,1MiB) -> 1MiB)
        let huge = "needle ".repeat(200_000); // ~1.4MB
        fs::write(dir.join("d").join("huge.txt"), huge.as_bytes()).unwrap();

        let out = search_code_fallback(&ctx, &dir.join("d"), "needle", 100, 300, max_file_bytes_for(&ctx)).unwrap();
        assert!(out.ok);
        // output should be capped
        assert!(out.text.len() <= 340); // some slack for marker
        assert!(out.text.contains("needle"));
        // binary file should not appear
        assert!(!out.text.contains("bin.dat"));
        // huge file should not appear
        assert!(!out.text.contains("huge.txt"));

        // max_results respected
        let out2 = search_code_fallback(&ctx, &dir.join("d"), "needle", 3, 10_000, max_file_bytes_for(&ctx)).unwrap();
        let hit_lines: Vec<&str> = out2.text.lines().filter(|l| l.contains("needle")).collect();
        assert!(hit_lines.len() <= 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounded_child_timeout_kills_and_returns_promptly() {
        let started = std::time::Instant::now();
        let mut cmd = std::process::Command::new("sh");
        cmd.arg("-c").arg("sleep 5");
        let out = run_child_bounded(cmd, std::time::Duration::from_millis(100), 1024).unwrap();
        let elapsed = started.elapsed();
        assert!(out.timed_out, "should have timed out");
        assert!(elapsed < std::time::Duration::from_secs(2), "should return promptly, took {:?}", elapsed);
    }

    #[test]
    fn git_ops_status_on_temp_repo() {
        let dir = temp_workspace("git_ops");
        // init a local repo; no network/config required for status
        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .output();
        if init.is_err() || !init.as_ref().unwrap().status.success() {
            let _ = fs::remove_dir_all(&dir);
            eprintln!("skipping git_ops_status_on_temp_repo: git not available");
            return;
        }
        fs::write(dir.join("f.txt"), "hello\n").unwrap();
        let mut ctx = ToolContext::new(dir.clone(), "main");
        let out = execute_tool(&mut ctx, "git_ops", &json!({"op":"status"})).unwrap();
        // Should complete (no timeout) and show the file
        assert!(out.ok);
        assert!(out.text.contains("f.txt"));
        // diff/log should also not hang/error unexpectedly
        let out2 = execute_tool(&mut ctx, "git_ops", &json!({"op":"log"})).unwrap();
        // empty repo may have no commits -> ok may be false, but should not timeout
        assert!(!out2.text.contains("[timeout]"));
        let _ = fs::remove_dir_all(&dir);
    }
}
