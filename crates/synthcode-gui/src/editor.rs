//! Pure text-editor helpers (no gpui dependency) so they can be unit tested.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modifiers { pub control: bool, pub alt: bool, pub shift: bool, pub platform: bool }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyLike { pub key: String, pub key_char: Option<String> }

pub fn typed_char(key: &str, key_char: Option<&str>, mods: Modifiers) -> Option<String> {
    if mods.control || mods.alt || mods.platform { return None; }
    let k = key.to_lowercase();
    match k.as_str() {
        "enter"|"tab"|"escape"|"backspace"|"delete"|"up"|"down"|"left"|"right"|"home"|"end"|"pageup"|"pagedown"|"f1"|"f2"|"f3"|"f4"|"f5"|"f6"|"f7"|"f8"|"f9"|"f10"|"f11"|"f12" => return None,
        _ => {}
    }
    if k.starts_with("f") && k[1..].parse::<u32>().is_ok() { return None; }
    if let Some(kc) = key_char {
        if kc.is_empty() { return None; }
        if kc.chars().any(|c| c.is_control()) { return None; }
        return Some(kc.to_string());
    }
    if key == "space" { return Some(" ".into()); }
    if key.chars().count() == 1 {
        let ch = key.chars().next().unwrap();
        if ch.is_control() { return None; }
        if mods.shift { return Some(ch.to_uppercase().to_string()); }
        return Some(key.to_string());
    }
    None
}

fn prev_char_boundary(s: &str, i: usize) -> usize {
    if i == 0 { return 0; }
    let mut p = i.saturating_sub(1);
    while p > 0 && !s.is_char_boundary(p) { p -= 1; }
    p
}
fn next_char_boundary(s: &str, i: usize) -> usize {
    if i >= s.len() { return s.len(); }
    let mut n = (i + 1).min(s.len());
    while n < s.len() && !s.is_char_boundary(n) { n += 1; }
    n
}

pub fn clamp_cursor(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) { i -= 1; }
    i
}

pub fn line_start(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor(s, cursor);
    s[..c].rfind('\n').map(|i| i + 1).unwrap_or(0)
}
pub fn line_end(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor(s, cursor);
    match s[c..].find('\n') { Some(i) => c + i, None => s.len() }
}

pub fn move_left(s: &str, cursor: usize) -> usize { prev_char_boundary(s, clamp_cursor(s, cursor)) }
pub fn move_right(s: &str, cursor: usize) -> usize { next_char_boundary(s, clamp_cursor(s, cursor)) }

pub fn move_up(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor(s, cursor);
    let ls = line_start(s, c);
    if ls == 0 { return c; }
    let col = s[ls..c].chars().count();
    let prev_end = ls - 1; // '\n'
    let prev_start = line_start(s, prev_end);
    let prev = &s[prev_start..prev_end];
    for (n, (off, _)) in prev.char_indices().enumerate() {
        if n == col { return prev_start + off; }
    }
    prev_end
}
pub fn move_down(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor(s, cursor);
    let le = line_end(s, c);
    if le >= s.len() { return c; }
    let ls = line_start(s, c);
    let col = s[ls..c].chars().count();
    let next_start = le + 1;
    let next_end = line_end(s, next_start);
    let next = &s[next_start..next_end];
    for (n, (off, _)) in next.char_indices().enumerate() {
        if n == col { return next_start + off; }
    }
    next_end
}

pub fn is_word_char(ch: char) -> bool { ch.is_alphanumeric() || ch == '_' }

pub fn move_word_left(s: &str, cursor: usize) -> usize {
    let mut i = clamp_cursor(s, cursor);
    if i == 0 { return 0; }
    i = prev_char_boundary(s, i);
    while i > 0 {
        let ch = s[i..].chars().next().unwrap();
        if !is_word_char(ch) { i = prev_char_boundary(s, i); } else { break; }
    }
    while i > 0 {
        let prev = prev_char_boundary(s, i);
        let ch = s[prev..].chars().next().unwrap();
        if is_word_char(ch) { i = prev; } else { break; }
    }
    i
}
pub fn move_word_right(s: &str, cursor: usize) -> usize {
    let mut i = clamp_cursor(s, cursor);
    let len = s.len();
    while i < len {
        let ch = s[i..].chars().next().unwrap();
        if is_word_char(ch) { i = next_char_boundary(s, i); } else { break; }
    }
    while i < len {
        let ch = s[i..].chars().next().unwrap();
        if !is_word_char(ch) { i = next_char_boundary(s, i); } else { break; }
    }
    i
}

