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

#[derive(Debug, Clone)]
pub struct UndoEntry {
    pub path: PathBuf,
    /// File content before undo was applied.
    pub before_bytes: Option<Vec<u8>>,
    /// File content after undo was applied (restored snapshot).
    pub after_bytes: Option<Vec<u8>>,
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
        Ok(self.undo_last_detailed()?.path)
    }

    pub fn undo_last_detailed(&mut self) -> Result<UndoEntry, SnapshotError> {
        let snap = self.stack.pop().ok_or(SnapshotError::NothingToUndo)?;
        let before_bytes = if snap.path.exists() {
            Some(fs::read(&snap.path)?)
        } else {
            None
        };
        restore_snapshot(&snap)?;
        Ok(UndoEntry {
            path: snap.path,
            before_bytes,
            after_bytes: snap.previous_bytes,
        })
    }

    pub fn undo_turn(&mut self, turn_id: u64) -> Result<Vec<PathBuf>, SnapshotError> {
        Ok(self
            .undo_turn_detailed(turn_id)?
            .into_iter()
            .map(|e| e.path)
            .collect())
    }

    pub fn undo_turn_detailed(&mut self, turn_id: u64) -> Result<Vec<UndoEntry>, SnapshotError> {
        let mut entries: Vec<UndoEntry> = Vec::new();
        let mut seen: HashMap<PathBuf, usize> = HashMap::new();
        while let Some(last) = self.stack.last() {
            if last.turn_id != turn_id {
                break;
            }
            let snap = self.stack.pop().unwrap();
            let before_bytes = if snap.path.exists() {
                Some(fs::read(&snap.path)?)
            } else {
                None
            };
            restore_snapshot(&snap)?;
            let after_bytes = if snap.path.exists() {
                Some(fs::read(&snap.path)?)
            } else {
                None
            };
            if let Some(&idx) = seen.get(&snap.path) {
                // Earlier snapshot for same path; keep original "before" (most recent state)
                // but update "after" to the net restored state.
                entries[idx].after_bytes = after_bytes;
            } else {
                seen.insert(snap.path.clone(), entries.len());
                entries.push(UndoEntry {
                    path: snap.path,
                    before_bytes,
                    after_bytes,
                });
            }
        }
        if entries.is_empty() {
            return Err(SnapshotError::NothingToUndo);
        }
        entries.reverse();
        Ok(entries)
    }

    pub fn len(&self) -> usize {
        self.stack.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    /// Persists the most recent snapshot to disk so `synthcode undo` can restore across runs.
    pub fn persist_last(&self) -> std::io::Result<()> {
        let Some(last) = self.stack.last() else {
            return Ok(());
        };
        let dir = snapshot_dir();
        fs::create_dir_all(&dir)?;
        let backup_path = dir.join("last.bak");
        let meta_path = dir.join("last.meta");
        let existed = if let Some(bytes) = &last.previous_bytes {
            fs::write(&backup_path, bytes)?;
            "1"
        } else {
            if backup_path.exists() {
                let _ = fs::remove_file(&backup_path);
            }
            "0"
        };
        fs::write(&meta_path, format!("{existed}\n{}\n", last.path.display()))?;
        Ok(())
    }

    /// Restores the last snapshot persisted on disk by `persist_last()`.
    pub fn restore_persisted_last() -> Result<PathBuf, SnapshotError> {
        let dir = snapshot_dir();
        let meta_path = dir.join("last.meta");
        if !meta_path.exists() {
            return Err(SnapshotError::NothingToUndo);
        }
        let meta = fs::read_to_string(&meta_path)?;
        let mut lines = meta.lines();
        let existed = lines.next().unwrap_or("0") == "1";
        let target = PathBuf::from(lines.next().ok_or(SnapshotError::NothingToUndo)?);
        let backup_path = dir.join("last.bak");
        if existed {
            let bytes = fs::read(&backup_path)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            crate::workspace::atomic_write(&target, &bytes)
                .map_err(|e| SnapshotError::Io(std::io::Error::other(e.to_string())))?;
            let _ = fs::remove_file(&backup_path);
        } else if target.exists() {
            fs::remove_file(&target)?;
        }
        let _ = fs::remove_file(&meta_path);
        Ok(target)
    }
}

fn snapshot_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("synthcode/snapshots");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".local/share/synthcode/snapshots")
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
    // Force-removal: use ONLY when the caller has already verified the worktree is clean
    // (see `is_worktree_clean` in subagents). The non-force variant below exists so the
    // "clean" invariant stays explicit at the call site instead of hidden behind --force.
    remove_git_worktree_impl(repo_root, worktree_dir, true)
}

/// Removes a worktree without `--force`, so any uncommitted work inside it is an error
/// rather than silently discarded. Prefer this when you have not already proven the worktree
/// is clean.
pub fn remove_git_worktree_if_clean(repo_root: &Path, worktree_dir: &Path) -> Result<(), SnapshotError> {
    remove_git_worktree_impl(repo_root, worktree_dir, false)
}

fn remove_git_worktree_impl(
    repo_root: &Path,
    worktree_dir: &Path,
    force: bool,
) -> Result<(), SnapshotError> {
    let mut git = Command::new("git");
    git.current_dir(repo_root).arg("worktree").arg("remove");
    if force {
        git.arg("--force");
    }
    git.arg(worktree_dir);
    let output = git.output().map_err(|e| SnapshotError::Worktree(e.to_string()))?;

    if !output.status.success() {
        return Err(SnapshotError::Worktree(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(())
}
