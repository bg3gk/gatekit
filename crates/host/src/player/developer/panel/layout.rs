//! The GPUI frame, read-only inspector view and pointer targets are all
//! derived from the same clipped rows. Nothing outside the viewport is published.
use super::{
    document::offset,
    editor::{Action, Editor, Prompt, Tab},
};
use gatekit_overlay::Frame;
use gatekit_sdk::inapi::OPERATIONS;

const BG: u32 = 0x10151e;
const BAR: u32 = 0x1a2230;
const CODE: u32 = 0x131b27;
const BUTTON: u32 = 0x273346;
const ACCENT: u32 = 0x79e4c2;
const TEXT: u32 = 0xe4ebf6;
const DIM: u32 = 0x95a8c4;
const RED: u32 = 0xff9d92;
const GOLD: u32 = 0xffcc84;
const BLUE: u32 = 0x9ec7ff;
const SEL: u32 = 0x294e72;

#[derive(Default)]
pub(super) struct View {
    pub status: String,
    pub input: String,
    pub output: String,
    pub preview: String,
    pub controls: String,
    pub hints: String,
}

struct Hit {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    action: Action,
    text: Option<(i32, String)>,
}

#[derive(Default)]
pub(super) struct Targets(Vec<Hit>);
impl Targets {
    pub fn hit(&self, [x, y]: [i32; 2]) -> Option<Action> {
        self.0.iter().rev().find_map(|h| {
            if !(h.x..h.x + h.w).contains(&x) || !(h.y..h.y + h.h).contains(&y) {
                return None;
            }
            match (h.action, &h.text) {
                (Action::Caret(start), Some((cell, text))) => Some(Action::Caret(
                    start + offset(text, ((x - h.x + cell / 2) / cell) as usize),
                )),
                _ => Some(h.action),
            }
        })
    }
}

struct Page {
    frame: Frame,
    view: View,
    targets: Targets,
    width: i32,
    height: i32,
    cell: i32,
    line: i32,
    size: f32,
}

fn clip(text: &str, columns: usize) -> &str {
    &text[..offset(text, columns)]
}

fn append(row: &mut String, text: &str) {
    if !row.is_empty() {
        row.push('\n');
    }
    row.push_str(text);
}

