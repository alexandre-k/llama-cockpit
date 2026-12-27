/// Display width helpers and UTF-8-safe text input editor.
pub use crate::text::{char_width, truncate_display, wrap_text};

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
    use agent_chat_core::text::str_width;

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
        assert_eq!(
            wrap_text("「日本語」、テスト。", 8),
            vec!["「日本語", "」、テス", "ト。"]
        );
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
