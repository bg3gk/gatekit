//! Selections use UTF-8 byte offsets. Display positions count Unicode scalars.
use std::{collections::VecDeque, ops::Range};

pub(super) use crate::research::inspector::{COMMAND_BYTES as LIMIT, SCRIPT_BYTES as SCRIPT_LIMIT};
const UNDO: usize = 32;

#[derive(Clone, Default)]
struct State {
    text: String,
    anchor: usize,
    caret: usize,
}

#[derive(Default)]
pub(super) struct Document {
    script: bool,
    state: State,
    desired_column: Option<usize>,
    undo: VecDeque<State>,
    redo: Vec<State>,
    revision: u64,
}

pub(super) fn offset(text: &str, column: usize) -> usize {
    text.char_indices()
        .nth(column)
        .map_or(text.len(), |(byte, _)| byte)
}

impl Document {
    pub fn as_script(&mut self) -> &mut Self {
        self.script = true;
        self
    }
    pub fn snapshot(&self) -> serde_json::Value {
        let (line, column) = self.position();
        let range = self.range();
        serde_json::json!({
            "text": self.text(),
            "revision": self.revision(),
            "selection": {
                "anchor": self.state.anchor, "caret": self.caret(),
                "start": range.start, "end": range.end,
            },
            "line": line, "column": column,
            "undo": !self.undo.is_empty(), "redo": !self.redo.is_empty(),
        })
    }