impl Page {
    fn new(width: u32, height: u32) -> Self {
        let cell = if width < 700 || height < 410 { 7 } else { 9 };
        let size = cell as f32 / 0.6;
        Self {
            frame: Frame::new(width, height, BG),
            view: View::default(),
            targets: Targets::default(),
            width: width as i32,
            height: height as i32,
            cell,
            line: (size * 1.3).ceil() as i32 + 2,
            size,
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        if w > 0 && h > 0 {
            self.frame.rect(x, y, w as u32, h as u32, rgb);
        }
    }
    fn columns(&self, x: i32) -> usize {
        ((self.width - x - 12) / self.cell).max(1) as usize
    }
    fn text(&mut self, x: i32, y: i32, color: u32, text: &str) {
        self.frame
            .text(x, y, self.size, color, clip(text, self.columns(x)));
    }
    fn button_width(&self, label: &str) -> i32 {
        label.chars().count() as i32 * self.cell + 16
    }
    fn button(&mut self, x: i32, y: i32, label: &str, action: Action, active: bool) -> i32 {
        let w = self.button_width(label);
        if x + w > self.width - 8 {
            return x;
        }
        self.rect(x, y, w, self.line + 4, if active { ACCENT } else { BUTTON });
        self.text(x + 8, y + 2, if active { BG } else { TEXT }, label);
        self.targets.0.push(Hit {
            x,
            y,
            w,
            h: self.line + 4,
            action,
            text: None,
        });
        let labels = if matches!(action, Action::Complete(_) | Action::Help(_)) {
            &mut self.view.hints
        } else {
            &mut self.view.controls
        };
        if !labels.is_empty() {
            labels.push(' ');
        }
        labels.push_str(label);
        x + w + 5
    }
    fn bar(&mut self, e: &Editor) -> i32 {
        self.rect(0, 0, self.width, self.line + 20, BAR);
        self.rect(0, 0, 3, self.line + 20, ACCENT);
        let mut x = 12;
        if self.width > 700 {
            self.text(x, 10, ACCENT, "GATEKIT");
            x += self.cell * 9;
        }
        if let Some(dialog) = &e.dialog {
            for (action, label) in [
                (
                    Action::Confirm,
                    match dialog.kind {
                        Prompt::Discard => "Discard",
                        Prompt::Save => "Save",
                        Prompt::Open => "Open",
                        Prompt::Find => "Find",
                    },
                ),
                (Action::Cancel, "Cancel"),
            ] {
                x = self.button(x, 8, label, action, action == Action::Confirm);
            }
        } else {
            let selected = !e.document().range().is_empty();
            let (run, preview) = if selected {
                (
                    (Action::RunSelection, "Run selection"),
                    (Action::PreviewSelection, "Preview selection"),
                )
            } else {
                ((Action::Run, "Run"), (Action::Preview, "Preview"))
            };
            for (action, label, on) in [
                (Action::Tab(Tab::Console), "Console", e.tab == Tab::Console),
                (Action::Tab(Tab::Script), "Rust", e.tab == Tab::Script),
                (run.0, run.1, false),
                (preview.0, preview.1, e.preview.is_some()),
                (Action::Open, "Scripts", false),
                (Action::New, "New", false),
                (Action::Save, "Save", false),
                (Action::RunFile, "Run saved", false),
                (Action::Find, "Find", false),
                (Action::Inspect, "Inspect", e.explorer.active),
                (Action::Clear, "Clear", false),
            ] {
                x = self.button(x, 8, label, action, on);
            }
            if e.next_page.is_some() {
                x = self.button(x, 8, "Next", Action::NextPage, true);
            }
        }
        let status = match e.running() {
            None => "Ready".to_owned(),
            Some(op) => format!("{op} …"),
        };
        if self.width - x > status.len() as i32 * self.cell + 12 {
            self.text(
                x + 4,
                10,
                if e.running().is_some() { GOLD } else { DIM },
                &status,
            );
        }
        self.line + 24
    }

    fn source(&mut self, e: &Editor, y: i32, lines: i32) -> i32 {
        let doc = e.active();
        let (line, col) = doc.position();
        let first = (line + 1).saturating_sub(lines as usize);
        let label = if let Some(d) = &e.dialog {
            match d.kind {
                Prompt::Open => {
                    "Open a local script  /  Type to filter or enter a relative .rs path".to_owned()
                }
                Prompt::Save => "Save as  /  checks/draw.rs".to_owned(),
                Prompt::Find => "Find in draft  /  Enter moves to match".to_owned(),
                Prompt::Discard => {
                    "Discard your unsaved Rust script?  Enter discards · Esc keeps editing"
                        .to_owned()
                }
            }
        } else if e.tab == Tab::Script {
            let file = e.file.as_ref().map_or_else(
                || "Untitled.rs".to_owned(),
                |f| format!("{}  ·  {}", f.name, &f.revision[..12]),
            );
            let state = if e.linked() {
                "Reference only · file exceeds editor limit"
            } else if e.dirty() {
                "Modified"
            } else {
                "Rust"
            };
            let tip = if doc.text().is_empty() && !e.linked() {
                "    :task · :provider · :transform"
            } else {
                ""
            };
            format!("{file}   {state}    Ln {}  Col {}{tip}", line + 1, col + 1)
        } else if let Some((name, _)) = doc.text().trim_start().split_once(char::is_whitespace)
            && let Some(op) = OPERATIONS.iter().find(|op| op.name == name)
        {
            // A pasted command can skip completion entirely. Keep the operation
            // summary visible while the user checks or edits its arguments.
            op.summary.to_owned()
        } else {
            "Console   ·   Inspector commands or rust <expression>".to_owned()
        };
        let label = clip(&label, self.columns(14));
        self.text(
            14,
            y,
            if e.linked() && e.tab == Tab::Script {
                GOLD
            } else {
                DIM
            },
            label,
        );
        self.view.status = label.to_owned();
        let top = y + self.line + 4;
        self.rect(0, top, self.width, lines * self.line + 8, CODE);
        let x = self.cell * 6 + 10;
        let columns = self.columns(x);
        let skip = (col + 2).saturating_sub(columns);
        let selection = doc.range();
        let mut at = 0;
        for (i, raw) in doc
            .text()
            .split('\n')
            .enumerate()
            .take(first + lines as usize)
        {
            let start = at;
            at += raw.len() + 1;
            if i < first {
                continue;
            }
            let top = top + 4 + (i - first) as i32 * self.line;
            let label = if e.dialog.is_some() || (e.tab == Tab::Console && i == 0) {
                "    >".into()
            } else {
                format!("{:>5}", i + 1)
            };
            if line == i {
                self.rect(0, top - 1, self.width, self.line, 0x1b2839);
            }
            self.text(4, top, if i == line { ACCENT } else { DIM }, &label);
            let before = offset(raw, skip);
            let visible = clip(&raw[before..], columns);
            let pos = start + before;
            let cell = self.cell;
            let idx = |byte: usize| {
                let index = (byte.saturating_sub(pos)).min(visible.len());
                visible[..index].chars().count() as i32 * cell
            };
            let from = idx(selection.start);
            let to = idx(selection.end);
            self.rect(x + from, top - 1, to - from, self.line, SEL);
            let rendered = visible.replace('\t', "→").replace('\r', " ");
            if e.tab == Tab::Script && e.dialog.is_none() {
                self.rust(x, top, &rendered);
            } else {
                self.text(x, top, TEXT, &rendered);
            }
            if line == i {
                self.rect(x + idx(doc.caret()), top, 2, self.line - 2, ACCENT);
            }
            append(&mut self.view.input, &rendered);
            self.targets.0.push(Hit {
                x,
                y: top,
                w: self.width - x,
                h: self.line,
                action: Action::Caret(pos),
                text: Some((self.cell, visible.into())),
            });
        }
        top + lines * self.line + 10
    }

    fn rust(&mut self, mut x: i32, y: i32, mut code: &str) {
        while !code.is_empty() {
            let first = code.chars().next().unwrap();
            let (count, color) = if code.starts_with("//") {
                (code.len(), 0x8aad97)
            } else if first == '"' {
                let mut escape = false;
                let mut end = code.len();
                for (index, ch) in code.char_indices().skip(1) {
                    if !escape && ch == '"' {
                        end = index + 1;
                        break;
                    }
                    escape = !escape && ch == '\\';
                }
                (end, GOLD)
            } else if first.is_alphanumeric() || first == '_' {
                let end = code
                    .find(|c: char| !c.is_alphanumeric() && c != '_')
                    .unwrap_or(code.len());
                let color = match &code[..end] {
                    "let" | "mut" | "fn" | "impl" | "for" | "in" | "if" | "else" | "match"
                    | "struct" | "return" | "use" | "pub" | "true" | "false" => 0xc6acff,
                    _ if first.is_numeric() => GOLD,
                    _ if first.is_uppercase() => BLUE,
                    _ if code[end..].starts_with('(') => ACCENT,
                    _ => TEXT,
                };
                (end, color)
            } else {
                let count = code
                    .char_indices()
                    .skip(1)
                    .find(|(_, c)| c.is_alphanumeric() || matches!(c, '_' | '"' | '/'))
                    .map_or(code.len(), |(i, _)| i);
                (count, DIM)
            };
            if !code[..count].trim().is_empty() {
                self.text(x, y, color, &code[..count]);
            }
            x += code[..count].chars().count() as i32 * self.cell;
            code = &code[count..];
        }
    }

    fn feedback(&mut self, e: &mut Editor, mut y: i32) {
        let bottom = self.height - self.line - 12;
        if y + self.line > bottom {
            return;
        }
        if let Some(label) = &e.label
            && y + 3 * self.line <= bottom
        {
            let label = clip(label, self.columns(19));
            self.rect(0, y, self.width, self.line, CODE);
            self.rect(9, y, 2, self.line, GOLD);
            self.text(19, y, GOLD, label);
            append(&mut self.view.preview, label);
            y += self.line;
        }
        if e.explorer.active {
            let heading = e.explorer.heading();
            let title = clip(&heading, self.columns(14));
            self.text(14, y, ACCENT, title);
            append(&mut self.view.preview, title);
            y += self.line;
            let count = ((bottom - y) / self.line).max(0) as usize;
            for (row, entry, selected) in e.explorer.entries(count) {
                if selected {
                    self.rect(0, y, self.width, self.line, SEL);
                }
                let label = clip(&entry, self.columns(14));
                self.text(14, y, if selected { TEXT } else { BLUE }, label);
                append(&mut self.view.preview, label);
                self.targets.0.push(Hit {
                    x: 0,
                    y,
                    w: self.width,
                    h: self.line,
                    action: Action::Entry(row),
                    text: None,
                });
                y += self.line;
            }
            return;
        }
        if let Some(dialog) = &e.dialog
            && dialog.kind == Prompt::Open
        {
            let names = e.matching_files();
            let count = ((bottom - y) / self.line - 2).clamp(0, 8) as usize;
            let first = (dialog.selected + 1).saturating_sub(count);
            for (row, &i) in names.iter().enumerate().skip(first).take(count) {
                if row == dialog.selected {
                    self.rect(0, y, self.width, self.line, SEL);
                }
                let label = clip(&e.files[i], self.columns(15));
                self.text(15, y, TEXT, label);
                append(&mut self.view.preview, label);
                self.targets.0.push(Hit {
                    x: 0,
                    y,
                    w: self.width,
                    h: self.line,
                    action: Action::File(i),
                    text: None,
                });
                y += self.line;
            }
        } else if e.dialog.is_none()
            && let Some(result) = &e.preview
        {
            let title = if result.error {
                "Preview  /  Error"
            } else {
                "Preview  /  Temporary result"
            };
            self.text(14, y, if result.error { RED } else { ACCENT }, title);
            y += self.line;
            let count = ((bottom - y) / self.line - 2).max(1) as usize;
            let cols = self.columns(19);
            let lines: Vec<_> = wrap(&result.text, cols).collect();
            e.preview_offset = e.preview_offset.min(lines.len().saturating_sub(count));
            if lines.len() > count {
                let detail = format!(
                    "Shift+PgUp/PgDn   {} / {}",
                    e.preview_offset + 1,
                    lines.len()
                );
                self.text(14 + self.cell * 34, y - self.line, DIM, &detail);
            }
            let mut rows = lines.into_iter().skip(e.preview_offset);
            for row in 0..count {
                let Some(line) = rows.next() else {
                    break;
                };
                let mut label = line.to_owned();
                if row + 1 == count && rows.next().is_some() {
                    label = format!("{}…", clip(&label, cols.saturating_sub(1)));
                }
                self.rect(0, y, self.width, self.line, CODE);
                self.rect(9, y, 2, self.line, if result.error { RED } else { ACCENT });
                self.text(19, y, if result.error { RED } else { TEXT }, &label);
                append(&mut self.view.preview, &label);
                y += self.line;
            }
        }
        let heading = if e.scroll > 0 {
            format!("Output   ↑ {} lines", e.scroll)
        } else {
            "Output".into()
        };
        if y + self.line * 2 <= bottom {
            self.text(14, y, DIM, &heading);
            y += self.line;
        }
        let available = ((bottom - y) / self.line).max(0) as usize;
        let columns = self.columns(14);
        let mut rows: Vec<_> = e
            .output
            .iter()
            .rev()
            .flat_map(|entry| {
                entry.text.rsplit('\n').flat_map(move |line| {
                    wrap(line, columns)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .map(move |s| (s, entry.error))
                })
            })
            .take(available.saturating_add(e.scroll))
            .collect();
        e.scroll = e.scroll.min(rows.len().saturating_sub(available));
        rows.reverse();
        for (line, error) in rows.into_iter().take(available) {
            self.text(
                14,
                y,
                if error {
                    RED
                } else if line.starts_with("> ") {
                    BLUE
                } else {
                    TEXT
                },
                line,
            );
            append(&mut self.view.output, line);
            y += self.line;
        }
    }

    fn help(&mut self, e: &Editor) {
        let y = self.height - self.line - 7;
        self.rect(0, y, self.width, self.line + 7, BAR);
        let mut suggestions = e.suggestions();
        if !suggestions.is_empty() {
            self.text(12, y + 3, BLUE, "Tab");
            self.view.hints.push_str("Tab");
            let mut x = 12 + self.cell * 5;
            // An exact command can also be a prefix (snapshot / snapshots).
            let command = match suggestions.as_slice() {
                [only] => *only,
                _ => e.completion_word().0,
            };
            // Show the direct children of a command prefix before deeper
            // variants so one source cannot hide every other source.
            if command.ends_with('.') {
                suggestions.sort_by_key(|name| name.matches('.').count());
            }
            // An exact command can have many subcommands. Keep its summary
            // and Help accessible even when suggestions fill the bar.
            let operation = e.operation(command);
            for (index, name) in suggestions.into_iter().enumerate() {
                if index > 0
                    && let Some(op) = operation
                    && self.columns(x + self.button_width(name) + self.button_width("Help") + 10)
                        < op.summary.chars().count()
                {
                    break;
                }
                let next = self.button(x, y + 1, name, Action::Complete(name), false);
                if next == x {
                    break;
                }
                x = next;
            }
            if x < self.width - 12
                && let Some(op) = operation
            {
                // Never clip a summary just to add the Help button.
                let after_help = x + self.button_width("Help") + 5;
                if self.columns(after_help) >= op.summary.chars().count() {
                    x = self.button(x, y + 1, "Help", Action::Help(op.name), false);
                }
                let summary = clip(op.summary, self.columns(x));
                self.text(x, y + 3, TEXT, summary);
                self.view.hints.push(' ');
                self.view.hints.push_str(summary);
            }
            return;
        }
        let hints = if e.explorer.active {
            "↑ ↓ select    Enter expand    ← parent    Ctrl+C copy value    Esc return"
        } else if e.dialog.is_some() {
            "Enter confirm    Esc cancel    ↑ ↓ choose script"
        } else if !e.document().range().is_empty() {
            "Rust selection    Ctrl+Shift+P preview    Ctrl+Shift+R run    Ctrl+C copy"
        } else if e.next_page.is_some() {
            "Ctrl+J next page    Ctrl+I inspect    PgUp/PgDn output"
        } else if e.tab == Tab::Script {
            "Ctrl+Enter run   Ctrl+P preview   Ctrl+S save   Ctrl+Shift+Enter run saved   Ctrl+Tab console"
        } else {
            "Enter run    Ctrl+N script    Ctrl+O open    ↑ ↓ history    PgUp/PgDn output    Esc close"
        };
        self.text(12, y + 3, BLUE, hints);
        self.view.hints = clip(hints, self.columns(12)).to_owned();
    }
}

fn wrap(text: &str, columns: usize) -> impl Iterator<Item = &str> {
    text.split('\n').flat_map(move |line| {
        let mut rest = Some(line);
        std::iter::from_fn(move || {
            let text = rest.take()?;
            let row = clip(text, columns);
            if row.len() != text.len() {
                rest = Some(&text[row.len()..]);
            }
            Some(row)
        })
    })
}

pub(super) fn render(editor: &mut Editor, width: u32, height: u32) -> (Frame, View, Targets) {
    let mut page = Page::new(width, height);
    let y = page.bar(editor);
    let rows = ((height as i32 - y - 24) / page.line - 4).max(1);
    let lines = if editor.dialog.is_some() || editor.explorer.active {
        1
    } else if editor.tab == Tab::Script {
        (rows * 3 / 5).max(1)
    } else {
        (editor.document().text().lines().count() as i32 + 1).clamp(1, (rows / 2).max(1))
    };
    let y = page.source(editor, y, lines);
    page.feedback(editor, y);
    page.help(editor);
    (page.frame, page.view, page.targets)
}

pub(super) fn caption(width: u32, height: u32, text: &str) -> Frame {
    let mut page = Page::new(width, height);
    let mut y = 9;
    for (i, line) in wrap(text, page.columns(14)).enumerate() {
        if y + page.line > page.height {
            break;
        }
        page.text(
            14,
            y,
            if i == 0 { ACCENT } else { TEXT },
            line.trim_end_matches('\r'),
        );
        y += page.line;
    }
    page.frame
}

#[cfg(test)]
mod tests {
    use super::*;
    fn local(_: String) -> bool {
        panic!("unexpected execution")
    }

