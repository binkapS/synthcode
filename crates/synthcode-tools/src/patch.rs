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
    pub old_count: Option<usize>,
    pub new_count: Option<usize>,
    pub lines: Vec<HunkLine>,
    /// When set, the new-file side of this hunk ends without a trailing newline.
    pub new_missing_newline_at_eof: bool,
    /// When set, the old-file side of this hunk ends without a trailing newline.
    pub old_missing_newline_at_eof: bool,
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
    let mut pending_old_header: Option<String> = None;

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
            if !hunks.is_empty() {
                files.push(FilePatch {
                    path: p,
                    hunks: std::mem::take(hunks),
                });
            } else {
                // keep path consumed but drop empty-file entries
                hunks.clear();
            }
        }
    };

    let lines: Vec<&str> = patch.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let raw = lines[i];

        if let Some(h) = &mut current_hunk {
            if raw.starts_with("@@ ") {
                flush_hunk(&mut current_hunks, &mut current_hunk);
                let (old_start, old_count, new_count) = parse_hunk_header(raw)?;
                current_hunk = Some(Hunk {
                    old_start,
                    old_count,
                    new_count,
                    lines: Vec::new(),
                    new_missing_newline_at_eof: false,
                    old_missing_newline_at_eof: false,
                });
                i += 1;
                continue;
            }
            if raw.starts_with("\\ No newline at end of file") {
                // Marker applies to the immediately preceding line.
                if let Some(last) = h.lines.last() {
                    match last {
                        HunkLine::Add(_) | HunkLine::Context(_) => {
                            h.new_missing_newline_at_eof = true;
                        }
                        HunkLine::Remove(_) => {
                            h.old_missing_newline_at_eof = true;
                        }
                    }
                }
                if let Some(last) = h.lines.last() {
                    // If preceding was context, it affects both sides.
                    if matches!(last, HunkLine::Context(_)) {
                        h.old_missing_newline_at_eof = true;
                    }
                }
                i += 1;
                continue;
            }
            if let Some(s) = raw.strip_prefix(' ') {
                h.lines.push(HunkLine::Context(s.to_string()));
                i += 1;
                continue;
            }
            if raw.starts_with("--- ") {
                // Could be a new file header (real header is followed by +++) or a removed line
                // whose content starts with "-- ...".
                let next_is_plus = lines.get(i + 1).is_some_and(|n| n.starts_with("+++ "));
                if next_is_plus {
                    flush_file(
                        &mut files,
                        &mut current_path,
                        &mut current_hunks,
                        &mut current_hunk,
                    );
                    pending_old_header = Some(raw.to_string());
                    i += 1;
                    continue;
                }
                // treat as removed hunk content
                h.lines.push(HunkLine::Remove(raw[1..].to_string()));
                i += 1;
                continue;
            }
            if raw.starts_with("+++ ") {
                // Could be a new file header only when not in hunk body; inside hunk treat as add content.
                h.lines.push(HunkLine::Add(raw[1..].to_string()));
                i += 1;
                continue;
            }
            if let Some(s) = raw.strip_prefix('-') {
                h.lines.push(HunkLine::Remove(s.to_string()));
                i += 1;
                continue;
            }
            if let Some(s) = raw.strip_prefix('+') {
                h.lines.push(HunkLine::Add(s.to_string()));
                i += 1;
                continue;
            }
            // Unknown line ends current hunk context (be tolerant of blank separators).
            if raw.is_empty() {
                i += 1;
                continue;
            }
            // treat as context-less garbage: stop hunk
            flush_hunk(&mut current_hunks, &mut current_hunk);
            continue;
        }

        if raw.starts_with("--- ") {
            // file old header; store and wait for +++.
            let next_is_plus = lines.get(i + 1).is_some_and(|n| n.starts_with("+++ "));
            if next_is_plus {
                flush_file(
                    &mut files,
                    &mut current_path,
                    &mut current_hunks,
                    &mut current_hunk,
                );
                pending_old_header = Some(raw.to_string());
                i += 1;
                continue;
            }
            // stray --- outside hunk without +++: ignore
            i += 1;
            continue;
        }
        if let Some(rest) = raw.strip_prefix("+++ ") {
            // Only accept as file header when we saw a --- header just before.
            if pending_old_header.take().is_some() {
                let p = rest
                    .trim()
                    .strip_prefix("b/")
                    .unwrap_or_else(|| rest.trim())
                    .to_string();
                current_path = Some(p);
                i += 1;
                continue;
            }
            // else ignore stray +++
            i += 1;
            continue;
        }
        if raw.starts_with("@@ ") {
            // Hunk without explicit headers is invalid.
            if current_path.is_none() {
                return Err(PatchError::InvalidFormat(
                    "hunk appears before file header".into(),
                ));
            }
            flush_hunk(&mut current_hunks, &mut current_hunk);
            let (old_start, old_count, new_count) = parse_hunk_header(raw)?;
            current_hunk = Some(Hunk {
                old_start,
                old_count,
                new_count,
                lines: Vec::new(),
                new_missing_newline_at_eof: false,
                old_missing_newline_at_eof: false,
            });
            i += 1;
            continue;
        }
        i += 1;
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
    for f in &files {
        if f.hunks.is_empty() {
            return Err(PatchError::InvalidFormat(format!(
                "file '{}' has no hunks",
                f.path
            )));
        }
        for (idx, h) in f.hunks.iter().enumerate() {
            validate_hunk_counts(f.path.as_str(), idx, h)?;
        }
    }
    Ok(files)
}

