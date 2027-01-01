//! Pre-edit undo snapshots, file-level write locks, and opt-in git worktree isolation.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SnapshotError {
    #[error("no edits to undo")]
    NothingToUndo,
    #[error("file '{0}' is currently locked by another subagent")]
    FileLocked(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("git worktree error: {0}")]
    Worktree(String),
}

#[derive(Debug, Clone)]
pub struct FileSnapshot {
    pub turn_id: u64,
    pub path: PathBuf,
    /// `None` means the file did not exist before the edit (undo removes it).
    pub previous_bytes: Option<Vec<u8>>,
}

/// In-memory snapshot stack supporting single-edit and turn-level undo.
#[derive(Debug, Default)]
pub struct SnapshotStore {
    stack: Vec<FileSnapshot>,
}

impl SnapshotStore {
    pub fn record(&mut self, turn_id: u64, path: &Path) -> Result<(), SnapshotError> {
        let previous_bytes = if path.exists() {
            Some(fs::read(path)?)
        } else {
            None
        };
        self.stack.push(FileSnapshot {
            turn_id,
            path: path.to_path_buf(),
            previous_bytes,
        });
        Ok(())
    }

    pub fn undo_last(&mut self) -> Result<PathBuf, SnapshotError> {
        let snap = self.stack.pop().ok_or(SnapshotError::NothingToUndo)?;
        restore_snapshot(&snap)?;
        Ok(snap.path)
    }

    pub fn undo_turn(&mut self, turn_id: u64) -> Result<Vec<PathBuf>, SnapshotError> {
        let mut restored = Vec::new();
        while let Some(last) = self.stack.last() {
            if last.turn_id != turn_id {
                break;
            }
            let snap = self.stack.pop().unwrap();
            restore_snapshot(&snap)?;
            restored.push(snap.path);
        }
        if restored.is_empty() {
            return Err(SnapshotError::NothingToUndo);
        }
        Ok(restored)
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }
}

fn restore_snapshot(snap: &FileSnapshot) -> Result<(), SnapshotError> {
    match &snap.previous_bytes {
        Some(bytes) => {
            if let Some(parent) = snap.path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&snap.path, bytes)?;
        }
        None => {
            if snap.path.exists() {
                fs::remove_file(&snap.path)?;
            }
        }
    }
    Ok(())
}

/// Default concurrency guard for parallel edit subagents: file-level write locks.
#[derive(Debug, Default, Clone)]
pub struct FileLockTable {
    locks: Arc<Mutex<HashMap<PathBuf, String>>>,
}

impl FileLockTable {
    pub fn acquire(&self, owner: &str, path: &Path) -> Result<(), SnapshotError> {
        let mut map = self.locks.lock().expect("lock table poisoned");
        match map.get(path) {
            Some(existing) if existing != owner => {
                Err(SnapshotError::FileLocked(path.display().to_string()))
            }
            _ => {
                map.insert(path.to_path_buf(), owner.to_string());
                Ok(())
            }
        }
    }

    pub fn release_owner(&self, owner: &str) {
        let mut map = self.locks.lock().expect("lock table poisoned");
        map.retain(|_, v| v != owner);
    }

    pub fn locked_paths(&self) -> HashSet<PathBuf> {
        self.locks
            .lock()
            .expect("lock table poisoned")
            .keys()
            .cloned()
            .collect()
    }
}

/// Opt-in `git worktree` isolation helper for parallel edit subagents.
pub fn create_git_worktree(
    repo_root: &Path,
    branch_name: &str,
    worktree_dir: &Path,
) -> Result<(), SnapshotError> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .args(["worktree", "add", "-b", branch_name])
        .arg(worktree_dir)
        .output()
        .map_err(|e| SnapshotError::Worktree(e.to_string()))?;

    if !output.status.success() {
        return Err(SnapshotError::Worktree(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

pub fn remove_git_worktree(repo_root: &Path, worktree_dir: &Path) -> Result<(), SnapshotError> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(worktree_dir)
        .output()
        .map_err(|e| SnapshotError::Worktree(e.to_string()))?;

    if !output.status.success() {
        return Err(SnapshotError::Worktree(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(())
}