    #[test]
    fn inapi_completion_uses_sdk_summary_and_replaces_the_whole_dotted_command() {
        for op in OPERATIONS {
            let mut e = Editor::default();
            let prefix = &op.name[..op.name.len() - 3];
            let args = &op.console_example[op.name.len()..];
            e.insert(&format!("{prefix}.typo{args}"));
            e.action(Action::Caret(prefix.len()), local);
            let (_, view, _) = render(&mut e, 1600, 900);
            assert!(view.hints.contains(op.name), "{}: {}", op.name, view.hints);
            if e.suggestions().len() == 1 {
                assert_eq!(e.suggestions(), [op.name]);
                assert!(view.hints.contains(op.summary));
                e.key(9, 0, false, false, local);
            } else {
                assert_eq!(
                    e.suggestions(),
                    OPERATIONS
                        .iter()
                        .map(|item| item.name)
                        .filter(|name| name.starts_with(prefix))
                        .collect::<Vec<_>>()
                );
                e.key(9, 0, false, false, local);
                assert!(e.document().text().contains(".typo"));
                e.action(Action::Complete(op.name), local);
                let (_, exact, _) = render(&mut e, 1600, 900);
                assert!(
                    exact.hints.contains(op.summary),
                    "{}: {}",
                    op.name,
                    exact.hints
                );
            }
            assert_eq!(e.document().text(), op.console_example);
            assert_eq!(e.running(), None);
        }
    }

