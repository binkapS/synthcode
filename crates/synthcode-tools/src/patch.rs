//! Minimal unified diff patcher supporting single- and multi-hunk patches.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum PatchError {
    #[error("invalid patch format: {0}")]
    InvalidFormat(String),
    #[error("hunk context mismatch at line {0}")]
    HunkMismatch(usize),
}

#[derive(Debug, Clone)]
pub struct FilePatch {
    pub path: String,
    pub hunks: Vec<Hunk>,
}

#[derive(Debug, Clone)]
pub struct Hunk {
    pub old_start: usize,
    pub lines: Vec<HunkLine>,
}

#[derive(Debug, Clone)]
pub enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

/// Parses a unified diff string into per-file patches.
pub fn parse_unified_patch(patch: &str) -> Result<Vec<FilePatch>, PatchError> {
    let mut files = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_hunks: Vec<Hunk> = Vec::new();
    let mut current_hunk: Option<Hunk> = None;

    let flush_hunk = |hunks: &mut Vec<Hunk>, h: &mut Option<Hunk>| {
        if let Some(done) = h.take() {
            hunks.push(done);
        }
    };
    let flush_file = |files: &mut Vec<FilePatch>,
                      path: &mut Option<String>,
                      hunks: &mut Vec<Hunk>,
                      h: &mut Option<Hunk>| {
        flush_hunk(hunks, h);
        if let Some(p) = path.take() {
            files.push(FilePatch {
                path: p,
                hunks: std::mem::take(hunks),
            });
        }
    };

    for raw in patch.lines() {
        // When inside a hunk, only `@@ ` starts a new hunk; lines starting with `---` or `+++`
        // can legitimately be removed/added file contents (e.g. YAML `---` or Markdown).
        if let Some(h) = &mut current_hunk {
            if raw.starts_with("@@ ") {
                flush_hunk(&mut current_hunks, &mut current_hunk);
                let old_start = parse_old_start(raw)?;
                current_hunk = Some(Hunk {
                    old_start,
                    lines: Vec::new(),
                });
                continue;
            }
            if let Some(s) = raw.strip_prefix(' ') {
                h.lines.push(HunkLine::Context(s.to_string()));
                continue;
            }
            if let Some(s) = raw.strip_prefix('-') {
                // Check if this is actually the next file's `--- a/...` header.
                if raw.starts_with("--- a/") || raw.starts_with("--- /dev/null") {
                    flush_file(
                        &mut files,
                        &mut current_path,
                        &mut current_hunks,
                        &mut current_hunk,
                    );
                    continue;
                }
                h.lines.push(HunkLine::Remove(s.to_string()));
                continue;
            }
            if let Some(s) = raw.strip_prefix('+') {
                if raw.starts_with("+++ b/") || raw.starts_with("+++ /dev/null") {
                    flush_file(
                        &mut files,
                        &mut current_path,
                        &mut current_hunks,
                        &mut current_hunk,
                    );
                    let p = raw
                        .trim_start_matches("+++ ")
                        .trim()
                        .strip_prefix("b/")
                        .unwrap_or_else(|| raw.trim_start_matches("+++ ").trim())
                        .to_string();
                    current_path = Some(p);
                    continue;
                }
                h.lines.push(HunkLine::Add(s.to_string()));
                continue;
            }
            // Ignore "\ No newline at end of file" markers or blank lines outside prefixes.
            if raw.starts_with("\\ ") {
                continue;
            }
            continue;
        }

        if raw.starts_with("--- ") {
            continue;
        }
        if let Some(rest) = raw.strip_prefix("+++ ") {
            flush_file(
                &mut files,
                &mut current_path,
                &mut current_hunks,
                &mut current_hunk,
            );
            let p = rest
                .trim()
                .strip_prefix("b/")
                .unwrap_or_else(|| rest.trim())
                .to_string();
            current_path = Some(p);
            continue;
        }
        if raw.starts_with("@@ ") {
            flush_hunk(&mut current_hunks, &mut current_hunk);
            let old_start = parse_old_start(raw)?;
            current_hunk = Some(Hunk {
                old_start,
                lines: Vec::new(),
            });
        }
    }

    flush_file(
        &mut files,
        &mut current_path,
        &mut current_hunks,
        &mut current_hunk,
    );
    if files.is_empty() {
        return Err(PatchError::InvalidFormat("no file headers found".into()));
    }
    Ok(files)
}

fn parse_old_start(header: &str) -> Result<usize, PatchError> {
    // Format: @@ -old_start[,old_count] +new_start[,new_count] @@
    let part = header
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.strip_prefix('-'))
        .ok_or_else(|| PatchError::InvalidFormat(format!("bad hunk header: {header}")))?;
    let num = part.split(',').next().unwrap_or(part);
    num.parse::<usize>()
        .map_err(|_| PatchError::InvalidFormat(format!("bad line number in: {header}")))
}

/// Applies parsed hunks to `original` text, preserving line endings (CRLF vs LF)
/// and original trailing-newline state.
pub fn apply_hunks(original: &str, hunks: &[Hunk]) -> Result<String, PatchError> {
    if hunks.is_empty() {
        return Err(PatchError::InvalidFormat("patch contains no hunks".into()));
    }
    let line_ending = if original.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let had_trailing_nl = original.ends_with('\n');
    let mut lines: Vec<String> = original.lines().map(ToOwned::to_owned).collect();
    let mut offset: isize = 0;

    for hunk in hunks {
        let base_idx = hunk.old_start.saturating_sub(1) as isize + offset;
        let mut idx = base_idx.max(0) as usize;
        let mut new_segment = Vec::new();
        let start_idx = idx;

        for item in &hunk.lines {
            match item {
                HunkLine::Context(expected) => {
                    if lines.get(idx).map(String::as_str) != Some(expected.as_str()) {
                        return Err(PatchError::HunkMismatch(idx + 1));
                    }
                    new_segment.push(expected.clone());
                    idx += 1;
                }
                HunkLine::Remove(expected) => {
                    if lines.get(idx).map(String::as_str) != Some(expected.as_str()) {
                        return Err(PatchError::HunkMismatch(idx + 1));
                    }
                    idx += 1;
                }
                HunkLine::Add(added) => {
                    new_segment.push(added.clone());
                }
            }
        }

        let consumed = idx - start_idx;
        let added = new_segment.len();
        lines.splice(start_idx..idx, new_segment);
        offset += added as isize - consumed as isize;
    }

    let mut result = lines.join(line_ending);
    if had_trailing_nl && !result.is_empty() {
        result.push_str(line_ending);
    }
    Ok(result)
}