fn parse_hunk_header(header: &str) -> Result<(usize, Option<usize>, Option<usize>), PatchError> {
    // Format: @@ -old_start[,old_count] +new_start[,new_count] @@
    let mut parts = header.split_whitespace();
    let _at = parts.next();
    let old = parts
        .next()
        .and_then(|s| s.strip_prefix('-'))
        .ok_or_else(|| PatchError::InvalidFormat(format!("bad hunk header: {header}")))?;
    let new = parts
        .next()
        .and_then(|s| s.strip_prefix('+'))
        .ok_or_else(|| PatchError::InvalidFormat(format!("bad hunk header: {header}")))?;
    let (old_start, old_count) = parse_range(old, header)?;
    let (_new_start, new_count) = parse_range(new, header)?;
    Ok((old_start, old_count, new_count))
}

fn parse_range(part: &str, header: &str) -> Result<(usize, Option<usize>), PatchError> {
    let mut it = part.split(',');
    let start = it
        .next()
        .unwrap_or(part)
        .parse::<usize>()
        .map_err(|_| PatchError::InvalidFormat(format!("bad line number in: {header}")))?;
    let count = match it.next() {
        Some(c) => Some(
            c.parse::<usize>()
                .map_err(|_| PatchError::InvalidFormat(format!("bad line count in: {header}")))?,
        ),
        None => None,
    };
    Ok((start, count))
}

fn validate_hunk_counts(path: &str, idx: usize, h: &Hunk) -> Result<(), PatchError> {
    let old_actual = h
        .lines
        .iter()
        .filter(|l| matches!(l, HunkLine::Context(_) | HunkLine::Remove(_)))
        .count();
    let new_actual = h
        .lines
        .iter()
        .filter(|l| matches!(l, HunkLine::Context(_) | HunkLine::Add(_)))
        .count();
    if let Some(expected) = h.old_count {
        if expected != old_actual {
            return Err(PatchError::InvalidFormat(format!(
                "hunk {} in '{}' old line count mismatch: header={} actual={}",
                idx + 1,
                path,
                expected,
                old_actual
            )));
        }
    }
    if let Some(expected) = h.new_count {
        if expected != new_actual {
            return Err(PatchError::InvalidFormat(format!(
                "hunk {} in '{}' new line count mismatch: header={} actual={}",
                idx + 1,
                path,
                expected,
                new_actual
            )));
        }
    }
    Ok(())
}

/// Applies parsed hunks to `original` text, preserving line endings (CRLF vs LF)
/// and original trailing-newline state unless the patch explicitly indicates otherwise.
fn detect_line_ending(s: &str) -> &'static str {
    let crlf = s.matches("\r\n").count();
    let total_lf = s.as_bytes().iter().filter(|&&b| b == b'\n').count();
    let lf_only = total_lf.saturating_sub(crlf);
    if crlf > 0 && lf_only == 0 {
        "\r\n"
    } else if crlf > 0 && crlf >= lf_only {
        // mixed but mostly CRLF: preserve CRLF
        "\r\n"
    } else {
        "\n"
    }
}

pub fn apply_hunks(original: &str, hunks: &[Hunk]) -> Result<String, PatchError> {
    if hunks.is_empty() {
        return Err(PatchError::InvalidFormat("patch contains no hunks".into()));
    }
    let line_ending = detect_line_ending(original);
    let mut had_trailing_nl = original.ends_with('\n');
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

        // If this hunk consumed to end of original, honor "No newline at end of file" markers.
        let touches_eof = idx == lines.len();
        let last_is_new_side = hunk
            .lines
            .last()
            .is_some_and(|l| matches!(l, HunkLine::Context(_) | HunkLine::Add(_)));
        let last_is_old_side = hunk
            .lines
            .last()
            .is_some_and(|l| matches!(l, HunkLine::Context(_) | HunkLine::Remove(_)));
        if touches_eof {
            if hunk.new_missing_newline_at_eof {
                had_trailing_nl = false;
            } else if hunk.old_missing_newline_at_eof && last_is_old_side && !last_is_new_side {
                // Old side explicitly lacked newline and new side removed/replaced terminal line
                // with no new-side terminal line: preserve missing newline.
                had_trailing_nl = false;
            } else if hunk.old_missing_newline_at_eof && last_is_new_side && !hunk.new_missing_newline_at_eof {
                // Old side lacked newline marker was seen on context; absence of new marker
                // on new-side context means keep newline state as original unless explicit.
                // Preserve original to avoid guessing.
            }
            // When no explicit marker is present, preserve original trailing-newline state.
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
