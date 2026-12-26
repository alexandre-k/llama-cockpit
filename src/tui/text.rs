/// Display width helpers and UTF-8-safe text input editor.

pub fn char_width(c: char) -> usize {
    let cp = c as u32;
    if c.is_control() || cp == 0 {
        return 0;
    }
    // Combining marks / zero-width characters
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    ) {
        return 0;
    }
    // East Asian Wide / Fullwidth / CJK / Hangul / Common Emoji ranges
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x3190..=0x3247
            | 0x3250..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6B
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F9FF
            | 0x1FA00..=0x1FAFF
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

pub fn truncate_display(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if str_width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let limit = max_width - 1;
    let mut w = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let cw = char_width(ch);
        if w + cw > limit {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Wrap text into lines fitting within `max_width` display columns.
/// Preserves explicit `\n` newlines, prefers breaking ASCII text at whitespace,
/// and wraps CJK / long unspaced tokens cleanly on character boundaries.
pub fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    let width = max_width.max(1);
    let mut result = Vec::new();
    for raw_line in text.split('\n') {
        let raw_line = raw_line.trim_end_matches('\r');
        if raw_line.is_empty() {
            result.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        let chars: Vec<char> = raw_line.chars().collect();
        let mut i = 0usize;

        while i < chars.len() {
            let ch = chars[i];
            if ch.is_ascii_whitespace() {
                // Collect whitespace run
                let start = i;
                while i < chars.len() && chars[i].is_ascii_whitespace() {
                    i += 1;
                }
                let run: String = chars[start..i].iter().collect();
                let rw = str_width(&run);
                if cur_w == 0 {
                    // Preserve leading indentation if it fits
                    if rw <= width {
                        cur.push_str(&run);
                        cur_w += rw;
                    }
                    continue;
                }
                if cur_w + rw <= width {
                    cur.push_str(&run);
                    cur_w += rw;
                } else {
                    result.push(cur.trim_end().to_string());
                    cur.clear();
                    cur_w = 0;
                }
                continue;
            }

            let cw = char_width(ch);
            if cw == 2 {
                // CJK/wide char can wrap on any char boundary
                if cur_w + cw > width && cur_w > 0 {
                    result.push(cur);
                    cur = String::new();
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
                i += 1;
                continue;
            }

            // Collect contiguous non-whitespace, non-wide token
            let start = i;
            let mut tok_w = 0usize;
            while i < chars.len() && !chars[i].is_ascii_whitespace() && char_width(chars[i]) < 2 {
                tok_w += char_width(chars[i]);
                i += 1;
            }
            if cur_w + tok_w <= width {
                for &tc in &chars[start..i] {
                    cur.push(tc);
                }
                cur_w += tok_w;
            } else if tok_w <= width {
                if cur_w > 0 {
                    result.push(cur.trim_end().to_string());
                    cur.clear();
                }
                for &tc in &chars[start..i] {
                    cur.push(tc);
                }
                cur_w = tok_w;
            } else {
                // Token itself is wider than `width`: break across lines by char
                for &tc in &chars[start..i] {
                    let tw = char_width(tc);
                    if cur_w + tw > width && cur_w > 0 {
                        result.push(cur);
                        cur = String::new();
                        cur_w = 0;
                    }
                    cur.push(tc);
                    cur_w += tw;
                }
            }
        }
        result.push(cur);
    }
    if result.is_empty() {
        result.push(String::new());
    }
    result
}

#[derive(Debug, Clone, Default)]
pub struct TextInput {
    buf: String,
    /// Cursor position measured in Unicode scalar values (chars).
    cursor: usize,
}

impl TextInput {
    pub fn new(initial: impl Into<String>) -> Self {
        let buf = initial.into();
        let cursor = buf.chars().count();
        Self { buf, cursor }
    }

    pub fn value(&self) -> &str {
        &self.buf
    }

    pub fn split_at_cursor(&self) -> (&str, &str) {
        let idx = self.byte_idx(self.cursor);
        (&self.buf[..idx], &self.buf[idx..])
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn clear(&mut self) {
        self.buf.clear();
        self.cursor = 0;
    }

    pub fn set_value(&mut self, s: impl Into<String>) {
        self.buf = s.into();
        self.cursor = self.buf.chars().count();
    }

    fn byte_idx(&self, char_idx: usize) -> usize {
        self.buf
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.buf.len())
    }

    pub fn insert_char(&mut self, ch: char) {
        let idx = self.byte_idx(self.cursor);
        self.buf.insert(idx, ch);
        self.cursor += 1;
    }

    pub fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    #[cfg(test)]
    pub fn insert_str(&mut self, s: &str) {
        let idx = self.byte_idx(self.cursor);
        self.buf.insert_str(idx, s);
        self.cursor += s.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.byte_idx(self.cursor);
        let start = self.byte_idx(self.cursor - 1);
        self.buf.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        let len = self.buf.chars().count();
        if self.cursor >= len {
            return;
        }
        let start = self.byte_idx(self.cursor);
        let end = self.byte_idx(self.cursor + 1);
        self.buf.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Soft-wrap buffer at `max_width` display columns and return `(lines, cursor_row, cursor_col)`.
    pub fn wrap_with_cursor(&self, max_width: usize) -> (Vec<String>, usize, usize) {
        let width = max_width.max(1);
        let mut lines = Vec::new();
        let mut cur = String::new();
        let mut cur_w = 0usize;
        let mut cur_row = 0usize;
        let mut cur_col = 0usize;
        let mut found_cursor = false;

        for (idx, ch) in self.buf.chars().enumerate() {
            if idx == self.cursor {
                cur_row = lines.len();
                cur_col = cur_w;
                found_cursor = true;
            }
            if ch == '\n' {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
                continue;
            }
            let cw = char_width(ch);
            if cur_w > 0 && cur_w + cw > width {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            cur.push(ch);
            cur_w += cw;
        }
        if !found_cursor {
            cur_row = lines.len();
            cur_col = cur_w;
        }
        lines.push(cur);
        if lines.is_empty() {
            lines.push(String::new());
        }
        (lines, cur_row, cur_col)
    }

    pub fn move_right(&mut self) {
        let len = self.buf.chars().count();
        if self.cursor < len {
            self.cursor += 1;
        }
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.buf.chars().count();
    }

    /// Return (row, col_display_width) of the cursor within the wrapped-by-newline text.
    pub fn cursor_line_col(&self) -> (usize, usize) {
        let mut row = 0usize;
        let mut col = 0usize;
        for (i, ch) in self.buf.chars().enumerate() {
            if i == self.cursor {
                break;
            }
            if ch == '\n' {
                row += 1;
                col = 0;
            } else {
                col += char_width(ch);
            }
        }
        (row, col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_str_width_ascii_and_cjk() {
        assert_eq!(str_width("hello"), 5);
        assert_eq!(str_width("日本語"), 6);
        assert_eq!(str_width("a日b本"), 6);
        assert_eq!(str_width(""), 0);
    }

    #[test]
    fn test_truncate_display() {
        assert_eq!(truncate_display("hello", 10), "hello");
        assert_eq!(truncate_display("hello world", 6), "hello…");
        assert_eq!(truncate_display("日本語テスト", 7), "日本語…");
        assert_eq!(truncate_display("日本語テスト", 6), "日本…");
    }

    #[test]
    fn test_wrap_text_ascii_and_cjk() {
        assert_eq!(wrap_text("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap_text("日本語テスト", 6), vec!["日本語", "テスト"]);
        assert_eq!(wrap_text("「日本語」、テスト。", 8), vec!["「日本語", "」、テス", "ト。"]);
        assert_eq!(wrap_text("a\r\nb", 10), vec!["a", "b"]);
        assert_eq!(wrap_text("a\nb", 10), vec!["a", "b"]);
        assert_eq!(wrap_text("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn test_text_input_utf8() {
        let mut ti = TextInput::new("");
        ti.insert_char('日');
        ti.insert_char('本');
        ti.insert_char('語');
        assert_eq!(ti.value(), "日本語");
        assert_eq!(ti.cursor_line_col(), (0, 6));
        ti.move_left();
        ti.insert_char('!');
        assert_eq!(ti.value(), "日本!語");
        ti.backspace();
        assert_eq!(ti.value(), "日本語");
        ti.home();
        ti.delete();
        assert_eq!(ti.value(), "本語");
        ti.end();
        ti.insert_newline();
        ti.insert_str("test");
        assert_eq!(ti.value(), "本語\ntest");
        assert_eq!(ti.cursor_line_col(), (1, 4));
    }

    #[test]
    fn test_wrap_with_cursor() {
        let mut ti = TextInput::new("abcdefghij");
        let (lines, row, col) = ti.wrap_with_cursor(4);
        assert_eq!(lines, vec!["abcd", "efgh", "ij"]);
        assert_eq!((row, col), (2, 2));
        ti.move_left();
        let (_, row2, col2) = ti.wrap_with_cursor(4);
        assert_eq!((row2, col2), (2, 1));
    }
}
