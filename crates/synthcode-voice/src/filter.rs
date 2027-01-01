//! Code-aware Speech Normalizer and early-flush Sentence Chunker for low TTFA.

use synthcode_config::VoiceVerbosity;

/// Normalizes LLM markdown/code/diff output into concise, pleasant spoken text.
pub fn normalize_for_speech(input: &str, verbosity: VoiceVerbosity) -> String {
    match verbosity {
        VoiceVerbosity::Off => return String::new(),
        VoiceVerbosity::Alerts => {
            let mut in_fence = false;
            for raw in input.lines() {
                let t = raw.trim();
                if t.starts_with("```") {
                    in_fence = !in_fence;
                    continue;
                }
                if in_fence || t.is_empty() {
                    continue;
                }
                return clean_prose_line(t).chars().take(120).collect();
            }
            return String::new();
        }
        VoiceVerbosity::Summary | VoiceVerbosity::Full => {}
    }

    let mut out: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut fence_lang = String::new();
    let mut fence_lines: usize = 0;

    for raw_line in input.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            if !in_fence {
                in_fence = true;
                fence_lang = trimmed.trim_start_matches('`').trim().to_string();
                fence_lines = 0;
            } else {
                in_fence = false;
                let summary = if fence_lang == "diff" {
                    format!("Applied a diff snippet of {fence_lines} lines.")
                } else if fence_lang.is_empty() {
                    format!("Updated a code snippet of {fence_lines} lines.")
                } else {
                    format!("Updated a {fence_lang} snippet of {fence_lines} lines.")
                };
                out.push(summary);
                fence_lang.clear();
            }
            continue;
        }

        if in_fence {
            fence_lines += 1;
            continue;
        }

        // Collapse unified diff header / hunk / raw patch lines.
        if trimmed.starts_with("@@")
            || trimmed.starts_with("+++ ")
            || trimmed.starts_with("--- ")
            || (raw_line.starts_with('+') && !raw_line.starts_with("++"))
            || (raw_line.starts_with('-') && !raw_line.starts_with("--"))
        {
            continue;
        }

        if trimmed.is_empty() {
            continue;
        }

        let cleaned = clean_prose_line(trimmed);
        if !cleaned.is_empty() {
            out.push(cleaned);
        }
    }

    out.join(" ")
}

fn clean_prose_line(line: &str) -> String {
    // Strip markdown heading markers & bullet prefixes.
    let s = line
        .trim_start_matches('#')
        .trim_start_matches("- ")
        .trim_start_matches("* ")
        .trim();

    let stripped_links = strip_markdown_links(s);
    let mut words = Vec::new();
    for token in stripped_links.split_whitespace() {
        // Skip bare URLs.
        if token.starts_with("http://") || token.starts_with("https://") {
            continue;
        }
        // Shorten long hex hashes (e.g., git SHAs).
        if is_hex_hash(token) {
            let short: String = token.chars().take(4).collect();
            words.push(format!("hash {short}"));
            continue;
        }
        // Shorten deep filesystem paths to basename.
        let unquoted = token.trim_matches('`').trim_matches(|c| matches!(c, ',' | '.' | ';' | ':'));
        if unquoted.contains('/') && unquoted.len() > 24 && !unquoted.starts_with("a/") {
            if let Some(base) = unquoted.rsplit('/').next()
                && !base.is_empty()
            {
                words.push(base.replace('_', " "));
                continue;
            }
        }
        // Lightly clean markdown emphasis and inline code backticks.
        let stripped = token
            .replace("**", "")
            .replace('`', "")
            .replace('*', "");
        let spaced = if stripped.contains('_') && !stripped.contains(' ') {
            stripped.replace('_', " ")
        } else {
            stripped
        };
        if !spaced.is_empty() {
            words.push(spaced);
        }
    }

    words.join(" ")
}

fn strip_markdown_links(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(mid) = after_open.find("](") {
            let text = &after_open[..mid];
            let after_mid = &after_open[mid + 2..];
            if let Some(close) = after_mid.find(')') {
                out.push_str(text);
                rest = &after_mid[close + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn is_hex_hash(s: &str) -> bool {
    let trimmed = s.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    trimmed.len() >= 12 && trimmed.chars().all(|c| c.is_ascii_hexdigit())
}

/// Incremental sentence chunker that flushes early for minimal time-to-first-audio.
#[derive(Debug, Default)]
pub struct SentenceChunker {
    buf: String,
    first_emitted: bool,
}

impl SentenceChunker {
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.buf.push_str(delta);
        let mut ready = Vec::new();
        loop {
            let split_idx = self.find_split();
            let Some(idx) = split_idx else {
                break;
            };
            let chunk = self.buf[..=idx].trim().to_string();
            self.buf = self.buf[idx + 1..].to_string();
            if !chunk.is_empty() {
                self.first_emitted = true;
                ready.push(chunk);
            }
        }
        ready
    }

    pub fn flush(&mut self) -> Option<String> {
        let rest = self.buf.trim().to_string();
        self.buf.clear();
        if rest.is_empty() { None } else { Some(rest) }
    }

    fn find_split(&self) -> Option<usize> {
        let min_words = if self.first_emitted { 3 } else { 6 };
        let mut words = 0usize;
        let mut in_word = false;
        for (i, ch) in self.buf.char_indices() {
            if ch.is_whitespace() {
                in_word = false;
            } else if !in_word {
                in_word = true;
                words += 1;
            }
            if matches!(ch, '.' | '?' | '!' | '\n') && words >= min_words {
                return Some(i);
            }
            if !self.first_emitted && ch == ':' && words >= min_words {
                return Some(i);
            }
        }
        None
    }
}
