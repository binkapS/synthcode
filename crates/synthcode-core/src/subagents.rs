//! Subagent lifecycle management with depth/concurrency guards, permission capping,
//! file-level write locks (default), and opt-in `git worktree` isolation.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use synthcode_config::{PermissionMode, SubagentConfig};
use synthcode_tools::snapshot::{create_git_worktree, remove_git_worktree};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SubagentError {
    #[error("maximum active subagents ({0}) reached")]
    MaxSubagents(usize),
    #[error("maximum subagent depth ({0}) reached")]
    MaxDepth(usize),
    #[error("unknown subagent '{0}'")]
    NotFound(String),
    #[error("worktree setup failed: {0}")]
    Worktree(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubagentStatus {
    Running,
    Completed,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentRecord {
    pub id: String,
    pub role: String,
    pub prompt: String,
    pub mode: PermissionMode,
    pub depth: usize,
    pub worktree_path: Option<PathBuf>,
    pub status: SubagentStatus,
    pub summary: String,
    pub touched_files: Vec<String>,
}

pub struct SubagentManager {
    config: SubagentConfig,
    counter: usize,
    records: HashMap<String, SubagentRecord>,
    cancels: HashMap<String, Arc<AtomicBool>>,
    inboxes: HashMap<String, std::sync::mpsc::Sender<String>>,
    done_tx: std::sync::mpsc::Sender<(String, String, Vec<String>)>,
    done_rx: std::sync::mpsc::Receiver<(String, String, Vec<String>)>,
}

impl SubagentManager {
    pub fn new(config: SubagentConfig) -> Self {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        Self {
            config,
            counter: 0,
            records: HashMap::new(),
            cancels: HashMap::new(),
            inboxes: HashMap::new(),
            done_tx,
            done_rx,
        }
    }

    pub fn completion_sender(&self) -> std::sync::mpsc::Sender<(String, String, Vec<String>)> {
        self.done_tx.clone()
    }

    /// Drains finished subagent reports, marks them `Completed`, and cleans up clean worktrees.
    /// Never force-deletes a worktree with uncommitted edits.
    pub fn poll_completions(&mut self, repo_root: &std::path::Path) -> Vec<SubagentRecord> {
        let mut finished = Vec::new();
        while let Ok((id, summary, touched)) = self.done_rx.try_recv() {
            self.inboxes.remove(&id);
            if let Some(rec) = self.records.get_mut(&id) {
                if rec.status == SubagentStatus::Running {
                    rec.status = SubagentStatus::Completed;
                    rec.summary = summary;
                    rec.touched_files = touched;
                    if let Some(wt) = rec.worktree_path.clone()
                        && is_worktree_clean(&wt)
                        && remove_git_worktree(repo_root, &wt).is_ok()
                    {
                        rec.worktree_path = None;
                    }
                    finished.push(rec.clone());
                }
            }
        }
        finished
    }

    pub fn mark_failed(&mut self, id: &str, reason: String) {
        self.inboxes.remove(id);
        if let Some(rec) = self.records.get_mut(id) {
            rec.status = SubagentStatus::Failed;
            rec.summary = reason;
        }
    }

    pub fn attach_inbox(&mut self, id: &str, tx: std::sync::mpsc::Sender<String>) {
        self.inboxes.insert(id.to_string(), tx);
    }

    pub fn send_follow_up(&self, id: &str, message: String) -> Result<(), SubagentError> {
        let tx = self
            .inboxes
            .get(id)
            .ok_or_else(|| SubagentError::NotFound(id.to_string()))?;
        tx.send(message)
            .map_err(|_| SubagentError::Worktree(format!("subagent '{id}' worker closed")))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn register(
        &mut self,
        repo_root: &std::path::Path,
        role: String,
        prompt: String,
        requested_mode: PermissionMode,
        parent_mode: PermissionMode,
        parent_depth: usize,
        opt_in_worktree: Option<bool>,
    ) -> Result<(SubagentRecord, Arc<AtomicBool>), SubagentError> {
        let active = self
            .records
            .values()
            .filter(|r| r.status == SubagentStatus::Running)
            .count();
        if active >= self.config.max_subagents {
            return Err(SubagentError::MaxSubagents(self.config.max_subagents));
        }

        let depth = parent_depth + 1;
        if depth > self.config.max_depth {
            return Err(SubagentError::MaxDepth(self.config.max_depth));
        }

        self.counter += 1;
        let id = format!("sub-{}", self.counter);
        let mode = requested_mode.cap_to(parent_mode);
        let use_worktree = opt_in_worktree.unwrap_or(self.config.default_worktree_isolation);

        let worktree_path = if use_worktree {
            let wt = repo_root.join(".synthcode-worktrees").join(&id);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let branch = format!("synthcode/{id}-{}-{ts:x}", std::process::id());
            create_git_worktree(repo_root, &branch, &wt)
                .map_err(|e| SubagentError::Worktree(e.to_string()))?;
            Some(wt)
        } else {
            None
        };

        let cancel = Arc::new(AtomicBool::new(false));
        let record = SubagentRecord {
            id: id.clone(),
            role,
            prompt,
            mode,
            depth,
            worktree_path,
            status: SubagentStatus::Running,
            summary: "spawned".to_string(),
            touched_files: Vec::new(),
        };

        self.records.insert(id.clone(), record.clone());
        self.cancels.insert(id, Arc::clone(&cancel));
        Ok((record, cancel))
    }

    pub fn stop(
        &mut self,
        repo_root: &std::path::Path,
        id: &str,
    ) -> Result<SubagentRecord, SubagentError> {
        let cancel = self
            .cancels
            .get(id)
            .ok_or_else(|| SubagentError::NotFound(id.to_string()))?;
        cancel.store(true, Ordering::Relaxed);
        self.inboxes.remove(id);
        let rec = self
            .records
            .get_mut(id)
            .ok_or_else(|| SubagentError::NotFound(id.to_string()))?;
        rec.status = SubagentStatus::Stopped;
        rec.summary = "stopped by request".to_string();
        if let Some(wt) = rec.worktree_path.clone()
            && is_worktree_clean(&wt)
            && remove_git_worktree(repo_root, &wt).is_ok()
        {
            rec.worktree_path = None;
        }
        Ok(rec.clone())
    }

    pub fn complete(
        &mut self,
        repo_root: &std::path::Path,
        id: &str,
        summary: String,
        touched_files: Vec<String>,
    ) {
        if let Some(rec) = self.records.get_mut(id) {
            rec.status = SubagentStatus::Completed;
            rec.summary = summary;
            rec.touched_files = touched_files;
            if let Some(wt) = rec.worktree_path.take() {
                let _ = remove_git_worktree(repo_root, &wt);
            }
        }
    }

    pub fn list(&self) -> Vec<SubagentRecord> {
        let mut out: Vec<_> = self.records.values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get(&self, id: &str) -> Option<&SubagentRecord> {
        self.records.get(id)
    }
}

fn is_worktree_clean(worktree_dir: &std::path::Path) -> bool {
    let Ok(out) = std::process::Command::new("git")
        .current_dir(worktree_dir)
        .args(["status", "--porcelain"])
        .output()
    else {
        return false;
    };
    out.status.success() && out.stdout.is_empty()
}