pub fn delete_word_left(s: &mut String, cursor: &mut usize, anchor: &mut usize) -> bool {
    if *cursor != *anchor {
        let a = (*cursor).min(*anchor); let b = (*cursor).max(*anchor);
        s.drain(a..b); *cursor=a; *anchor=a; return true;
    }
    let new = move_word_left(s, *cursor);
    if new == *cursor { return false; }
    s.drain(new..*cursor); *cursor=new; *anchor=new; true
}
pub fn delete_word_right(s: &mut String, cursor: &mut usize, anchor: &mut usize) -> bool {
    if *cursor != *anchor {
        let a = (*cursor).min(*anchor); let b = (*cursor).max(*anchor);
        s.drain(a..b); *cursor=a; *anchor=a; return true;
    }
    let new = move_word_right(s, *cursor);
    if new == *cursor { return false; }
    s.drain(*cursor..new); *anchor=*cursor; true
}

pub fn insert_text(s: &mut String, cursor: &mut usize, anchor: &mut usize, text: &str) {
    let a = (*cursor).min(*anchor); let b = (*cursor).max(*anchor);
    if a != b { s.drain(a..b); *cursor=a; *anchor=a; }
    s.insert_str(*cursor, text);
    *cursor += text.len();
    *anchor = *cursor;
}

pub fn sanitize_single_line(text: &str) -> String {
    text.replace("\r\n", " ").replace('\n', " ").replace('\r', " ")
}

pub fn cursor_line_index(s: &str, cursor: usize) -> usize {
    let c = clamp_cursor(s, cursor);
    s[..c].bytes().filter(|b| *b == b'\n').count()
}

pub fn line_count(s: &str) -> usize {
    if s.is_empty() { 1 } else { s.bytes().filter(|b| *b == b'\n').count() + 1 }
}

