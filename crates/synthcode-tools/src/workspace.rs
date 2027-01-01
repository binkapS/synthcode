//! Workspace path confinement, atomic writes, and unified diffs.

use similar::TextDiff;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("path '{0}' escapes workspace root")]
    PathEscape(String),
    #[error("io error for '{path}': {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Safely resolves a path relative to `root` and verifies it stays within `root`.
/// Handles non-existent target files (e.g., for `write_file`) by canonicalizing the
/// deepest existing ancestor and lexically normalizing the remaining suffix.
pub fn resolve_confined(root: &Path, input: &str) -> Result<PathBuf, WorkspaceError> {
    let canon_root = fs::canonicalize(root).map_err(|source| WorkspaceError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    let candidate = {
        let p = Path::new(input);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            canon_root.join(p)
        }
    };

    let normalized = normalize_lexical(&candidate);

    // Find deepest existing ancestor to catch symlink escapes.
    let mut existing = normalized.as_path();
    let mut remainder: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => {
                remainder.push(name.to_os_string());
                match existing.parent() {
                    Some(parent) => existing = parent,
                    None => break,
                }
            }
            None => break,
        }
    }

    let mut resolved = fs::canonicalize(existing).map_err(|source| WorkspaceError::Io {
        path: existing.to_path_buf(),
        source,
    })?;
    for part in remainder.into_iter().rev() {
        resolved.push(part);
    }

    if !resolved.starts_with(&canon_root) {
        return Err(WorkspaceError::PathEscape(input.to_string()));
    }

    Ok(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// Atomically writes `content` to `target` using a temp file in the same directory + rename.
pub fn atomic_write(target: &Path, content: &[u8]) -> Result<(), WorkspaceError> {
    let parent = target.parent().ok_or_else(|| WorkspaceError::Io {
        path: target.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "no parent directory"),
    })?;
    fs::create_dir_all(parent).map_err(|source| WorkspaceError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let tmp_name = format!(
        ".{}.synthcode.{}.tmp",
        target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);

    let existing_perms = fs::metadata(target).ok().map(|m| m.permissions());

    let write_res = (|| {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(content)?;
        f.sync_all()?;
        if let Some(perms) = existing_perms {
            let _ = f.set_permissions(perms);
        }
        drop(f);
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(WorkspaceError::Io {
            path: target.to_path_buf(),
            source,
        });
    }
    Ok(())
}

/// Produces a compact unified diff between `old` and `new`.
pub fn unified_diff(label: &str, old: &str, new: &str) -> String {
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{label}"), &format!("b/{label}"))
        .to_string()
}

/// Relative display path inside `root` if possible.
pub fn display_rel(root: &Path, path: &Path) -> String {
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    path.strip_prefix(&canon_root)
        .or_else(|_| path.strip_prefix(root))
        .unwrap_or(path)
        .to_string_lossy()
        .to_string()
}
