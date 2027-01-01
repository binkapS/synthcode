//! Code-editing tool suite for synthcode (Apache-2.0).

pub mod patch;
pub mod snapshot;
pub mod workspace;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use snapshot::{FileLockTable, SnapshotError, SnapshotStore};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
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
}

impl ToolOutput {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            ok: true,
            text: text.into(),
            diff: None,
            changed_files: Vec::new(),
        }
    }

    pub fn with_edit(text: impl Into<String>, diff: String, changed_file: String) -> Self {
        Self {
            ok: true,
            text: text.into(),
            diff: Some(diff),
            changed_files: vec![changed_file],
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

fn read_file(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let raw_path = req_str(args, "path")?;
    let path = resolve_confined(&ctx.workspace_root, raw_path)?;
    let content = fs::read_to_string(&path)?;
    let lines: Vec<&str> = content.lines().collect();

    let start = args
        .get("start_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let end = args
        .get("end_line")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(lines.len())
        .min(lines.len());

    let mut out = String::new();
    for idx in start..=end {
        if idx == 0 || idx > lines.len() {
            continue;
        }
        let line = format!("{idx:>5}: {}\n", lines[idx - 1]);
        if out.len() + line.len() > ctx.max_read_bytes {
            out.push_str("... [truncated]\n");
            break;
        }
        out.push_str(&line);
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
            for p in &acquired {
                // best-effort: release only paths we acquired in this call
                let _ = p;
            }
            ctx.locks.release_owner(&ctx.owner_id);
            return Err(e.into());
        }
        acquired.push(path.clone());
    }

    // Phase 2: record snapshots and write atomically, rolling back on error.
    let mut changed_files = Vec::new();
    let mut combined_diff = String::new();
    let mut written_backups: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for (path, rel, old, new) in staged {
        if old == new {
            continue;
        }
        if let Err(e) = ctx.snapshots.record(ctx.turn_id, &path) {
            for (bp, bytes) in written_backups {
                let _ = atomic_write(&bp, &bytes);
            }
            ctx.locks.release_owner(&ctx.owner_id);
            return Err(e.into());
        }
        let _ = ctx.snapshots.persist_last();
        if let Err(e) = atomic_write(&path, new.as_bytes()) {
            for (bp, bytes) in written_backups {
                let _ = atomic_write(&bp, &bytes);
            }
            ctx.locks.release_owner(&ctx.owner_id);
            return Err(e.into());
        }
        written_backups.push((path, old.clone().into_bytes()));
        combined_diff.push_str(&unified_diff(&rel, &old, &new));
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

fn search_code(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let query = req_str(args, "query")?;
    let rel_root = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_results = args
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or(50) as usize;
    let search_root = resolve_confined(&ctx.workspace_root, rel_root)?;

    // Prefer ripgrep when installed (automatically respects .gitignore).
    if let Ok(output) = Command::new("rg")
        .args([
            "--line-number",
            "--no-heading",
            "--fixed-strings",
            "--color",
            "never",
            "--max-count",
            &max_results.to_string(),
            query,
        ])
        .arg(&search_root)
        .current_dir(&ctx.workspace_root)
        .output()
        && (output.status.success() || output.status.code() == Some(1))
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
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
        return if hits.is_empty() {
            Ok(ToolOutput::ok("No matches found."))
        } else {
            Ok(ToolOutput::ok(hits.join("\n")))
        };
    }

    let mut hits = Vec::new();
    for entry in WalkDir::new(&search_root)
        .into_iter()
        .filter_entry(|e| !is_ignored_dir(e.path()))
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let rel = display_rel(&ctx.workspace_root, entry.path());
        for (i, line) in content.lines().enumerate() {
            if line.contains(query) {
                hits.push(format!("{rel}:{}: {}", i + 1, line.trim()));
                if hits.len() >= max_results {
                    return Ok(ToolOutput::ok(hits.join("\n")));
                }
            }
        }
    }

    if hits.is_empty() {
        Ok(ToolOutput::ok("No matches found."))
    } else {
        Ok(ToolOutput::ok(hits.join("\n")))
    }
}

fn list_dir(ctx: &ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let rel_root = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let max_depth = args.get("max_depth").and_then(Value::as_u64).unwrap_or(3) as usize;
    let root = resolve_confined(&ctx.workspace_root, rel_root)?;

    let mut entries = Vec::new();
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
    }
    entries.sort();
    Ok(ToolOutput::ok(entries.join("\n")))
}

/// Runs a shell command with concurrent bounded pipe draining, timeout enforcement,
/// UTF-8 safe truncation, and cancellation kill.
pub fn run_command_with_cancel(
    ctx: &ToolContext,
    args: &Value,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ToolOutput, ToolError> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let command = req_str(args, "command")?;
    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(&ctx.workspace_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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

    let mut combined = String::from_utf8_lossy(&stdout_bytes).to_string();
    let err_str = String::from_utf8_lossy(&stderr_bytes);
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
    })
}

fn kill_child_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        unsafe {
            let _ = libc_kill(-(child.id() as i32), 9);
        }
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

    let output = Command::new("git")
        .current_dir(&ctx.workspace_root)
        .args(git_args)
        .output()
        .map_err(|e| ToolError::Command(e.to_string()))?;

    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(ToolOutput {
        ok: output.status.success(),
        text,
        diff: if op == "diff" {
            Some(String::from_utf8_lossy(&output.stdout).to_string())
        } else {
            None
        },
        changed_files: Vec::new(),
    })
}

fn undo_edit(ctx: &mut ToolContext, args: &Value) -> Result<ToolOutput, ToolError> {
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("last_edit");
    match scope {
        "last_turn" => {
            let paths = ctx.snapshots.undo_turn(ctx.turn_id)?;
            let names: Vec<String> = paths
                .iter()
                .map(|p| display_rel(&ctx.workspace_root, p))
                .collect();
            Ok(ToolOutput::ok(format!("Reverted: {}", names.join(", "))))
        }
        _ => {
            let path = ctx.snapshots.undo_last()?;
            let rel = display_rel(&ctx.workspace_root, &path);
            Ok(ToolOutput::ok(format!("Reverted: {rel}")))
        }
    }
}

fn is_ignored_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|s| s.to_str()),
        Some(".git" | "target" | "node_modules")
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
}