/// Returns (start_line, end_line_exclusive) keeping cursor line visible.
pub fn visible_line_range(total_lines: usize, cursor_line: usize, visible_rows: usize) -> (usize, usize) {
    let total = total_lines.max(1);
    let visible = visible_rows.max(1).min(total);
    let cursor = cursor_line.min(total.saturating_sub(1));
    let mut start = if cursor + 1 > visible { cursor + 1 - visible } else { 0 };
    let mut end = (start + visible).min(total);
    if cursor < start { start = cursor; end = (start + visible).min(total); }
    if cursor >= end { end = (cursor + 1).min(total); start = end.saturating_sub(visible); }
    (start, end)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderSegment {
    Text(String),
    Selected(String),
    Caret,
}

/// Render segments for one line [line_start,line_end) (excluding newline).
pub fn line_render_segments(text: &str, line_start: usize, line_end: usize, cursor: usize, sel_s: usize, sel_e: usize) -> Vec<RenderSegment> {
    let ls = clamp_cursor(text, line_start.min(text.len()));
    let le = clamp_cursor(text, line_end.min(text.len()).max(ls));
    let cursor = clamp_cursor(text, cursor);
    let a = clamp_cursor(text, sel_s.min(sel_e).min(text.len()));
    let b = clamp_cursor(text, sel_s.max(sel_e).min(text.len()));
    let mut out = Vec::new();
    let mut points = vec![ls, le];
    if cursor >= ls && cursor <= le { points.push(cursor); }
    if a >= ls && a <= le { points.push(a); }
    if b >= ls && b <= le { points.push(b); }
    points.sort();
    points.dedup();
    for w in points.windows(2) {
        let start = w[0]; let end = w[1];
        if cursor == start && cursor >= ls && cursor <= le {
            out.push(RenderSegment::Caret);
        }
        if end > start {
            let chunk = text[start..end].to_string();
            if !chunk.is_empty() {
                if start >= a && end <= b && a < b {
                    out.push(RenderSegment::Selected(chunk));
                } else {
                    out.push(RenderSegment::Text(chunk));
                }
            }
        }
    }
    if (cursor == le || (cursor == ls && ls == le)) && !out.iter().any(|s| matches!(s, RenderSegment::Caret)) {
        out.push(RenderSegment::Caret);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn mods(c:bool,a:bool,s:bool,p:bool)->Modifiers{Modifiers{control:c,alt:a,shift:s,platform:p}}
    #[test]
    fn typed_char_handles_shift_and_key_char() {
        assert_eq!(typed_char("a", Some("A"), mods(false,false,true,false)), Some("A".into()));
        assert_eq!(typed_char("slash", Some("?"), mods(false,false,true,false)), Some("?".into()));
        assert_eq!(typed_char("space", None, mods(false,false,false,false)), Some(" ".into()));
        assert_eq!(typed_char("a", Some("a"), mods(true,false,false,false)), None);
        assert_eq!(typed_char("enter", Some("\n"), mods(false,false,false,false)), None);
        assert_eq!(typed_char("f1", None, mods(false,false,false,false)), None);
        assert_eq!(typed_char("c", Some("ç"), mods(false,false,false,false)), Some("ç".into()));
    }
    #[test]
    fn line_and_word_movement() {
        let s = "hello world\nsecond line";
        assert_eq!(line_start(s, 3), 0);
        assert_eq!(line_end(s, 3), 11);
        assert_eq!(move_word_right(s, 0), 6);
        assert_eq!(move_word_right("hello", 0), 5);
        assert_eq!(move_word_left(s, 6), 0);
        let down = move_down(s, 1);
        assert_eq!(&s[down..down+1], "e");
        let up = move_up(s, down);
        assert_eq!(up, 1);
    }
    #[test]
    fn delete_word_left_works() {
        let mut s = "hello world".to_string();
        let mut c = s.len(); let mut a = c;
        delete_word_left(&mut s, &mut c, &mut a);
        assert_eq!(s, "hello ");
        assert_eq!(c, 6);
    }
    #[test]
    fn sanitize_single_line_removes_newlines() {
        assert_eq!(sanitize_single_line("a\nb\r\nc"), "a b c");
    }
    #[test]
    fn visible_line_range_keeps_cursor_visible() {
        assert_eq!(visible_line_range(10, 0, 3), (0, 3));
        assert_eq!(visible_line_range(10, 9, 3), (7, 10));
        assert_eq!(visible_line_range(10, 5, 3), (3, 6));
        assert_eq!(visible_line_range(2, 1, 5), (0, 2));
        assert_eq!(cursor_line_index("a\nb\nc", 4), 2);
        assert_eq!(line_count("a\nb\nc"), 3);
    }
    #[test]
    fn line_segments_emit_single_caret() {
        let s = "hello";
        let segs = line_render_segments(s, 0, 5, 2, 2, 2);
        assert_eq!(segs.iter().filter(|s| matches!(s, RenderSegment::Caret)).count(), 1);
        assert_eq!(segs, vec![RenderSegment::Text("he".into()), RenderSegment::Caret, RenderSegment::Text("llo".into())]);
        let segs_end = line_render_segments(s, 0, 5, 5, 5, 5);
        assert_eq!(segs_end.iter().filter(|s| matches!(s, RenderSegment::Caret)).count(), 1);
        assert!(matches!(segs_end.last(), Some(RenderSegment::Caret)));
        let segs_empty = line_render_segments("", 0, 0, 0, 0, 0);
        assert_eq!(segs_empty, vec![RenderSegment::Caret]);
        let segs_back = line_render_segments(s, 0, 5, 1, 4, 1);
        assert_eq!(segs_back.iter().filter(|s| matches!(s, RenderSegment::Caret)).count(), 1);
        assert!(segs_back.iter().any(|s| matches!(s, RenderSegment::Selected(t) if t=="ell")));
        assert!(matches!(segs_back[1], RenderSegment::Caret));
        let segs_start = line_render_segments(s, 0, 5, 0, 0, 0);
        assert_eq!(segs_start[0], RenderSegment::Caret);
        assert_eq!(segs_start.iter().filter(|s| matches!(s, RenderSegment::Caret)).count(), 1);
        let t = "hello\nworld";
        let segs_line2 = line_render_segments(t, 6, 11, 1, 8, 1);
        assert!(segs_line2.iter().all(|s| !matches!(s, RenderSegment::Caret)));
        assert!(segs_line2.iter().any(|s| matches!(s, RenderSegment::Selected(x) if x=="wo")));
    }
}
