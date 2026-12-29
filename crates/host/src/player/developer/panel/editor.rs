//! Keyboard and pointer actions share a model. Only an explicit command
//! can send work to Tools. Typing and completion never execute input.
use super::{
    CTRL, RETURN, SHIFT,
    document::{Document, LIMIT},
    explorer::Explorer,
    printable,
};
use gatekit_sdk::inapi::{
    INSPECT, OPEN_STATUS, OPERATIONS, Operation, REACTION_KEY, REACTION_STATUS, SUMMARY, UI_STATUS,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

const BACKSPACE: u32 = 8;
const TAB: u32 = 9;
const DELETE: u32 = 127;
const HOME: u32 = 0x4000_004a;
const PAGE_UP: u32 = 0x4000_004b;
const END: u32 = 0x4000_004d;
const PAGE_DOWN: u32 = 0x4000_004e;
const RIGHT: u32 = 0x4000_004f;
const LEFT: u32 = 0x4000_0050;
const DOWN: u32 = 0x4000_0051;
const UP: u32 = 0x4000_0052;
const ALT: u16 = 0x0300;
const GUI: u16 = 0x0c00;
const HISTORY: usize = 32;
// Leave space for the panel and transport envelopes in the 64 KiB channel.
const SNAPSHOT_BYTES: usize = 56 << 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Console,
    Script,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Tab(Tab),
    Run,
    Preview,
    RunSelection,
    PreviewSelection,
    New,
    Open,
    Save,
    SaveAs,
    RunFile,
    Find,
    File(usize),
    Caret(usize),
    Confirm,
    Cancel,
    Clear,
    Inspect,
    NextPage,
    Entry(usize),
    Complete(&'static str),
    Help(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Prompt {
    Open,
    Save,
    Find,
    Discard,
}

pub(super) struct Dialog {
    pub kind: Prompt,
    pub query: Document,
    pub selected: usize,
}

pub(super) struct File {
    pub name: String,
    pub revision: String,
    saved: Option<String>,
}

struct Pending {
    operation: &'static str,
    tab: Tab,
    revision: u64,
    name: Option<String>,
    sent: Option<String>,
    selection: Option<std::ops::Range<usize>>,
}

pub(super) struct Output {
    pub text: String,
    pub error: bool,
    truncated: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    pub tab: Tab,
    command: Document,
    script: Document,
    pub file: Option<File>,
    pub dialog: Option<Dialog>,
    pub files: Vec<String>,
    commands: VecDeque<String>,
    browsing: Option<(usize, String, usize)>,
    pub output: VecDeque<Output>,
    pub scroll: usize,
    pub preview: Option<Output>,
    pub label: Option<std::sync::Arc<str>>,
    selection_preview: bool,
    pub preview_offset: usize,
    pub explorer: Explorer,
    pub next_page: Option<String>,
    pending: Option<Pending>,
}

fn name_valid(name: &str) -> bool {
    name.ends_with(".rs")
        && name.len() <= 255
        && name.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | "..")
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
}

fn source_digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn revision_valid(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

// Charge the encoded contents of a compact JSON string. The enclosing
// quotes, names and truncation flags are already in the initial snapshot.
fn fill_text(target: &mut Value, text: &str, remaining: &mut usize, cap: usize) -> bool {
    let mut budget = cap.min(*remaining);
    let mut bytes = 0;
    for ch in text.chars() {
        let cost = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
            '\x00'..='\x1f' => 6,
            _ => ch.len_utf8(),
        };
        if cost > budget {
            break;
        }
        budget -= cost;
        *remaining -= cost;
        bytes += ch.len_utf8();
    }
    *target = Value::String(text[..bytes].to_owned());
    bytes < text.len()
}

impl Editor {
    /// The documents and selections are complete, including offscreen text.
    /// Keep log order, giving newer entries priority when the channel fills.
    pub fn snapshot(&self) -> Value {
        let tab = match self.tab {
            Tab::Console => "console",
            Tab::Script => "script",
        };
        let names = self.matching_files();
        let dialog = self.dialog.as_ref().map(|d| {
            let kind = match d.kind {
                Prompt::Open => "open",
                Prompt::Save => "save",
                Prompt::Find => "find",
                Prompt::Discard => "discard",
            };
            json!({
                "kind":kind, "query":d.query.snapshot(), "selected":d.selected,
                "selectedFile":names.get(d.selected).map(|&i| &self.files[i]),
                "matchCount":names.len(),"matches":[],
            })
        });
        let output =
            |row: &Output| json!({"text":"", "error":row.error, "truncated":row.truncated});
        let mut value = json!({
            "tab":tab, "input":if dialog.is_some() {"dialog"} else {tab},
            "tabs":{"console":self.command.snapshot(), "script":self.script.snapshot()},
            "editable":self.editable(), "running":self.running(), "suggestions":self.suggestions(),
            "dialog":dialog, "dirty":self.dirty(), "linked":self.linked(),
            "file":self.file.as_ref().map(|f| json!({"name":f.name,"revision":f.revision})),
            "history":[], "historyCount":self.commands.len(),
            "historyIndex":self.browsing.as_ref().map(|b| b.0),
            "log":self.output.iter().map(output).collect::<Vec<_>>(), "scroll":self.scroll,
            "preview":self.preview.as_ref().map(output), "previewOffset":self.preview_offset,
            "selectionPreview":self.selection_preview && self.preview.is_some(),
            "label":null, "nextPage":null, "explorer":self.explorer.snapshot(),
            "truncated":{"label":false,"nextPage":false,"history":false,"matches":false},
        });
        let mut left = SNAPSHOT_BYTES.saturating_sub(serde_json::to_vec(&value).unwrap().len());
        if let Some(command) = &self.next_page
            && fill_text(&mut value["nextPage"], command, &mut left, LIMIT)
        {
            // Never offer a partial continuation as an executable command.
            value["nextPage"] = Value::Null;
            value["truncated"]["nextPage"] = true.into();
        }
        if let Some(label) = self.label.as_deref() {
            value["truncated"]["label"] =
                fill_text(&mut value["label"], label, &mut left, LIMIT).into();
        }
        if let Some(preview) = &self.preview {
            preview.fill(&mut value["preview"], &mut left);
        }
        if self.explorer.active {
            let explorer = &mut value["explorer"];
            let heading = fill_text(
                &mut explorer["heading"],
                &self.explorer.heading(),
                &mut left,
                LIMIT,
            );
            let selected = self
                .explorer
                .selected()
                .is_some_and(|text| fill_text(&mut explorer["selected"], &text, &mut left, LIMIT));
            explorer["truncated"] = (heading || selected).into();
        }
        if !names.is_empty() {
            let matches = value["dialog"]["matches"].as_array_mut().unwrap();
            for &i in &names {
                // Script names cannot contain characters requiring JSON escapes.
                let cost = self.files[i].len() + 3;
                if cost > left {
                    break;
                }
                matches.push(json!(self.files[i]));
                left -= cost;
            }
            value["truncated"]["matches"] = (matches.len() != names.len()).into();
        }
        for (i, row) in self.output.iter().enumerate().rev() {
            row.fill(&mut value["log"][i], &mut left);
        }
        let history = value["history"].as_array_mut().unwrap();
        for command in self.commands.iter().rev() {
            let cost = serde_json::to_vec(command).unwrap().len() + 1;
            if cost > left {
                break;
            }
            history.push(json!(command));
            left -= cost;
        }
        history.reverse();
        value["truncated"]["history"] = (history.len() != self.commands.len()).into();
        value
    }

    #[cfg(test)]
    fn set_draft(&mut self, source: &str) -> Result<(), &'static str> {
        self.apply_edit(Tab::Console, Some(source), None)
    }

    /// Anchor and caret are UTF-8 byte offsets in the resulting document.
    /// Reject invalid offsets before changing a tab, selection or undo history.
    pub fn apply_edit(
        &mut self,
        tab: Tab,
        text: Option<&str>,
        selection: Option<(usize, usize)>,
    ) -> Result<(), &'static str> {
        if self.pending.is_some() {
            return Err("Finish the current request first.");
        }
        if self.dialog.is_some() {
            return Err("Finish or cancel the open dialog first.");
        }
        if tab == Tab::Script && self.linked() && (text.is_some() || selection.is_some()) {
            return Err("Reference only. Open the full source in Tools to edit it.");
        }
        let document = match tab {
            Tab::Console => &mut self.command,
            Tab::Script => self.script.as_script(),
        };
        if let Some((anchor, caret)) = selection {
            let source = text.unwrap_or_else(|| document.text());
            if !source.is_char_boundary(anchor) || !source.is_char_boundary(caret) {
                return Err("Selection must use UTF-8 byte boundaries within the draft.");
            }
        }
        if let Some(source) = text {
            document.replace_range(0..document.text().len(), source)?;
            if tab == Tab::Console {
                self.browsing = None;
            }
        }
        if tab != self.tab || text.is_some() || self.explorer.active {
            self.switch(tab);
        }
        if let Some((anchor, caret)) = selection {
            let target = self.select();
            target.move_to(anchor, false);
            target.move_to(caret, true);
        }
        if self.preview.is_none() {
            self.preview_offset = 0;
        }
        Ok(())
    }

    pub fn document(&self) -> &Document {
        match self.tab {
            Tab::Console => &self.command,
            Tab::Script => &self.script,
        }
    }
    pub fn active(&self) -> &Document {
        self.dialog
            .as_ref()
            .map_or_else(|| self.document(), |d| &d.query)
    }
    fn edit(&mut self) -> &mut Document {
        if self.dialog.is_none() {
            self.clear_preview();
            self.browsing = None;
        } else if let Some(d) = &mut self.dialog {
            d.selected = 0;
        }
        self.select()
    }
    fn select(&mut self) -> &mut Document {
        if self.dialog.is_none() && self.selection_preview {
            self.clear_preview();
        }
        if let Some(d) = &mut self.dialog {
            &mut d.query
        } else {
            match self.tab {
                Tab::Console => &mut self.command,
                Tab::Script => self.script.as_script(),
            }
        }
    }
    pub fn linked(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.saved.is_none())
    }
    pub fn dirty(&self) -> bool {
        !self.linked()
            && self
                .file
                .as_ref()
                .and_then(|f| f.saved.as_deref())
                .unwrap_or_default()
                != self.script.text()
    }
    fn editable(&self) -> bool {
        !self.explorer.active
            && self
                .dialog
                .as_ref()
                .map_or(self.tab != Tab::Script || !self.linked(), |d| {
                    d.kind != Prompt::Discard
                })
    }
    pub fn running(&self) -> Option<&'static str> {
        self.pending.as_ref().map(|p| p.operation)
    }
    pub fn write(&mut self, message: &str) {
        self.push(message, false);
    }
    fn fail(&mut self, message: &str) {
        self.push(message, true);
    }
    fn push(&mut self, message: &str, error: bool) {
        if self.output.len() == HISTORY {
            self.output.pop_front();
        }
        self.output.push_back(Output::new(message, error));
        self.scroll = 0;
    }
    pub fn text(&mut self, value: &str) {
        if !value.is_empty() && !value.chars().any(char::is_control) {
            self.insert(value);
        }
    }
    pub fn insert(&mut self, value: &str) {
        if self.dialog.is_some() && value.chars().any(char::is_control) {
            return;
        }
        if self.editable()
            && let Err(e) = self.edit().replace(value)
        {
            self.fail(e);
        }
    }
    pub fn scroll(&mut self, delta: isize) {
        if self.explorer.active {
            self.explorer.move_by(-delta);
        } else {
            self.scroll = self.scroll.saturating_add_signed(delta);
        }
    }
    fn recall(&mut self, older: bool) {
        if self.commands.is_empty() || (!older && self.browsing.is_none()) {
            return;
        }
        self.clear_preview();
        let (index, draft, cursor) = self.browsing.get_or_insert_with(|| {
            (
                self.commands.len(),
                self.command.text().to_owned(),
                self.command.caret(),
            )
        });
        if older {
            *index = index.saturating_sub(1);
        } else {
            *index += 1;
        }
        if let Some(line) = self.commands.get(*index) {
            self.command.load(line.clone());
            self.command.edge(true, true, false);
        } else {
            self.command.load(std::mem::take(draft));
            self.command.move_to(*cursor, false);
            self.browsing = None;
        }
    }
    pub(super) fn completion_word(&self) -> (&str, bool) {
        let doc = self.document();
        let prefix = &doc.text()[..doc.caret()];
        let first = prefix.trim_start();
        if self.tab == Tab::Console && !first.contains(char::is_whitespace) {
            return (first, true);
        }
        let word = prefix
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        (word, false)
    }
    fn task_draft(&self) -> bool {
        self.tab == Tab::Script
            && matches!(
                self.document().text().split_whitespace().next(),
                Some(":task" | ":replace")
            )
    }
    pub(super) fn operation(&self, word: &str) -> Option<&'static Operation> {
        if self.task_draft() {
            // UI, input and combat share some spellings. Only offer contextual help
            // for those methods when the receiver identifies the API.
            if matches!(word, "key" | "wait" | "status" | "cancel" | "next") {
                let doc = self.document();
                let prefix = &doc.text()[..doc.caret() - self.completion_word().0.len()];
                let receiver = prefix.trim_end().strip_suffix('.')?.trim_end();
                let receiver = receiver
                    .strip_suffix("()")
                    .unwrap_or(receiver)
                    .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()?;
                if receiver == "input" && matches!(word, "status" | "cancel" | "next") {
                    return OPERATIONS
                        .iter()
                        .find(|op| op.owner == "Input" && op.script_method == Some(word));
                }
                if word == "next" {
                    return (receiver == "stream").then_some(&gatekit_sdk::inapi::REACTION_NEXT);
                }
                let (scope, status) = match receiver {
                    "ui" => ("inapi.ui.", &UI_STATUS),
                    "combat" => ("inapi.combat.", &REACTION_STATUS),
                    _ => return None,
                };
                if word == "wait" {
                    return Some(status);
                }
                return OPERATIONS
                    .iter()
                    .find(|op| op.name.starts_with(scope) && op.script_method == Some(word));
            }
            // Guest waits share the ticket contract with their status query.
            match word {
                "open_wait" => Some(&OPEN_STATUS),
                "answer" => Some(&REACTION_KEY),
                _ => OPERATIONS.iter().find(|op| op.script_method == Some(word)),
            }
        } else {
            OPERATIONS.iter().find(|op| op.name == word)
        }
    }
    pub fn suggestions(&self) -> Vec<&'static str> {
        if !self.editable() || self.dialog.is_some() || !self.document().range().is_empty() {
            return vec![];
        }
        let (word, command) = self.completion_word();
        if word.is_empty() {
            return vec![];
        }
        let text = self.document().text().trim_start();
        if command {
            crate::research::inspector::commands(true)
                .chain([
                    "help",
                    "rust",
                    "preview",
                    "scripts",
                    "open",
                    "save",
                    "run-file",
                    "preview-file",
                    "tools",
                ])
                .filter(|name| name.starts_with(word))
                .collect()
        } else if self.tab == Tab::Script
            || text.starts_with("rust ")
            || text.starts_with("preview ")
        {
            let task = self.task_draft();
            let scope: &[&str] = if task {
                &[
                    "game",
                    "party",
                    "world",
                    "ui",
                    "input",
                    "Key",
                    "KeyStatus",
                    "KeyboardPage",
                    "MouseAction",
                    "MouseButton",
                    "MouseStatus",
                    "PadAction",
                    "PadButton",
                    "PadSample",
                    "PadStatus",
                    "UiDispatch",
                    "ActivationKey",
                    "ActivationTicket",
                    "ActivationStatus",
                    "ACTIVATION_CONFIRMED",
                    "containers",
                    "open_wait",
                    "OpenKey",
                    "OpenTicket",
                    "OpenStatus",
                    "combat",
                    "answer",
                    "wait",
                    "current",
                    "definition_name",
                    "action_name",
                    "reaction_cost",
                    "actual_action_name",
                    "ReactionEvent",
                    "ReactionUpdate",
                    "ReactionKey",
                    "ReactionRequest",
                    "ReactionTicket",
                    "ReactionStatus",
                    "ANSWER_ALLOWED",
                    "ACCEPT",
                    "DECLINE",
                    "REACTION_CONFIRMED",
                    "await",
                    "emit",
                    "initial",
                    "HealthEvent",
                ]
            } else {
                &["obs", "generation"]
            };
            let mut words = Vec::new();
            for name in scope
                .iter()
                .copied()
                .chain(
                    OPERATIONS
                        .iter()
                        .filter(move |_| task)
                        .filter_map(|op| op.script_method),
                )
                .chain([
                    "let",
                    "mut",
                    "fn",
                    "struct",
                    "impl",
                    "match",
                    "if",
                    "else",
                    "for",
                    "while",
                    "loop",
                    "return",
                    "String",
                    "Some",
                    "None",
                    "Result",
                    "Ok",
                    "Err",
                    "Vec",
                    "as_str",
                    "as_u64",
                    "as_array",
                    "unwrap_or",
                    "iter",
                    "collect",
                    "to_string",
                    "is_empty",
                    "filter",
                    "map",
                ])
                .filter(|name| name.starts_with(word))
            {
                if !words.contains(&name) {
                    words.push(name);
                }
            }
            words
        } else {
            vec![]
        }
    }
    fn accept_completion(&mut self, name: &'static str) {
        // A pointer event can refer to the previous paint.
        if !self.suggestions().contains(&name) {
            return;
        }
        let doc = self.document();
        let (word, command) = self.completion_word();
        let start = doc.caret() - word.len();
        let end = doc.text()[doc.caret()..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || command && matches!(c, '-' | '.')))
            .map_or(doc.text().len(), |n| doc.caret() + n);
        if let Err(error) = self.edit().replace_range(start..end, name) {
            self.fail(error);
        }
    }
    fn complete(&mut self) {
        if !self.editable() || !self.document().range().is_empty() {
            return;
        }
        let names = self.suggestions();
        match names.as_slice() {
            [] => self.insert("    "),
            [name] => self.accept_completion(name),
            _ => self.write(&names.join("   ")),
        }
    }
    pub fn matching_files(&self) -> Vec<usize> {
        let Some(d) = &self.dialog else {
            return vec![];
        };
        if d.kind != Prompt::Open {
            return vec![];
        }
        let query = d.query.text().to_lowercase();
        self.files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.to_lowercase().contains(&query).then_some(i))
            .collect()
    }

    fn prompt(&mut self, kind: Prompt) {
        let mut query = Document::default();
        if kind == Prompt::Save
            && let Some(file) = &self.file
        {
            query.load(file.name.clone());
            query.select_all();
        }
        self.explorer.active = false;
        self.dialog = Some(Dialog {
            kind,
            query,
            selected: 0,
        });
    }
    /// The detached panel can no longer receive the outcome of accepted work.
    /// Keep drafts for this session, but never replay or assume success.
    pub fn suspend(&mut self) {
        self.dialog = None;
        self.preview = None;
        self.explorer = Explorer::default();
        if let Some(pending) = self.pending.take() {
            self.fail(&format!(
                "{} outcome unknown after detaching the editor. Inspect before retrying.",
                pending.operation
            ));
        }
    }
    pub fn escape(&mut self) -> bool {
        if self.explorer.active {
            self.explorer.active = false;
            return false;
        }
        if self.dialog.take().is_some() {
            return false;
        }
        if self.pending.as_ref().is_some_and(|p| p.operation == "save") {
            self.fail("Wait for the save result before closing.");
            return false;
        }
        if self.dirty() {
            self.prompt(Prompt::Discard);
            return false;
        }
        true
    }
    fn clear_preview(&mut self) {
        self.selection_preview = false;
        if self.preview.take().is_some() {
            self.explorer = Explorer::default();
        }
    }
    fn switch(&mut self, tab: Tab) {
        self.tab = tab;
        self.dialog = None;
        self.explorer.active = false;
        self.clear_preview();
    }

    fn enqueue(
        &mut self,
        operation: &'static str,
        name: Option<String>,
        source: String,
        send: impl FnOnce(String) -> bool,
    ) -> bool {
        if self.pending.is_some() {
            self.fail("Finish the current request first.");
            return false;
        }
        if !send(source) {
            self.fail("Inspector unavailable or queue full");
            return false;
        }
        if operation == "tools"
            || name.as_deref() == Some(INSPECT.name)
            || self
                .next_page
                .as_deref()
                .is_some_and(|c| c.starts_with(INSPECT.name))
        {
            self.next_page = None;
        }
        let tab = if matches!(operation, "save" | "open" | "run-file") {
            Tab::Script
        } else {
            self.tab
        };
        let revision = match tab {
            Tab::Script => self.script.revision(),
            Tab::Console => self.command.revision(),
        };
        self.pending = Some(Pending {
            operation,
            tab,
            revision,
            name,
            sent: (operation == "save").then(|| self.script.text().to_owned()),
            selection: None,
        });
        true
    }

    fn open(&mut self, name: String, send: impl FnOnce(String) -> bool) {
        if self.dirty() {
            self.fail("Save or discard your current script before opening another one.");
        } else if !name_valid(&name) {
            self.fail("Expected a relative script name ending in .rs");
        } else if self.enqueue("open", Some(name.clone()), format!("open {name}"), send) {
            self.dialog = None;
        }
    }

    fn save(&mut self, name: String, send: impl FnOnce(String) -> bool) {
        if self.linked() {
            self.fail("Reference only. Open the full source in Tools to edit it.");
            return;
        }
        if !name_valid(&name) {
            self.fail("Use a relative name such as checks/draw.rs");
            return;
        }
        let expected = self
            .file
            .as_ref()
            .filter(|f| f.name == name)
            .map_or("-", |f| f.revision.as_str());
        let source = format!("save {name} {expected}\n{}", self.script.text());
        if self.enqueue("save", Some(name), source, send) {
            self.dialog = None;
        }
    }

    fn evaluate_file(
        &mut self,
        name: String,
        revision: &str,
        preview: bool,
        send: impl FnOnce(String) -> bool,
    ) {
        if !name_valid(&name) || !revision_valid(revision) {
            self.fail("Provide a script name and SHA256 or open a script.");
            return;
        }
        let op = if preview { "preview-file" } else { "run-file" };
        let request = format!("{op} {name} {revision}");
        if self.enqueue(op, Some(name), request, send) {
            self.clear_preview();
        }
    }

    fn evaluate_selection(&mut self, preview: bool, send: impl FnOnce(String) -> bool) {
        let document = self.document();
        let range = document.range();
        let code = document.selected().trim();
        if code.is_empty() || self.tab == Tab::Script && self.linked() {
            self.fail("Select a Rust expression or block in the editor first.");
            return;
        }
        let op = if preview { "preview" } else { "rust" };
        let request = format!("{op} {code}");
        if self.enqueue(op, None, request, send) {
            self.clear_preview();
            if let Some(pending) = &mut self.pending {
                pending.selection = Some(range);
            }
        }
    }

    fn run(&mut self, preview: bool, send: impl FnOnce(String) -> bool) {
        let text = self.document().text().trim().to_owned();
        if self.tab == Tab::Script
            && let Some(f) = self.file.as_ref().filter(|f| f.saved.is_none())
        {
            if preview {
                self.evaluate_file(f.name.clone(), &f.revision.clone(), true, send);
            } else {
                self.fail("Reference only. Use Run saved to execute this exact revision.");
            }
            return;
        }
        if text.is_empty() {
            return;
        }
        if self.tab == Tab::Console {
            let mut parts = text.split_whitespace();
            if let Some(op @ ("run-file" | "preview-file")) = parts.next() {
                if let (Some(name), Some(hash), None) = (parts.next(), parts.next(), parts.next()) {
                    self.evaluate_file(
                        name.to_owned(),
                        hash,
                        preview || op == "preview-file",
                        send,
                    );
                } else {
                    self.fail("Expected a script name and SHA256.");
                }
                return;
            }
        }
        if preview || self.tab == Tab::Script {
            let op = if preview { "preview" } else { "rust" };
            let code = if self.tab == Tab::Console {
                text.strip_prefix("rust ")
                    .or_else(|| text.strip_prefix("preview "))
                    .unwrap_or(&text)
            } else {
                &text
            };
            self.clear_preview();
            self.enqueue(op, None, format!("{op} {code}"), send);
            return;
        }
        let command = text
            .split_once(char::is_whitespace)
            .map_or(text.as_str(), |(name, _)| name);
        match command {
            "open" => {
                self.open(text["open".len()..].trim().into(), send);
                return;
            }
            "save" => {
                self.save(text["save".len()..].trim().into(), send);
                return;
            }
            "scripts" => {
                self.action(Action::Open, send);
                return;
            }
            "preview" => {
                self.run(true, send);
                return;
            }
            _ => {}
        }
        let op = match command {
            "rust" => "rust",
            "tools" => "tools",
            _ => "inspector",
        };
        let name = (op == "inspector").then(|| command.to_owned());
        if self.enqueue(op, name, text, send) {
            let line = self.command.text().to_owned();
            self.write(&format!("> {line}"));
            if self.commands.back() != Some(&line) {
                if self.commands.len() == HISTORY {
                    self.commands.pop_front();
                }
                self.commands.push_back(line);
            }
            self.browsing = None;
            self.clear_preview();
            self.command.load(String::new());
        }
    }

    pub fn reply(&mut self, text: &str) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if text.len() > 256 * 1024 {
            self.fail("Reply too large. Inspect it in Tools.");
            return;
        }
        let data = serde_json::from_str::<Value>(text);
        if pending.operation == "inspector" {
            match data {
                Ok(v) => {
                    let inspecting = pending.name.as_deref() == Some(INSPECT.name);
                    if (inspecting || pending.name.as_deref() == Some(SUMMARY.name))
                        && let Some(text) = v["text"].as_str()
                    {
                        if inspecting && v["next"].is_object() {
                            self.next_page = Some(format!(
                                "{} {}",
                                INSPECT.name,
                                json!([v["hero"], v["next"]])
                            ));
                        }
                        self.write(text);
                        self.explorer.set(v);
                        return;
                    }
                    let text = pretty(&v);
                    // Retain the full result in the explorer. A long command
                    // catalog still needs a usable index in the transcript.
                    if text.len() > LIMIT
                        && let Some(rows) = v.as_array()
                        && rows.iter().all(|row| {
                            row["details"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("inapi.help "))
                        })
                    {
                        let index: Value = rows.iter().map(|row| row["details"].clone()).collect();
                        self.write(&pretty(&index));
                    } else if text.len() > LIMIT
                        && let Some(rows) = v["tasks"].as_array()
                        && v["evicted"].is_u64()
                    {
                        let index: Vec<_> = rows
                            .iter()
                            .map(|row| {
                                let mut entry = json!({
                                    "id": row["id"], "generation": row["generation"],
                                    "status": row["status"], "polls": row["polls"],
                                    "gaps": row["gaps"], "dropped_bytes": row["dropped_bytes"],
                                });
                                for field in ["provider", "transform"] {
                                    if let Some(owner) = row.get(field) {
                                        entry[field] = owner.clone();
                                    }
                                }
                                entry
                            })
                            .collect();
                        self.write(&pretty(&json!({
                            "tasks": index, "evicted": v["evicted"],
                            "details": "Use Inspect to read operations, output and errors."
                        })));
                    } else {
                        self.write(&text);
                    }
                    self.explorer.set(v);
                }
                Err(_) => self.fail(text),
            }
            return;
        }
        let Ok(data) = data else {
            self.fail(text);
            return;
        };
        if data["op"] != pending.operation {
            self.fail("Unexpected workbench response. The current draft was preserved.");
            return;
        }
        let same = self.tab == pending.tab
            && self.document().revision() == pending.revision
            && pending
                .selection
                .as_ref()
                .is_none_or(|r| *r == self.document().range());
        let preview = matches!(pending.operation, "preview" | "preview-file");
        if data["gap"] == true {
            self.fail(&format!(
                "Observation gap through {}. Dropped events {}.",
                data["through"], data["lost"]
            ));
        }
        if let Some(deliveries) = data["deliveries"].as_array()
            && !deliveries.is_empty()
        {
            self.write(&format!(
                "Handler deliveries  {}",
                pretty(&data["deliveries"])
            ));
        }
        if preview && !same {
            self.write("Preview expired after the draft or selection changed.");
            return;
        }
        let error = !data["error"].is_null();
        let mut value = pretty(&data[if error { "error" } else { "value" }]);
        if pending.selection.is_some() {
            value.insert_str(0, "Rust selection\n");
        }
        if preview {
            self.explorer.set(data["value"].clone());
            self.selection_preview = pending.selection.is_some();
            self.preview_offset = 0;
            self.preview = Some(Output::new(&value, error));
            return;
        }
        if error {
            self.fail(&value);
            return;
        }
        match pending.operation {
            "tools" => {
                let result = &data["value"];
                self.explorer.set(result.clone());
                self.next_page = result["next"]
                    .as_str()
                    .filter(|command| command.starts_with("tools page "))
                    .map(str::to_owned);
                if result["offset"].is_u64()
                    && result["bytes"].is_u64()
                    && let Some(text) = result["text"].as_str()
                {
                    self.write(&format!(
                        "Byte {} of {}\n{text}",
                        result["offset"], result["bytes"]
                    ));
                } else {
                    self.write(&value);
                }
            }
            "scripts" => {
                if !matches!(&self.dialog,Some(d) if d.kind==Prompt::Open) {
                    return;
                }
                let Some(files) = data["files"].as_array() else {
                    self.fail("Missing script list");
                    return;
                };
                self.files = files
                    .iter()
                    .filter_map(|v| v.as_str())
                    .filter(|s| name_valid(s))
                    .map(str::to_owned)
                    .collect();
            }
            "open" | "save" => {
                let name = pending.name.unwrap();
                let revision = data["revision"].as_str().unwrap_or_default();
                if data["name"] != name || !revision_valid(revision) {
                    self.fail("Missing script identity or revision. Draft preserved.");
                    return;
                }
                let saved = if pending.operation == "open" {
                    if pending.revision != self.script.revision() || self.dirty() {
                        self.fail("The script changed while opening. Draft preserved.");
                        return;
                    }
                    let source = match data["source"].as_str() {
                        Some(s) if s.len() <= LIMIT && data["large"] != true => Some(s.to_owned()),
                        Some(_) => None,
                        None if data["large"] == true => None,
                        None => {
                            self.fail("Missing file contents");
                            return;
                        }
                    };
                    if let Some(text) = &source
                        && (!revision.eq_ignore_ascii_case(&source_digest(text))
                            || text
                                .chars()
                                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')))
                    {
                        self.fail("Invalid source or revision. Draft preserved.");
                        return;
                    }
                    self.script.load(source.clone().unwrap_or_default());
                    self.switch(Tab::Script);
                    if source.is_none() {
                        self.write("Reference only. Preview and Run saved use the full file.");
                    }
                    source
                } else {
                    if pending
                        .sent
                        .as_ref()
                        .is_none_or(|text| !revision.eq_ignore_ascii_case(&source_digest(text)))
                    {
                        self.fail("Save returned a different revision. Inspect before retrying.");
                        return;
                    }
                    if pending.revision != self.script.revision() {
                        self.write("Saved an earlier draft. Current edits remain unsaved.");
                    }
                    pending.sent
                };
                self.write(&format!(
                    "{}  {name}  {}",
                    if pending.operation == "save" {
                        "Saved"
                    } else {
                        "Opened"
                    },
                    &revision[..12]
                ));
                self.file = Some(File {
                    name,
                    revision: revision.into(),
                    saved,
                });
            }
            _ => {
                self.explorer.set(data["value"].clone());
                self.write(&value);
            }
        }
    }

    fn confirm(&mut self, send: impl FnOnce(String) -> bool) {
        let Some(dialog) = &self.dialog else {
            return;
        };
        let query = dialog.query.text().to_owned();
        match dialog.kind {
            Prompt::Open => {
                let name = self
                    .matching_files()
                    .get(dialog.selected)
                    .map(|&i| self.files[i].clone())
                    .unwrap_or(query);
                self.open(name, send);
            }
            Prompt::Save => self.save(query, send),
            Prompt::Find => {
                self.dialog = None;
                if !self.select().find(&query) {
                    self.write("Text not found");
                }
            }
            Prompt::Discard => self.new_script(),
        }
    }

    fn new_script(&mut self) {
        self.switch(Tab::Script);
        self.script.load(String::new());
        self.file = None;
    }

    pub fn action(&mut self, action: Action, send: impl FnOnce(String) -> bool) {
        match action {
            Action::NextPage => {
                if let Some(command) = self.next_page.clone() {
                    if command.starts_with(INSPECT.name) {
                        self.enqueue("inspector", Some(INSPECT.name.into()), command, send);
                    } else {
                        self.enqueue("tools", None, command, send);
                    }
                }
            }
            Action::Inspect => {
                self.explorer.toggle();
                if !self.explorer.active && self.explorer.entries(1).is_empty() {
                    self.write("Inspect needs an object or array result.");
                }
            }
            Action::Entry(index) => self.explorer.enter(Some(index)),
            Action::Complete(name) => self.accept_completion(name),
            Action::Help(name) => {
                if self
                    .suggestions()
                    .iter()
                    .any(|word| self.operation(word).is_some_and(|op| op.name == name))
                {
                    self.enqueue("inspector", None, format!(r#"inapi.help ["{name}"]"#), send);
                }
            }
            Action::Tab(tab) => self.switch(tab),
            Action::Confirm => self.confirm(send),
            Action::Cancel => self.dialog = None,
            Action::Caret(byte) => self.select().move_to(byte, false),
            Action::Clear => {
                self.output.clear();
                self.next_page = None;
                self.explorer = Explorer::default();
                self.preview = None;
                self.scroll = 0;
            }
            Action::Find => self.prompt(Prompt::Find),
            Action::File(i) => {
                if let Some(name) = self.files.get(i) {
                    self.open(name.clone(), send);
                }
            }
            Action::Open => {
                if self.dirty() {
                    self.fail("Save your script first or use New to discard it.");
                    return;
                }
                if self.enqueue("scripts", None, "scripts".into(), send) {
                    self.files.clear();
                    self.prompt(Prompt::Open);
                }
            }
            Action::New => {
                if self
                    .pending
                    .as_ref()
                    .is_some_and(|p| matches!(p.operation, "save" | "open"))
                {
                    self.fail("A file request is pending.");
                    return;
                }
                if self.dirty() {
                    self.prompt(Prompt::Discard);
                } else {
                    self.new_script();
                }
            }
            Action::Save | Action::SaveAs => {
                if self.tab == Tab::Console {
                    self.switch(Tab::Script);
                }
                if self.linked() {
                    self.fail("Reference only. No source was loaded.");
                    return;
                }
                if action == Action::Save
                    && let Some(f) = &self.file
                {
                    self.save(f.name.clone(), send);
                } else {
                    self.prompt(Prompt::Save);
                }
            }
            Action::RunFile => {
                let Some(f) = &self.file else {
                    self.fail("Save or open a script first.");
                    return;
                };
                if self.dirty() {
                    self.fail("Save your edits or use Run for the current draft.");
                    return;
                }
                self.evaluate_file(f.name.clone(), &f.revision.clone(), false, send);
            }
            Action::RunSelection | Action::PreviewSelection => {
                self.evaluate_selection(action == Action::PreviewSelection, send)
            }
            Action::Run | Action::Preview => self.run(action == Action::Preview, send),
        }
    }

    pub fn key(
        &mut self,
        key: u32,
        mods: u16,
        repeat: bool,
        native: bool,
        send: impl FnOnce(String) -> bool,
    ) {
        let ctrl = mods & CTRL != 0;
        let shift = mods & SHIFT != 0;
        if repeat && (matches!(key, RETURN | TAB) || ctrl && key < 127) {
            return;
        }
        if self.explorer.active {
            match key {
                UP => self.explorer.move_by(-1),
                DOWN => self.explorer.move_by(1),
                PAGE_UP => self.explorer.move_by(-8),
                PAGE_DOWN => self.explorer.move_by(8),
                LEFT | BACKSPACE => self.explorer.back(),
                RIGHT | RETURN => self.explorer.enter(None),
                105 if ctrl => self.explorer.active = false,
                _ => {}
            }
            return;
        }
        if let Some(d) = &self.dialog {
            if key == RETURN {
                self.confirm(send);
                return;
            }
            if d.kind == Prompt::Discard {
                return;
            }
            if matches!(key, UP | DOWN) {
                let last = self.matching_files().len().saturating_sub(1);
                let delta = if key == UP { -1 } else { 1 };
                self.dialog.as_mut().unwrap().selected =
                    d.selected.saturating_add_signed(delta).min(last);
                return;
            }
        }
        if ctrl && self.dialog.is_none() {
            let action = match key {
                105 => Some(Action::Inspect),
                106 => Some(Action::NextPage),
                110 => Some(Action::New),
                111 => Some(Action::Open),
                115 => Some(if shift { Action::SaveAs } else { Action::Save }),
                112 if shift && mods & (ALT | GUI) == 0 => Some(Action::PreviewSelection),
                114 if shift && mods & (ALT | GUI) == 0 => Some(Action::RunSelection),
                112 => Some(Action::Preview),
                102 => Some(Action::Find),
                108 => Some(Action::Clear),
                TAB => Some(Action::Tab(if self.tab == Tab::Console {
                    Tab::Script
                } else {
                    Tab::Console
                })),
                RETURN => Some(if shift { Action::RunFile } else { Action::Run }),
                _ => None,
            };
            if let Some(action) = action {
                self.action(action, send);
                return;
            }
        }
        match key {
            RETURN if self.tab == Tab::Console && !shift => self.run(false, send),
            RETURN if self.editable() => {
                if let Err(e) = self.edit().newline() {
                    self.fail(e);
                }
            }
            TAB if self.dialog.is_none() => self.complete(),
            BACKSPACE | DELETE if self.editable() => self.edit().erase(key == DELETE, ctrl),
            LEFT | RIGHT => self.select().horizontal(key == RIGHT, ctrl, shift),
            HOME | END => self.select().edge(key == END, ctrl, shift),
            UP | DOWN
                if self.tab == Tab::Console
                    && (ctrl || (!shift && !self.command.text().contains('\n'))) =>
            {
                self.recall(key == UP)
            }
            UP | DOWN => self.select().vertical(key == DOWN, shift),
            PAGE_UP | PAGE_DOWN if shift && self.preview.is_some() => {
                self.preview_offset = self
                    .preview_offset
                    .saturating_add_signed(if key == PAGE_DOWN { 5 } else { -5 })
            }
            PAGE_UP => self.scroll(6),
            PAGE_DOWN => self.scroll(-6),
            97 if ctrl => self.select().select_all(),
            122 | 121 if ctrl && self.editable() => self.edit().undo(shift || key == 121),
            _ if !native && !ctrl && mods & (ALT | GUI) == 0 => {
                if let Some(c) = printable(key, shift) {
                    self.insert(c.encode_utf8(&mut [0; 4]));
                }
            }
            _ => {}
        }
    }
}

fn pretty(value: &Value) -> String {
    match value {
        Value::String(text) => text.to_owned(),
        // Keep large catalogs readable within the existing log budget.
        // Put one record on each line before truncating a complete reply.
        Value::Array(rows) => {
            let expanded = serde_json::to_string_pretty(value).unwrap_or_default();
            if expanded.len() <= LIMIT {
                return expanded;
            }
            let mut compact = String::from("[");
            for (index, row) in rows.iter().enumerate() {
                if index != 0 {
                    compact.push_str(",\n");
                }
                compact.push_str(&row.to_string());
                if compact.len() >= LIMIT {
                    return expanded;
                }
            }
            compact.push(']');
            compact
        }
        _ => serde_json::to_string_pretty(value).unwrap_or_default(),
    }
}

impl Output {
    fn fill(&self, row: &mut Value, remaining: &mut usize) {
        if fill_text(&mut row["text"], &self.text, remaining, SNAPSHOT_BYTES) {
            row["truncated"] = true.into();
        }
    }

    fn new(message: &str, error: bool) -> Self {
        let end = message.floor_char_boundary(message.len().min(LIMIT));
        let mut text = message[..end].replace('\r', "").replace('\0', "�");
        if end != message.len() {
            text.push_str(" … [truncated]");
        }
        Self {
            text,
            error,
            truncated: end != message.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local(_: String) -> bool {
        panic!("Unexpected submission")
    }
    fn key(e: &mut Editor, key: u32, mods: u16) {
        e.key(key, mods, false, false, local);
    }
    fn submit(e: &mut Editor, action: Action) -> String {
        let mut submitted = None;
        e.action(action, |s| {
            submitted = Some(s);
            true
        });
        submitted.expect("expected a request")
    }

    #[test]
    fn long_task_list_keeps_every_generation_in_the_transcript() {
        let mut e = Editor::default();
        e.insert("tasks");
        submit(&mut e, Action::Run);
        let tasks: Vec<_> = (0..17)
            .map(|i| {
                json!({
                    "id": (u64::MAX - i).to_string(), "generation": u64::MAX.to_string(),
                    "status":"Pending", "polls": u64::MAX, "gaps": u64::MAX,
                    "transform":"x".repeat(128),
                    "output":"x".repeat(2048), "dropped_bytes": u64::MAX
                })
            })
            .collect();
        e.reply(&json!({"tasks":tasks,"evicted":7}).to_string());
        let row = e.output.back().unwrap();
        assert!(!row.truncated);
        let index: Value = serde_json::from_str(&row.text).unwrap();
        assert_eq!(index["evicted"], 7);
        assert_eq!(index["tasks"][16]["id"], tasks[16]["id"]);
        assert_eq!(index["tasks"][16]["generation"], tasks[16]["generation"]);
        assert_eq!(index["tasks"][16]["transform"], tasks[16]["transform"]);
        assert!(index["details"].as_str().unwrap().contains("Inspect"));
    }

    #[test]
    fn inapi_summary_prints_the_short_reading_and_keeps_the_target_in_inspect() {
        let mut e = Editor::default();
        e.insert("inapi.summary []");
        submit(&mut e, Action::Run);
        let hero = json!({"instance":"18446744073709551615"});
        e.reply(&json!({"hero":hero,"text":"12/15 HP"}).to_string());
        assert_eq!(e.output.back().unwrap().text, "12/15 HP");
        e.explorer.toggle();
        assert_eq!(e.explorer.selected().unwrap(), hero.to_string());
    }

    #[test]
    fn inapi_inspection_next_keeps_the_exact_target_and_the_draft() {
        let mut editor = Editor::default();
        editor.insert(INSPECT.console_example);
        assert_eq!(submit(&mut editor, Action::Run), INSPECT.console_example);
        let hero = json!({"world":"9007199254740993","instance":u64::MAX.to_string(),
            "uuid":"00112233-4455-6677-8899-aabbccddeeff"});
        let next = json!({"selection":"9007199254740995","offset":2});
        let mut reply = json!({"hero":hero, "text":"HP 12/15 | More sections", "next":next});
        editor.reply(&reply.to_string());
        assert_eq!(editor.output.back().unwrap().text, reply["text"]);
        editor.insert("unfinished");
        let follow = format!("inapi.inspect {}", json!([hero, next]));
        assert_eq!(editor.snapshot()["nextPage"], follow);
        assert_eq!(submit(&mut editor, Action::NextPage), follow);
        reply["next"] = Value::Null;
        reply["text"] = json!("End of sections");
        editor.reply(&reply.to_string());
        assert_eq!(editor.output.back().unwrap().text, reply["text"]);
        assert_eq!(editor.document().text(), "unfinished");
        editor.action(Action::NextPage, local);
        editor.action(Action::Inspect, local);
        assert_eq!(editor.explorer.selected().unwrap(), hero.to_string());
    }

    #[test]
    fn long_inapi_catalog_keeps_the_last_details_command() {
        let mut e = Editor::default();
        e.insert("inapi.help");
        submit(&mut e, Action::Run);
        let catalog:Value=(0..40).map(|i|json!({"details":format!("inapi.help [\"sample/store/op{i}\",1]"),"summary":"x".repeat(256)})).collect();
        e.reply(&catalog.to_string());
        let row = e.output.back().unwrap();
        assert!(!row.truncated);
        assert_eq!(
            serde_json::from_str::<Value>(&row.text).unwrap()[39],
            catalog[39]["details"]
        );
    }

    #[test]
    fn inapi_help_preserves_the_catalog_and_each_complete_operation_example() {
        let mut inspector =
            crate::research::inspector::Inspector::new(gatekit_session::inspector::Identity {
                profile: "fixture".into(),
                session: "a".repeat(32),
                renderer: "dx11".into(),
                image: "b".repeat(64),
                created: 1,
                pid: 937,
                build: gatekit_session::BUILD,
            })
            .unwrap();
        let mut editor = Editor::default();
        let commands = std::iter::once("inapi.help".to_owned()).chain(
            gatekit_sdk::inapi::OPERATIONS
                .iter()
                .map(|op| format!(r#"inapi.help ["{}"]"#, op.name)),
        );
        for command in commands {
            editor.insert(&command);
            let source = submit(&mut editor, Action::Run);
            assert_eq!(source, command);
            let reply = inspector.line(&source).unwrap();
            editor.reply(&reply.to_string());
            let row = editor.output.back().unwrap();
            assert!(
                !row.truncated,
                "{command} needs {} bytes",
                pretty(&reply).len()
            );
            let transcript = serde_json::from_str::<Value>(&row.text).unwrap();
            if command == "inapi.help" && pretty(&reply).len() > LIMIT {
                // A large catalog prints an index. Every complete record
                // must remain accessible through Inspect in the same order.
                let rows = reply.as_array().unwrap();
                let index: Value = rows.iter().map(|entry| entry["details"].clone()).collect();
                assert_eq!(transcript, index);
                editor.action(Action::Inspect, local);
                assert_eq!(editor.explorer.snapshot()["count"], rows.len());
                for entry in rows {
                    assert_eq!(editor.explorer.selected().unwrap(), entry.to_string());
                    editor.explorer.move_by(1);
                }
                editor.action(Action::Inspect, local);
            } else {
                assert_eq!(transcript, reply);
            }
            if let Some(script) = reply["script"].as_str() {
                for (action, op) in [(Action::Preview, "preview"), (Action::Run, "rust")] {
                    let mut draft = Editor::default();
                    draft.apply_edit(Tab::Script, Some(script), None).unwrap();
                    assert!(draft.running().is_none());
                    assert_eq!(submit(&mut draft, action), format!("{op} {script}"));
                }
            }
        }
    }

    #[test]
    fn draft_is_an_undoable_console_edit_and_never_runs_or_overwrites_a_script() {
        let mut e = Editor::default();
        e.text("old");
        e.command.select_all();
        e.action(Action::New, local);
        e.insert("let name = \"Щит\";");
        e.script.select_all();
        let script = e.snapshot()["tabs"]["script"].clone();
        let source = "rust {\n\tlet n = \"Щит\";\n\tn\n}";
        e.set_draft(source).unwrap();
        let state = e.snapshot();
        assert_eq!(state["tab"], "console");
        assert_eq!(state["tabs"]["console"]["text"], source);
        assert_eq!(state["tabs"]["console"]["selection"]["caret"], source.len());
        assert_eq!(state["tabs"]["script"], script);
        assert_eq!(state["dirty"], true);
        assert!(state["running"].is_null());
        assert_eq!(state["log"], json!([]));
        assert_eq!(state["history"], json!([]));
        key(&mut e, b'z' as u32, CTRL);
        assert_eq!(e.command.selected(), "old");
        e.set_draft("").unwrap();
        assert_eq!(e.document().text(), "");
    }

    #[test]
    fn script_edits_preserve_the_open_file_and_undo_as_one_change() {
        let mut e = Editor::default();
        let initial = "2 + 2";
        let revision = source_digest(initial);
        e.open("math.rs".into(), |_| true);
        e.reply(
            &json!({
                "op":"open", "name":"math.rs", "revision":revision, "source":initial
            })
            .to_string(),
        );
        e.apply_edit(Tab::Script, None, Some((1, 0))).unwrap();
        e.set_draft("identity").unwrap();
        let before = e.snapshot();
        let source = "let имя = \"Щит\";\nимя";
        let anchor = source.len();
        let caret = source.rfind("имя").unwrap();
        e.apply_edit(Tab::Script, Some(source), Some((anchor, caret)))
            .unwrap();
        let state = e.snapshot();
        assert_eq!(state["tab"], "script");
        assert_eq!(state["tabs"]["script"]["text"], source);
        assert_eq!(state["tabs"]["script"]["selection"]["anchor"], anchor);
        assert_eq!(state["tabs"]["script"]["selection"]["caret"], caret);
        assert_eq!(e.script.selected(), "имя");
        assert_eq!(state["tabs"]["console"], before["tabs"]["console"]);
        assert_eq!(state["file"]["revision"], revision);
        assert_eq!(state["file"]["name"], "math.rs");
        assert_eq!(state["log"], before["log"]);
        assert!(e.running().is_none());
        assert!(e.dirty());
        key(&mut e, b'z' as u32, CTRL);
        assert_eq!(e.script.text(), initial);
        assert_eq!(e.script.selected(), "2");
        assert_eq!(e.script.caret(), 0);
        assert!(!e.dirty());
    }

    #[test]
    fn invalid_edits_never_change_the_active_tab_or_either_document() {
        let mut e = Editor::default();
        e.set_draft("🦉").unwrap();
        let before = e.snapshot();
        for selection in [(1, 0), (0, 3), (usize::MAX, 0), (4, 5)] {
            assert!(
                e.apply_edit(Tab::Script, Some("🦉"), Some(selection))
                    .is_err()
            );
            assert!(e.apply_edit(Tab::Console, None, Some(selection)).is_err());
        }
        for source in ["a\0", &"a".repeat(super::super::document::SCRIPT_LIMIT + 1)] {
            assert!(
                e.apply_edit(Tab::Script, Some(source), Some((0, 0)))
                    .is_err()
            );
        }
        assert_eq!(e.snapshot(), before);
        e.apply_edit(Tab::Console, None, Some((4, 0))).unwrap();
        let selected = e.snapshot();
        assert_eq!(e.command.selected(), "🦉");
        assert_eq!(
            selected["tabs"]["console"]["revision"],
            before["tabs"]["console"]["revision"]
        );
        e.apply_edit(Tab::Script, None, None).unwrap();
        assert_eq!(e.tab, Tab::Script);
        e.apply_edit(Tab::Console, None, None).unwrap();
        assert_eq!(e.snapshot(), selected);
    }

    #[test]
    fn reference_only_scripts_can_be_selected_as_a_tab_but_have_no_editable_text() {
        let mut e = Editor::default();
        e.open("large.rs".into(), |_| true);
        e.reply(
            &json!({
                "op":"open", "name":"large.rs", "revision":"a".repeat(64), "large":true
            })
            .to_string(),
        );
        assert!(e.linked());
        e.set_draft("draft").unwrap();
        let before = e.snapshot();
        assert!(e.apply_edit(Tab::Script, Some(""), None).is_err());
        assert!(e.apply_edit(Tab::Script, None, Some((0, 0))).is_err());
        assert_eq!(e.snapshot(), before);
        e.apply_edit(Tab::Script, None, None).unwrap();
        assert_eq!(e.tab, Tab::Script);
        assert!(e.linked());
        assert!(!e.dirty());
    }

    #[test]
    fn rejected_drafts_leave_selection_preview_and_modal_state_unchanged() {
        let mut e = Editor::default();
        e.set_draft("rust 42").unwrap();
        submit(&mut e, Action::Preview);
        let busy = e.snapshot();
        assert!(e.set_draft("replacement").is_err());
        assert_eq!(e.snapshot(), busy);
        e.reply(r#"{"op":"preview","value":42}"#);
        e.command.select_all();
        let preview = e.snapshot();
        assert_eq!(preview["preview"]["text"], "42");
        for bad in ["test\0", &"Щ".repeat(LIMIT / 2 + 1)] {
            assert!(e.set_draft(bad).is_err());
            assert_eq!(e.snapshot(), preview);
        }
        e.action(Action::Find, local);
        e.text("42");
        let modal = e.snapshot();
        assert_eq!(modal["input"], "dialog");
        assert_eq!(modal["dialog"]["query"]["text"], "42");
        assert!(e.set_draft("replacement").is_err());
        assert_eq!(e.snapshot(), modal);
    }

    #[test]
    fn snapshot_includes_offscreen_rows_labels_and_exact_explorer_values() {
        let mut e = Editor::default();
        e.set_draft("tools query").unwrap();
        submit(&mut e, Action::Run);
        e.reply(
            &json!({"op":"tools","value":{"id":u64::MAX,"next":"tools page token 4"}}).to_string(),
        );
        e.action(Action::Inspect, local);
        e.label = Some("Лук · ru".into());
        let state = e.snapshot();
        assert_eq!(state["explorer"]["selected"], u64::MAX.to_string());
        assert_eq!(state["label"], "Лук · ru");
        assert_eq!(state["nextPage"], "tools page token 4");
        assert_eq!(state["history"], json!(["tools query"]));
        e.action(Action::Inspect, local);
        for i in 0..HISTORY {
            e.write(&format!("row {i}"));
        }
        e.scroll(9);
        let state = e.snapshot();
        assert_eq!(state["log"][0]["text"], "row 0");
        assert_eq!(state["log"][HISTORY - 1]["text"], "row 31");
        assert_eq!(state["scroll"], 9);
    }

    #[test]
    fn provider_source_fits_without_losing_other_documents() {
        let mut e = Editor::default();
        e.set_draft(&"\\".repeat(LIMIT)).unwrap();
        let text = format!(
            ":provider demo/ledger\n{}{}",
            "x".repeat(12267),
            "\n".repeat(4095)
        );
        assert_eq!(text.len(), 16384);
        e.apply_edit(Tab::Script, Some(&text), None).unwrap();
        assert!(
            e.apply_edit(Tab::Script, Some(&"\n".repeat(10241)), None)
                .is_err()
        );
        e.prompt(Prompt::Find);
        e.text(&"\\".repeat(LIMIT));
        let state = e.snapshot();
        assert_eq!(state["tabs"]["script"]["text"], text);
        assert!(serde_json::to_vec(&state).unwrap().len() <= SNAPSHOT_BYTES);
    }

    #[test]
    fn compact_snapshot_bounds_escaped_data_and_preserves_all_three_documents() {
        let mut e = Editor::default();
        let text = "\\\"\t\n".repeat(LIMIT / 4);
        e.set_draft(&text).unwrap();
        e.switch(Tab::Script);
        e.insert(&text);
        e.prompt(Prompt::Find);
        let query = "\"".repeat(LIMIT);
        e.text(&query);
        e.label = Some("\x01".repeat(LIMIT).into());
        e.next_page = Some(format!("tools page {}", "0".repeat(LIMIT)));
        for _ in 0..HISTORY {
            e.fail(&"\x01".repeat(LIMIT));
            e.commands.push_back(text.clone());
        }
        let state = e.snapshot();
        assert_eq!(state["tabs"]["console"]["text"], text);
        assert_eq!(state["tabs"]["script"]["text"], text);
        assert_eq!(state["dialog"]["query"]["text"], query);
        assert!(state["nextPage"].is_null());
        assert_eq!(state["truncated"]["nextPage"], true);
        assert_eq!(state["truncated"]["history"], true);
        assert_eq!(state["log"][0]["truncated"], true);
        assert!(serde_json::to_vec(&state).unwrap().len() <= SNAPSHOT_BYTES);
    }

    #[test]
    fn inapi_ui_completion_discloses_the_task_namespace() {
        let mut editor = Editor::default();
        editor.action(Action::New, local);
        editor.insert(":task\ngame.u");
        assert!(editor.suggestions().contains(&"ui"));
        editor.action(Action::Complete("ui"), local);
        assert_eq!(editor.document().text(), ":task\ngame.ui");
        assert!(editor.running().is_none());
    }

    #[test]
    fn completion_recognizes_compound_commands_and_preserves_the_undo_cursor() {
        let mut e = Editor::default();
        e.text("  run-fi");
        key(&mut e, TAB, 0);
        assert_eq!(e.document().text(), "  run-file");
        key(&mut e, b'z' as u32, CTRL);
        assert_eq!(e.document().text(), "  run-fi");
        assert_eq!(e.document().caret(), 8);
        e.command.select_all();
        key(&mut e, TAB, 0);
        assert_eq!(e.document().selected(), "  run-fi");
    }

    #[test]
    fn script_and_console_are_independent_utf8_drafts() {
        let mut e = Editor::default();
        e.key(65, 0, false, true, local);
        e.text("Łю🦉");
        e.text("bad\0text");
        key(&mut e, LEFT, 0);
        key(&mut e, BACKSPACE, 0);
        e.text("β");
        key(&mut e, DELETE, 0);
        assert_eq!(e.document().text(), "Łβ");
        key(&mut e, 110, CTRL);
        e.text("fn width() -> usize {");
        key(&mut e, RETURN, 0);
        e.text("42");
        e.insert("\n}\nwidth()");
        key(&mut e, UP, 0);
        assert_eq!(e.document().position(), (2, 1));
        key(&mut e, TAB, CTRL);
        assert_eq!(e.document().text(), "Łβ");
        key(&mut e, 97, CTRL);
        e.text("ident");
        key(&mut e, TAB, 0);
        assert_eq!(e.document().text(), "identity");
        key(&mut e, TAB, CTRL);
        assert_eq!(
            submit(&mut e, Action::Run),
            "rust fn width() -> usize {\n    42\n}\nwidth()"
        );
        e.key(RETURN, CTRL, true, false, local);
        e.action(Action::Run, local);
        e.reply(r#"{"op":"rust","value":42}"#);
        assert!(e.dirty());
        assert_eq!(e.output.back().unwrap().text, "42");
    }

    #[test]
    fn detaching_preserves_both_drafts_and_retires_the_old_reply() {
        let mut e = Editor::default();
        e.text("identity");
        e.action(Action::New, local);
        e.text("let x = 5;");
        submit(&mut e, Action::Preview);
        e.suspend();
        assert!(e.running().is_none());
        e.reply(r#"{"op":"preview","value":5}"#);
        assert!(e.preview.is_none());
        assert!(e.dirty());
        assert_eq!(e.document().text(), "let x = 5;");
        e.action(Action::Tab(Tab::Console), local);
        assert_eq!(e.document().text(), "identity");
        assert!(e.output.back().unwrap().text.contains("unknown"));
    }

    #[test]
    fn reading_a_continuation_preserves_the_command_and_never_replays_the_query() {
        let mut e = Editor::default();
        e.text("tools search camera");
        assert_eq!(submit(&mut e, Action::Run), "tools search camera");
        e.reply(r#"{"op":"tools","value":{"offset":0,"bytes":5,"text":"abc","next":"tools page token 3"}}"#);
        e.text("unfinished");
        assert_eq!(submit(&mut e, Action::NextPage), "tools page token 3");
        e.reply(r#"{"op":"tools","value":{"offset":3,"bytes":5,"text":"de","next":null}}"#);
        e.action(Action::NextPage, local);
        assert_eq!(e.document().text(), "unfinished");
        assert!(e.output.back().unwrap().text.ends_with("de"));
    }

    #[test]
    fn tools_results_reach_the_explorer_without_replacing_the_next_command() {
        let mut e = Editor::default();
        e.text("tools lookup 0x40");
        assert_eq!(submit(&mut e, Action::Run), "tools lookup 0x40");
        e.text("tools changes 2");
        e.reply(r#"{"op":"tools","value":{"symbols":["ck:42"]}}"#);
        assert_eq!(e.document().text(), "tools changes 2");
        assert!(e.output.back().unwrap().text.contains("ck:42"));
    }

    #[test]
    fn history_restores_cursor_and_queue_failure_preserves_source() {
        let mut e = Editor::default();
        e.text("results");
        assert_eq!(submit(&mut e, Action::Run), "results");
        e.text("draft");
        key(&mut e, LEFT, 0);
        key(&mut e, UP, 0);
        assert_eq!(e.document().text(), "results");
        key(&mut e, DOWN, 0);
        assert_eq!(e.document().text(), "draft");
        assert_eq!(e.document().caret(), 4);
        key(&mut e, RETURN, 0);
        e.reply("[]");
        e.key(RETURN, 0, true, false, local);
        e.key(RETURN, 0, false, false, |_| false);
        assert_eq!(e.document().text(), "draft");
        assert!(e.running().is_none());
        assert!(e.output.back().unwrap().text.contains("queue full"));
    }

    #[test]
    fn preview_of_a_run_file_command_never_executes_it() {
        let mut e = Editor::default();
        let reference = format!("kit/a.rs {}", "a".repeat(64));
        e.text(&format!("run-file {reference}"));
        assert_eq!(
            submit(&mut e, Action::Preview),
            format!("preview-file {reference}")
        );
        e.reply(r#"{"op":"preview-file","error":"Revision changed"}"#);
        assert!(e.preview.as_ref().unwrap().error);
        assert_eq!(e.document().text(), format!("run-file {reference}"));
    }

    #[test]
    fn selection_evaluation_preserves_the_draft_and_rejects_stale_previews() {
        for tab in [Tab::Script, Tab::Console] {
            let mut e = Editor::default();
            e.switch(tab);
            let draft = "let x = 8;\n\"λ\".len()";
            e.insert(draft);
            key(&mut e, 114, CTRL | SHIFT);
            key(&mut e, 112, CTRL | SHIFT);
            e.select().move_to("let x = 8;\n".len(), true);
            e.key(112, CTRL | SHIFT, false, false, |s| {
                s == "preview \"λ\".len()"
            });
            assert_eq!(e.running(), Some("preview"));
            e.select().move_to(0, false);
            e.reply(r#"{"op":"preview","value":2}"#);
            assert!(e.preview.is_none());
            e.select().move_to(10, true);
            assert_eq!(
                submit(&mut e, Action::PreviewSelection),
                "preview let x = 8;"
            );
            e.reply(r#"{"op":"preview","value":{"x":8}}"#);
            assert!(e.preview.is_some());
            key(&mut e, LEFT, 0);
            assert!(e.preview.is_none());
            assert!(e.explorer.entries(1).is_empty());
            e.select().move_to(0, false);
            e.select().move_to(10, true);
            e.key(114, CTRL | SHIFT, false, false, |s| s == "rust let x = 8;");
            assert_eq!(e.running(), Some("rust"));
            assert_eq!(e.document().text(), draft);
            assert_eq!(e.document().selected(), "let x = 8;");
        }
    }

    #[test]
    fn preview_requires_an_explicit_request_and_an_unchanged_draft() {
        let mut e = Editor::default();
        e.text("rust obs");
        e.key(112, CTRL, false, false, |request| request == "preview obs");
        assert_eq!(e.running(), Some("preview"));
        e.text("[0]");
        e.reply(r#"{"op":"preview","value":5}"#);
        assert!(e.preview.is_none());
        assert_eq!(submit(&mut e, Action::Preview), "preview obs[0]");
        e.reply(r#"{"op":"preview","value":{"answer":7}}"#);
        assert!(e.preview.as_ref().unwrap().text.contains("answer"));
        assert_eq!(e.document().text(), "rust obs[0]");
        e.text(".");
        assert!(e.preview.is_none());
        assert_eq!(submit(&mut e, Action::Preview), "preview obs[0].");
        e.reply(r#"{"op":"preview","error":"bad token"}"#);
        assert!(e.preview.as_ref().unwrap().error);
    }

    #[test]
    fn save_pins_the_sent_draft_and_run_saved_requires_a_clean_revision() {
        let mut e = Editor::default();
        e.action(Action::New, local);
        e.insert("let x=1;\nx");
        e.action(Action::Save, local);
        e.text("samples/value.rs");
        assert_eq!(
            submit(&mut e, Action::Confirm),
            "save samples/value.rs -\nlet x=1;\nx"
        );
        e.text("+1");
        let first = source_digest("let x=1;\nx");
        let next = source_digest("let x=1;\nx+1");
        let saved =
            |rev: &str| json!({"op":"save","name":"samples/value.rs","revision":rev}).to_string();
        e.reply(&saved(&first));
        assert_eq!(e.document().text(), "let x=1;\nx+1");
        assert!(e.dirty());
        e.action(Action::RunFile, local);
        e.action(Action::Open, local);
        assert_eq!(
            submit(&mut e, Action::Save),
            format!("save samples/value.rs {first}\nlet x=1;\nx+1")
        );
        e.reply(r#"{"op":"save","error":"changed on disk"}"#);
        assert_eq!(e.file.as_ref().unwrap().revision, first);
        assert!(e.dirty());
        submit(&mut e, Action::Save);
        e.reply(&saved(&next));
        assert!(!e.dirty());
        assert_eq!(
            submit(&mut e, Action::RunFile),
            format!("run-file samples/value.rs {next}")
        );
    }

    #[test]
    fn an_open_reply_must_identify_the_complete_utf8_source() {
        let mut e = Editor::default();
        let source = "fn label() -> &'static str {\r\n    \"Щит\"\r\n}\r\n";
        let hash = source_digest(source);
        let open =
            |s: &str| json!({"op":"open","name":"item.rs","source":s,"revision":hash}).to_string();
        e.open("item.rs".into(), |_| true);
        e.reply(&open("truncated"));
        assert!(e.file.is_none());
        e.open("item.rs".into(), |_| true);
        e.reply(&open(source));
        assert_eq!(e.document().text(), source);
        assert_eq!(
            submit(&mut e, Action::Save),
            format!("save item.rs {hash}\n{source}")
        );
        e.reply(&json!({"op":"save","name":"item.rs","revision":"0".repeat(64)}).to_string());
        assert_eq!(e.file.as_ref().unwrap().revision, hash);
    }

    #[test]
    fn open_never_replaces_edits_or_turns_a_reference_into_partial_source() {
        let mut e = Editor::default();
        let files = r#"{"op":"scripts","files":["b.rs","../escape.rs","code/a.rs"]}"#;
        assert_eq!(submit(&mut e, Action::Open), "scripts");
        e.reply(files);
        assert_eq!(e.files.len(), 2);
        e.text("a.rs");
        assert_eq!(submit(&mut e, Action::Confirm), "open code/a.rs");
        e.action(Action::Tab(Tab::Script), local);
        e.text("draft");
        let rev = "f".repeat(64);
        let response =
            json!({"op":"open","name":"code/a.rs","revision":rev,"source":"foreign"}).to_string();
        e.reply(&response);
        assert_eq!(e.document().text(), "draft");
        assert!(!e.escape());
        assert_eq!(e.dialog.as_ref().unwrap().kind, Prompt::Discard);
        e.action(Action::Confirm, local);
        assert!(e.document().text().is_empty());
        submit(&mut e, Action::Open);
        e.reply(files);
        assert_eq!(submit(&mut e, Action::File(1)), "open code/a.rs");
        e.reply(&json!({"op":"open","name":"code/a.rs","revision":rev,"large":true}).to_string());
        assert!(e.linked());
        assert_eq!(
            submit(&mut e, Action::Preview),
            format!("preview-file code/a.rs {rev}")
        );
        e.reply(r#"{"op":"preview-file","value":42}"#);
        assert_eq!(e.preview.as_ref().unwrap().text, "42");
        e.action(Action::Run, local);
        e.text("partial");
        e.action(Action::Save, local);
        assert_eq!(e.document().text(), "");
        assert_eq!(
            submit(&mut e, Action::RunFile),
            format!("run-file code/a.rs {rev}")
        );
    }
}