    pub fn text(&self) -> &str {
        &self.state.text
    }
    pub fn caret(&self) -> usize {
        self.state.caret
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn range(&self) -> Range<usize> {
        self.state.anchor.min(self.caret())..self.state.anchor.max(self.caret())
    }
    pub fn selected(&self) -> &str {
        &self.text()[self.range()]
    }
    pub fn position(&self) -> (usize, usize) {
        let before = &self.text()[..self.caret()];
        (
            before.matches('\n').count(),
            before.rsplit('\n').next().unwrap().chars().count(),
        )
    }
    pub fn select_all(&mut self) {
        self.state.anchor = 0;
        self.move_to(self.text().len(), true);
    }
    pub fn move_to(&mut self, offset: usize, extend: bool) {
        self.state.caret = self
            .text()
            .floor_char_boundary(offset.min(self.text().len()));
        if !extend {
            self.state.anchor = self.state.caret;
        }
        self.desired_column = None;
    }
    fn line(&self) -> Range<usize> {
        let text = self.text();
        let start = text[..self.caret()].rfind('\n').map_or(0, |n| n + 1);
        let end = text[self.caret()..]
            .find('\n')
            .map_or(text.len(), |n| self.caret() + n);
        start..end
    }
    pub fn edge(&mut self, end: bool, whole: bool, extend: bool) {
        let range = if whole {
            0..self.text().len()
        } else {
            self.line()
        };
        self.move_to(if end { range.end } else { range.start }, extend);
    }
    pub fn vertical(&mut self, down: bool, extend: bool) {
        let line = self.line();
        let column = self.desired_column.unwrap_or_else(|| self.position().1);
        let text = self.text();
        let next = if down {
            if line.end == text.len() {
                return;
            }
            let start = line.end + 1;
            let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
            start..end
        } else {
            if line.start == 0 {
                return;
            }
            let end = line.start - 1;
            text[..end].rfind('\n').map_or(0, |n| n + 1)..end
        };
        self.move_to(next.start + offset(&text[next], column), extend);
        self.desired_column = Some(column);
    }
    pub fn horizontal(&mut self, right: bool, word: bool, extend: bool) {
        if !extend && !self.range().is_empty() {
            let r = self.range();
            self.move_to(if right { r.end } else { r.start }, false);
            return;
        }
        let text = self.text();
        let mut at = self.caret();
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        if right {
            let mut chars = text[at..].chars().peekable();
            if word {
                while chars.peek().copied().is_some_and(is_word) {
                    at += chars.next().unwrap().len_utf8();
                }
                while chars.peek().copied().is_some_and(|c| !is_word(c)) {
                    at += chars.next().unwrap().len_utf8();
                }
            } else if let Some(c) = chars.next() {
                at += c.len_utf8();
            }
        } else {
            let mut chars = text[..at].chars().rev().peekable();
            if word {
                while chars.peek().copied().is_some_and(|c| !is_word(c)) {
                    at -= chars.next().unwrap().len_utf8();
                }
                while chars.peek().copied().is_some_and(is_word) {
                    at -= chars.next().unwrap().len_utf8();
                }
            } else if let Some(c) = chars.next() {
                at -= c.len_utf8();
            }
        }
        self.move_to(at, extend)
    }

    /// Loading a different document must not make the previous file's contents undoable here.
    pub fn load(&mut self, text: String) {
        self.state = State {
            text,
            ..State::default()
        };
        self.desired_column = None;
        self.revision += 1;
        self.undo.clear();
        self.redo.clear();
    }
    pub fn replace(&mut self, value: &str) -> Result<(), &'static str> {
        self.replace_range(self.range(), value)
    }
    pub fn replace_range(&mut self, range: Range<usize>, value: &str) -> Result<(), &'static str> {
        let limit = if self.script { SCRIPT_LIMIT } else { LIMIT };
        let len = self.text().len() - range.len() + value.len();
        if len > limit {
            return Err("Edit exceeds the draft byte limit. Nothing was truncated.");
        }
        if value
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
        {
            return Err("Unsupported control character");
        }
        if self.text()[range.clone()] == *value {
            self.move_to(range.end, false);
            return Ok(());
        }
        // The inspector snapshot also carries the complete command and
        // dialog (up to 16 KiB each after escaping) in one 56 KiB budget.
        if self.script && len > LIMIT {
            let escapes = self.text()[..range.start]
                .bytes()
                .chain(value.bytes())
                .chain(self.text()[range.end..].bytes())
                .filter(|c| matches!(c, b'"' | b'\\' | b'\n' | b'\r' | b'\t'))
                .count();
            if len + escapes > 20 * 1024 {
                return Err("Escaped script exceeds 20 KiB. Nothing was truncated.");
            }
        }
        if self.undo.len() == UNDO {
            self.undo.pop_front();
        }
        self.undo.push_back(self.state.clone());
        self.redo.clear();
        self.revision += 1;
        let end = range.start + value.len();
        self.state.text.replace_range(range, value);
        self.move_to(end, false);
        Ok(())
    }
    pub fn newline(&mut self) -> Result<(), &'static str> {
        let before = &self.text()[..self.range().start];
        let line = before.rsplit('\n').next().unwrap();
        let mut insert = String::from("\n");
        insert.extend(line.chars().take_while(|c| matches!(c, ' ' | '\t')));
        if line.trim_end().ends_with(['{', '[', '(']) {
            insert.push_str("    ");
        }
        self.replace(&insert)
    }
    pub fn erase(&mut self, right: bool, word: bool) {
        if self.range().is_empty() {
            self.horizontal(right, word, true);
        }
        self.replace("").expect("removal never grows a document");
    }
    pub fn undo(&mut self, redo: bool) {
        if redo {
            let Some(next) = self.redo.pop() else {
                return;
            };
            self.undo
                .push_back(std::mem::replace(&mut self.state, next));
        } else {
            let Some(last) = self.undo.pop_back() else {
                return;
            };
            self.redo.push(std::mem::replace(&mut self.state, last));
        }
        self.desired_column = None;
        self.revision += 1;
    }
    pub fn find(&mut self, query: &str) -> bool {
        if query.is_empty() {
            return false;
        }
        let text = self.text();
        let from = self.range().end;
        let Some(start) = text[from..]
            .find(query)
            .map(|i| from + i)
            .or_else(|| text.find(query))
        else {
            return false;
        };
        self.move_to(start, false);
        self.move_to(start + query.len(), true);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_keeps_reversed_utf8_offsets_and_scalar_positions() {
        let mut doc = Document::default();
        doc.replace("λ\n🦉Щит").unwrap();
        doc.move_to("λ\n🦉".len(), true);
        let state = doc.snapshot();
        assert_eq!(state["selection"]["anchor"], doc.text().len());
        assert_eq!(state["selection"]["start"], "λ\n🦉".len());
        assert_eq!(state["selection"]["end"], doc.text().len());
        assert_eq!(state["line"], 1);
        assert_eq!(state["column"], 1);
    }
    #[test]
    fn vertical_cursor_keeps_desired_column_and_selection_across_short_lines() {
        let mut doc = Document::default();
        doc.load("Łю🦉\n\nΩabc".into());
        doc.edge(true, false, false);
        doc.vertical(true, false);
        assert_eq!(doc.position(), (1, 0));
        doc.vertical(true, true);
        assert_eq!(doc.selected(), "\nΩab");
        doc.replace("λ").unwrap();
        assert_eq!(doc.text(), "Łю🦉\nλc");
        doc.undo(false);
        assert_eq!(doc.selected(), "\nΩab");
        doc.undo(true);
        assert_eq!(doc.text(), "Łю🦉\nλc");
        doc.load("new".into());
        doc.undo(false);
        assert_eq!(doc.text(), "new");
    }

    #[test]
    fn edits_are_atomic_and_word_motions_preserve_scalars() {
        let mut doc = Document::default();
        doc.replace("    fn привет() {").unwrap();
        doc.newline().unwrap();
        assert_eq!(doc.position(), (1, 8));
        doc.erase(false, true);
        assert_eq!(doc.text(), "    fn ");
        doc.select_all();
        let revision = doc.revision();
        assert!(doc.replace(&"🙂".repeat(LIMIT)).is_err());
        assert_eq!(doc.revision(), revision);
        assert_eq!(doc.selected(), "    fn ");
        assert!(doc.find("fn"));
        assert_eq!(doc.selected(), "fn");
        doc.horizontal(true, false, false);
        doc.erase(true, false);
        assert_eq!(doc.text(), "    fn");
    }
}