    #[test]
    fn task_hints_use_the_script_operations_in_both_task_headers() {
        for op in OPERATIONS.iter().filter(|op| op.script.is_some()) {
            let method = op.script_method.unwrap();
            for header in [":task", ":replace 19 2"] {
                let mut e = Editor::default();
                e.action(Action::New, local);
                let status = render(&mut e, 960, 720).1.status;
                for header in [":task", ":provider", ":transform"] {
                    assert!(status.contains(header));
                }
                let script = op.script.unwrap().replacen(":task", header, 1);
                let (prefix, _) = script.split_once(&format!(".{method}(")).unwrap();
                let draft = format!("{prefix}.{method}");
                e.insert(&draft);
                let (_, view, targets) = render(&mut e, 1600, 900);
                assert!(view.hints.contains(op.summary), "{}", view.hints);
                let help = targets
                    .0
                    .iter()
                    .find(|h| h.action == Action::Help(op.name))
                    .unwrap();
                e.action(help.action, |source| {
                    assert_eq!(source, format!(r#"inapi.help ["{}"]"#, op.name));
                    true
                });
                assert!(e.running().is_some());
                assert_eq!(e.document().text(), draft);
            }
        }
        for header in [":task", ":replace 19 2"] {
            for (receiver, method, status) in [
                ("game", "open_wait", gatekit_sdk::inapi::OPEN_STATUS),
                ("game.combat()", "wait", gatekit_sdk::inapi::REACTION_STATUS),
                ("game.ui()", "wait", gatekit_sdk::inapi::UI_STATUS),
                ("ui", "wait", gatekit_sdk::inapi::UI_STATUS),
            ] {
                let mut editor = Editor::default();
                editor.action(Action::New, local);
                let prefix = &method[..method.len() - 1];
                editor.insert(&format!("{header}\n{receiver}.{prefix}"));
                assert_eq!(editor.suggestions(), [method]);
                editor.action(Action::Complete(method), local);
                assert_eq!(
                    editor.document().text(),
                    format!("{header}\n{receiver}.{method}")
                );
                assert!(
                    render(&mut editor, 1600, 900)
                        .1
                        .hints
                        .contains(status.summary)
                );
                assert_eq!(editor.running(), None);
            }
        }
        let mut ordinary = Editor::default();
        ordinary.action(Action::New, local);
        ordinary.insert("hero.watch_h");
        assert!(ordinary.suggestions().is_empty());
    }

    #[test]
    fn inapi_completion_help_preserves_the_draft_and_never_submits_an_answer() {
        for op in [
            gatekit_sdk::inapi::REACTION_ACCEPT,
            gatekit_sdk::inapi::REACTION_DECLINE,
            gatekit_sdk::inapi::HEALTH_SUBSCRIBE,
            gatekit_sdk::inapi::HEALTH_NEXT,
            gatekit_sdk::inapi::HEALTH_UNSUBSCRIBE,
            gatekit_sdk::inapi::SPATIAL_SUBSCRIBE,
            gatekit_sdk::inapi::SPATIAL_NEXT,
            gatekit_sdk::inapi::SPATIAL_UNSUBSCRIBE,
        ] {
            let mut editor = Editor::default();
            editor.insert(op.console_example);
            editor.action(Action::Caret(op.name.len()), local);
            let (_, view, targets) = render(&mut editor, 1600, 900);
            assert!(view.hints.contains("Help"));
            let button = targets
                .0
                .iter()
                .find(|hit| hit.action == Action::Help(op.name))
                .unwrap();
            editor.action(targets.hit([button.x, button.y]).unwrap(), |source| {
                assert_eq!(source, format!(r#"inapi.help ["{}"]"#, op.name));
                true
            });
            assert!(editor.running().is_some());
            assert_eq!(editor.document().text(), op.console_example);
            editor.reply("{}");
            assert_eq!(editor.document().text(), op.console_example);
            editor.action(Action::Caret(0), local);
            editor.action(button.action, local);
            assert_eq!(editor.running(), None);
        }
    }

    #[test]
    fn inapi_pasted_actions_keep_fair_visible_before_execution() {
        for op in OPERATIONS.iter().filter(|op| op.kind == "Fair") {
            let mut e = Editor::default();
            e.insert(&format!("  {}", op.console_example));
            assert!(e.suggestions().is_empty());
            for (width, height) in [(364, 220), (1600, 900)] {
                let (_, view, _) = render(&mut e, width, height);
                assert!(view.status.starts_with("Fair"));
                assert!(op.summary.starts_with(&view.status));
                assert_eq!(e.running(), None);
            }
        }
    }

    #[test]
    fn suggestions_replace_one_token_without_running_or_overwriting_a_new_draft() {
        let mut e = Editor::default();
        e.insert("selct [123]");
        e.action(Action::Caret(3), local);
        let (_, view, targets) = render(&mut e, 960, 720);
        assert!(view.hints.contains("selectUnique"));
        let hit = targets
            .0
            .iter()
            .find(|h| h.action == Action::Complete("selectUnique"))
            .unwrap();
        let choose = targets.hit([hit.x, hit.y]).unwrap();
        e.action(choose, local);
        assert_eq!(e.document().text(), "selectUnique [123]");
        e.action(Action::New, local);
        e.insert("let имя = x.as_u()");
        e.action(Action::Caret("let имя = x.as_u".len()), local);
        e.action(choose, local);
        assert_eq!(e.document().text(), "let имя = x.as_u()");
        e.action(Action::Complete("as_u64"), local);
        assert_eq!(e.document().text(), "let имя = x.as_u64()");
    }

    #[test]
    #[cfg(feature = "visual-tests")]
    fn completion_buttons_match_rendered_pixels_and_stop_at_the_right_edge() {
        let mut e = Editor::default();
        e.insert("s");
        let (frame, view, targets) = render(&mut e, 364, 220);
        let image = frame.rasterize().unwrap();
        let mut shown = Vec::new();
        for hit in &targets.0 {
            let Action::Complete(name) = hit.action else {
                continue;
            };
            shown.push(name);
            assert!(hit.x + hit.w <= 364 && hit.y + hit.h <= 220);
            let rgb =
                |x: i32, y: i32| u32::from_be_bytes(image.get_pixel(x as u32, y as u32).0) >> 8;
            assert_eq!(rgb(hit.x, hit.y), BUTTON);
            assert!(
                (hit.x..hit.x + hit.w)
                    .any(|x| (hit.y..hit.y + hit.h).any(|y| rgb(x, y) >> 16 > 128))
            );
            assert_eq!(targets.hit([hit.x + hit.w - 1, hit.y]), Some(hit.action));
        }
        assert!(!shown.is_empty() && shown.len() < e.suggestions().len());
        assert_eq!(view.hints, format!("Tab {}", shown.join(" ")));
    }

    #[test]
    fn selection_buttons_only_submit_the_highlighted_rust() {
        let mut e = Editor::default();
        e.action(Action::New, local);
        e.insert("let x = 0;\n42");
        e.key(0x4000_004a, super::super::SHIFT, false, false, local);
        assert_eq!(e.document().selected(), "42");
        let (_, view, targets) = render(&mut e, 1120, 720);
        assert!(view.controls.contains("Preview selection"));
        assert!(view.hints.contains("Ctrl+Shift+R"));
        for (target, expected) in [
            (Action::PreviewSelection, "preview 42"),
            (Action::RunSelection, "rust 42"),
        ] {
            let hit = targets.0.iter().find(|h| h.action == target).unwrap();
            let action = targets.hit([hit.x, hit.y]).unwrap();
            let mut request = None;
            e.action(action, |s| {
                request = Some(s);
                true
            });
            assert_eq!(request.as_deref(), Some(expected));
            let op = expected.split_once(' ').unwrap().0;
            e.reply(&serde_json::json!({"op":op,"value":42}).to_string());
            assert_eq!(e.document().selected(), "42");
        }
    }

    #[test]
    fn toolbar_and_visible_rows_share_pointer_targets() {
        let mut e = Editor::default();
        e.action(Action::New, local);
        e.insert("fn test() {\n    \"Ю🦉\"\n}");
        let (_, view, targets) = render(&mut e, 1120, 720);
        assert!(view.input.contains("Ю🦉"));
        assert!(view.controls.contains("Run saved"));
        let preview = targets
            .0
            .iter()
            .find(|h| h.action == Action::Preview)
            .unwrap();
        assert_eq!(targets.hit([preview.x, preview.y]), Some(Action::Preview));
        let line = targets
            .0
            .iter()
            .find(|h| matches!(h.text.as_ref(),Some((_,s)) if s.contains("Ю🦉")))
            .unwrap();
        let (cell, _) = line.text.as_ref().unwrap();
        let hit = targets.hit([line.x + 6 * cell, line.y]).unwrap();
        e.action(hit, local);
        assert_eq!(e.document().position(), (1, 6));
        e.insert("Λ");
        assert!(e.document().text().contains("ЮΛ🦉"));
        assert!(targets.hit([-1, -1]).is_none());
    }

    #[test]
    fn compact_view_keeps_the_cursor_visible_and_omits_offscreen_source() {
        let mut e = Editor::default();
        e.action(Action::New, local);
        e.insert("private\n");
        e.insert(&"line\n".repeat(100));
        e.insert(&"🦉".repeat(90));
        let (_, view, _) = render(&mut e, 364, 184);
        assert!(!view.input.contains("private"));
        assert!(view.input.ends_with("🦉"));
        let (_, view, _) = render(&mut e, 1120, 720);
        assert!(!view.input.contains("private"));
        e.action(Action::Find, local);
        e.text("search");
        let (_, view, _) = render(&mut e, 1120, 720);
        assert_eq!(view.input, "search");
    }

    #[test]
    fn long_previews_can_be_paged_without_masking_delivery_gaps() {
        let mut e = Editor::default();
        e.text("rust obs");
        e.action(Action::Preview, |_| true);
        e.reply(&serde_json::json!({"op":"preview","gap":true,"through":17,"lost":2,"value":format!("{}last","first\n".repeat(80))}).to_string());
        let (_, first, _) = render(&mut e, 1120, 720);
        assert!(first.preview.starts_with("first"));
        assert!(first.output.contains("Observation gap"));
        e.preview_offset = usize::MAX;
        let (_, last, _) = render(&mut e, 1120, 720);
        assert!(last.preview.ends_with("last"));
    }

    #[test]
    fn preview_and_result_navigation_share_no_unpublished_drafts() {
        let mut e = Editor::default();
        e.text("rust obs");
        e.action(Action::Preview, |s| s == "preview obs");
        e.reply(r#"{"op":"preview","value":{"actor":{"id":42}}}"#);
        let (_, view, _) = render(&mut e, 1120, 720);
        assert!(view.preview.contains("42"));
        e.action(Action::Inspect, local);
        let (_, view, targets) = render(&mut e, 1120, 720);
        assert!(view.preview.contains("actor"));
        assert!(!view.preview.contains("42"));
        let entry = targets
            .0
            .iter()
            .find(|h| h.action == Action::Entry(0))
            .unwrap();
        e.action(targets.hit([entry.x, entry.y]).unwrap(), local);
        let (_, view, _) = render(&mut e, 1120, 720);
        assert!(view.preview.contains("42"));
        assert!(!e.escape());
        assert_eq!(e.document().text(), "rust obs");
    }
}
