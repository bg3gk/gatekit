//! Input is routed only from this game. View lifetime is independent of focus.
use gatekit_session::overlay::{Region, View};
mod clipboard;
mod document;
mod editor;
mod explorer;
mod layout;
mod semantic;
use super::{Runtime, Work};
use editor::{Action, Editor};
use semantic::Publication;
pub(super) use semantic::channel;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    ptr,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::*,
};

const F12: u32 = 0x4000_0045;
const SHIFT: u16 = 0x0003;
const CTRL: u16 = 0x00c0;
const ESC: u32 = 27;
const RETURN: u32 = 13;

fn printable(key: u32, shift: bool) -> Option<char> {
    let key = char::from_u32(key).filter(|c| c.is_ascii_graphic() || *c == ' ')?;
    if !shift {
        return Some(key);
    }
    let plain = "1234567890-=[]\\;',./`";
    let shifted = "!@#$%^&*()_+{}|:\"<>?~";
    Some(
        plain
            .find(key)
            .and_then(|index| shifted.chars().nth(index))
            .unwrap_or_else(|| key.to_ascii_uppercase()),
    )
}

fn foreground_game() -> Option<HWND> {
    let mut pid = 0;
    let mut active = 0i32;
    unsafe {
        let desktop = GetThreadDesktop(GetCurrentThreadId());
        let window = GetForegroundWindow();
        if desktop.is_null()
            || window.is_null()
            || IsWindowVisible(window) == 0
            || GetWindowThreadProcessId(window, &mut pid) != GetCurrentThreadId()
            || pid != std::process::id()
            || !gatekit_session::window::matches_renderer(window, pid)
            || GetUserObjectInformationW(
                desktop,
                UOI_IO,
                (&raw mut active).cast(),
                size_of::<i32>() as u32,
                ptr::null_mut(),
            ) == 0
            || active == 0
        {
            return None;
        }
        Some(window)
    }
}

pub(in crate::player) struct Surface {
    view: View,
    region: Region,
    renderer: gatekit_overlay::Surface<Region>,
}

struct Panel {
    focused: bool,
    changed: bool,
    surface: Surface,
    generation: u64,
    editor: Editor,
    targets: layout::Targets,
    mouse: Option<(u32, [i32; 2])>,
    clipboard: clipboard::Clipboard,
    publication: Option<Publication>,
}

impl Surface {
    pub(in crate::player) fn open(height: i32) -> Option<Self> {
        Self::create(960, height)
    }
    fn create(width: i32, height: i32) -> Option<Self> {
        let view = View::open()?;
        let region = view.region(width as u32, height as u32)?;
        let renderer = gatekit_overlay::Surface::new(|target: Region, pixels| {
            target.publish(pixels);
        })
        .ok()?;
        Some(Self {
            view,
            region,
            renderer,
        })
    }
    pub(in crate::player) fn active(&self) -> bool {
        self.renderer.connected()
            && foreground_game().is_some()
            && self.view.region(self.region.width, self.region.height) == Some(self.region)
    }
    fn client_point(&self, size: [i32; 2], point: [i32; 2]) -> Option<[i32; 2]> {
        self.region.local(size, point)
    }
    fn draw(&self, frame: gatekit_overlay::Frame) -> bool {
        self.renderer.draw(frame, self.region)
    }
    pub(in crate::player) fn write(&self, caption: &str) -> bool {
        self.draw(layout::caption(
            self.region.width,
            self.region.height,
            caption,
        ))
    }
}

/// One command can be in flight for this panel. Asynchronous notices use a
/// separate bounded queue so they can never displace its completion.
#[derive(Default)]
pub(super) struct Display {
    command: Option<(u64, String)>,
    label: Option<std::sync::Arc<str>>,
    notices: VecDeque<String>,
    skipped: usize,
}

impl Display {
    pub fn label(&mut self, value: Option<&serde_json::Value>) {
        self.label = value.map(|v| {
            let field = |key: &str| v[key].as_str().unwrap_or_default();
            let content = match field("status") {
                "literal" => v["text"].to_string(),
                status => format!("[{status}]"),
            };
            format!(
                "{}  ·  {}  ·  {}/{}  ·  r{}",
                content,
                field("language"),
                field("package"),
                field("key"),
                v["revision"]
            )
            .into()
        });
    }

    fn drain(&mut self) -> Self {
        Self {
            command: self.command.take(),
            label: self.label.clone(),
            notices: std::mem::take(&mut self.notices),
            skipped: std::mem::take(&mut self.skipped),
        }
    }
    pub fn reply(&mut self, generation: u64, message: String) {
        if self
            .command
            .as_ref()
            .is_none_or(|(owner, _)| *owner <= generation)
        {
            self.command = Some((generation, message));
        }
    }
    pub fn notice(&mut self, message: String) {
        if self.notices.len() == 8 {
            self.skipped = self.skipped.saturating_add(1);
            self.notices.pop_front();
        }
        self.notices.push_back(message);
    }
    fn apply(self, generation: u64, editor: &mut Editor) -> bool {
        let mut changed = !self.notices.is_empty() || editor.label != self.label;
        editor.label = self.label;
        if self.skipped > 0 {
            editor.write(&format!("{} earlier notices dropped", self.skipped));
        }
        for notice in self.notices {
            editor.write(&notice);
        }
        if let Some((target, message)) = self.command
            && target == generation
        {
            editor.reply(&message);
            changed = true;
        }
        changed
    }
}

impl Panel {
    // A focus transition changes keyboard ownership without changing pixels.
    fn update_semantics(&mut self) {
        if let Some(publication) = &mut self.publication {
            let r = self.surface.region;
            let (_, view, _) = layout::render(&mut self.editor, r.width, r.height);
            publication.changed(view, self.focused);
        }
    }
    fn open(runtime: &Runtime, generation: u64, suspended: &mut Option<Editor>) -> Option<Self> {
        if crate::player::equipment::panel_open() {
            return None;
        }
        let surface = Surface::create(1120, 720)?;
        let mut panel = Self {
            focused: runtime.interactive && surface.active(),
            changed: true,
            surface,
            generation,
            editor: suspended.take().unwrap_or_default(),
            targets: Default::default(),
            mouse: None,
            clipboard: Default::default(),
            publication: runtime
                .semantic
                .get()
                .map(|c| Publication::open(c.clone(), generation)),
        };
        if panel.draw() {
            Some(panel)
        } else {
            *suspended = Some(panel.editor);
            None
        }
    }
    fn draw(&mut self) -> bool {
        let (frame, view, targets) = layout::render(
            &mut self.editor,
            self.surface.region.width,
            self.surface.region.height,
        );
        if !self.surface.draw(frame) {
            return false;
        }
        self.changed = true;
        self.targets = targets;
        if let Some(publication) = &mut self.publication {
            publication.changed(view, self.focused);
        }
        true
    }
}

#[derive(Default)]
struct Input {
    revision: u64,
    published: Option<(u64, bool)>,
    generation: u64,
    panel: Option<Panel>,
    suspended: Option<Editor>,
    held: BTreeSet<u32>,
    pressed: BTreeMap<(u32, u8), (u64, Option<Action>)>,
}

impl Input {
    fn publish(&mut self, runtime: &Runtime) -> std::io::Result<u64> {
        if self.panel.is_none() && self.published.is_none() {
            return Ok(self.revision);
        }
        let mut slot = runtime
            .console
            .try_lock()
            .map_err(|_| std::io::Error::other("Console state busy"))?;
        Ok(self.snapshot(&mut slot))
    }
    fn snapshot(&mut self, slot: &mut Option<std::sync::Arc<serde_json::Value>>) -> u64 {
        let focused = self.panel.as_ref().is_some_and(|p| p.focused);
        let key = self.panel.as_ref().map(|p| (p.generation, focused));
        if self.published == key && !self.panel.as_ref().is_some_and(|p| p.changed) {
            return self.revision;
        }
        self.commit_snapshot(slot)
    }
    fn commit_snapshot(&mut self, slot: &mut Option<std::sync::Arc<serde_json::Value>>) -> u64 {
        let focused = self.panel.as_ref().is_some_and(|p| p.focused);
        let revision = self.revision + 1;
        let state = if let Some(p) = &self.panel {
            let r = p.surface.region;
            serde_json::json!({"open":true,"generation":p.generation,"revision":revision,"focused":focused,
                "bounds":[r.x,r.y,r.width,r.height],"editor":p.editor.snapshot()})
        } else {
            serde_json::json!({"open":false,"revision":revision})
        };
        *slot = Some(std::sync::Arc::new(state));
        self.revision = revision;
        self.published = self.panel.as_ref().map(|p| (p.generation, focused));
        if let Some(p) = &mut self.panel {
            p.changed = false;
        }
        revision
    }
    fn suspend(&mut self) {
        if let Some(mut panel) = self.panel.take() {
            panel.editor.suspend();
            self.suspended = Some(panel.editor);
        }
        self.held.clear();
        self.pressed.clear();
    }
}

thread_local! {static INPUT:RefCell<Input>=RefCell::default();}

pub(in crate::player) fn is_open() -> bool {
    INPUT.with_borrow(|input| input.panel.is_some())
}

// A game input request cannot target its own editor. Detach on the SDL
// thread before handing the command to the inspector. Its result goes to
// the session transcript and never completes a later editor's request.
pub(super) fn game_input(source: &str) -> bool {
    source.trim_start().starts_with("inapi.input.")
}

fn handoff(input: &mut Input) {
    if let Some(panel) = input.panel.as_mut() {
        panel.editor.reply(r#"{"input":"submitted"}"#);
    }
    input.suspend();
}

fn send(runtime: &Runtime, generation: u64, source: String, deferred: &mut Option<Work>) -> bool {
    let input = game_input(&source);
    let work = Work::Console { generation, source };
    if input {
        *deferred = Some(work);
        true
    } else {
        runtime.submit(work)
    }
}

fn dispatch(runtime: &Runtime, input: &mut Input, work: Work) {
    handoff(input);
    if !runtime.submit(work)
        && let Some(editor) = &mut input.suspended
    {
        editor.write("Inspector unavailable or queue full");
    }
}

pub(super) fn accepts_text() -> bool {
    INPUT.with_borrow(|input| {
        input
            .panel
            .as_ref()
            .is_some_and(|panel| panel.surface.active())
    })
}
pub(super) fn close() {
    INPUT.with(|input| {
        *input.borrow_mut() = Input::default();
    });
}

pub(super) fn set(
    runtime: &Runtime,
    open: bool,
    edit: Option<&super::ConsoleEdit>,
    revision: u64,
) -> std::io::Result<u64> {
    use crate::research::inspector::ConsoleTab;
    use std::io::Error;
    INPUT.with_borrow_mut(|input| {
        // Reserve publication before mutating the editor. A busy reader
        // cannot turn a completed edit into a failure receipt.
        let mut slot = runtime
            .console
            .try_lock()
            .map_err(|_| Error::other("Console state busy"))?;
        if input.snapshot(&mut slot) != revision {
            return Err(Error::other("Stale console revision"));
        }
        if open {
            let creating = input.panel.is_none();
            if creating && edit.is_some_and(|e| e.tab == ConsoleTab::Script) {
                return Err(Error::other("Open the console before editing its script"));
            }
            if creating {
                let generation = input.generation + 1;
                let panel = Panel::open(runtime, generation, &mut input.suspended)
                    .ok_or_else(|| Error::other("Console surface unavailable"))?;
                input.generation = generation;
                input.panel = Some(panel);
            }
            if let Some(edit) = edit {
                let panel = input.panel.as_mut().unwrap();
                let tab = match edit.tab {
                    ConsoleTab::Console => editor::Tab::Console,
                    ConsoleTab::Script => editor::Tab::Script,
                };
                let result = panel.editor.apply_edit(
                    tab,
                    edit.text.as_deref(),
                    edit.selection.map(|[anchor, caret]| (anchor, caret)),
                );
                if let Err(error) = result {
                    if creating {
                        input.suspend()
                    }
                    return Err(Error::other(error));
                }
                if !panel.draw() {
                    // The edit has committed. Publish the loss of its surface
                    // with a fresh revision even if this request opened it.
                    input.suspend();
                    return Ok(input.commit_snapshot(&mut slot));
                }
            }
        } else {
            if input
                .panel
                .as_ref()
                .is_some_and(|p| p.editor.running().is_some())
            {
                return Err(Error::other("Wait for the pending console operation"));
            }
            input.suspend();
        }
        Ok(input.snapshot(&mut slot))
    })
}

/// Dispatch the same editor action as a button click, pinned to a published draft.
pub(super) fn submit(
    runtime: &Runtime,
    revision: u64,
    preview: bool,
) -> std::io::Result<super::Committed> {
    use std::io::Error;
    INPUT.with_borrow_mut(|input| {
        let mut slot = runtime
            .console
            .try_lock()
            .map_err(|_| Error::other("Console state busy"))?;
        if input.snapshot(&mut slot) != revision {
            return Err(Error::other("Stale console revision"));
        }
        let panel = input
            .panel
            .as_mut()
            .ok_or_else(|| Error::other("Console is closed"))?;
        if panel.editor.running().is_some() || panel.editor.dialog.is_some() {
            return Err(Error::other("Finish the pending console operation first"));
        }
        let generation = panel.generation;
        let action = if preview {
            Action::Preview
        } else {
            Action::Run
        };
        let mut submitted = None;
        panel.editor.action(action, |source| {
            submitted = Some(source);
            true
        });
        if submitted.as_deref().is_some_and(game_input) {
            handoff(input);
        } else if !panel.draw() {
            input.suspend();
        }
        let revision = input.snapshot(&mut slot);
        let source =
            submitted.ok_or_else(|| Error::other("No submission. Check the editor state"))?;
        Ok(super::Committed::Submitted {
            revision,
            generation,
            source,
        })
    })
}

pub(super) fn refresh(runtime: &Runtime) {
    INPUT.with(|input| {
        let mut input = input.borrow_mut();
        if let Some(panel) = &mut input.panel {
            if !panel.surface.renderer.connected() {
                input.suspend();
            } else {
                let region = panel.surface.view.region(1120, 720);
                let changed = region != Some(panel.surface.region);
                let focused =
                    region.is_some() && runtime.interactive && foreground_game().is_some();
                let focus_changed = panel.focused != focused;
                panel.focused = focused;
                let release = changed || !focused;
                if release {
                    input.held.clear();
                    input.pressed.clear();
                }
                let Some(region) = region else {
                    if let Some(panel) = input.panel.as_mut() {
                        if focus_changed {
                            panel.update_semantics();
                        } else if let Some(publication) = &mut panel.publication {
                            publication.flush();
                        }
                    }
                    let _ = input.publish(runtime);
                    return;
                };
                let panel = input.panel.as_mut().unwrap();
                if release {
                    panel.mouse = None;
                }
                panel.surface.region = region;
                let clipboard = panel.clipboard.finish(&mut panel.editor);
                let messages = runtime.display.try_lock().ok().map(|mut d| d.drain());
                if messages.is_some_and(|d| d.apply(panel.generation, &mut panel.editor))
                    || clipboard
                    || changed
                {
                    if !panel.draw() {
                        input.suspend();
                    }
                } else if focus_changed {
                    panel.update_semantics();
                } else if let Some(publication) = &mut panel.publication {
                    publication.flush();
                }
            }
        }
        let _ = input.publish(runtime);
    })
}

pub(super) fn text(bytes: &[u8]) {
    let Some(end) = bytes.iter().position(|b| *b == 0) else {
        return;
    };
    let Ok(text) = std::str::from_utf8(&bytes[..end]) else {
        return;
    };
    INPUT.with_borrow_mut(|input| {
        if let Some(panel) = &mut input.panel {
            panel.editor.text(text);
            if !panel.draw() {
                input.suspend();
            }
        }
    });
}

pub(super) fn key(runtime: &Runtime, key: u32, mods: u16, down: bool, repeat: bool) -> bool {
    INPUT.with(|input| {
        let mut input = input.borrow_mut();
        if !down {
            return input.held.remove(&key);
        }
        if foreground_game().is_none() || input.panel.as_ref().is_some_and(|p| !p.surface.active())
        {
            return false;
        }
        let held = input.held.contains(&key);
        if held != repeat || (repeat && (key == F12 || input.panel.is_none())) {
            return held;
        }
        if key == F12 && mods & CTRL != 0 && mods & SHIFT != 0 {
            if let Some(panel) = &mut input.panel {
                if panel.editor.escape() || !panel.draw() {
                    input.suspend();
                }
            } else {
                let Some(generation) = input.generation.checked_add(1) else {
                    return false;
                };
                input.generation = generation;
                input.panel = Panel::open(runtime, generation, &mut input.suspended);
                if input.panel.is_none() {
                    return false;
                }
            }
        } else if let Some(panel) = &mut input.panel {
            if key == ESC {
                if !repeat && (panel.editor.escape() || !panel.draw()) {
                    input.suspend();
                }
            } else if mods & CTRL != 0 && matches!(key, 99 | 118 | 120) {
                if !repeat && let Some(window) = foreground_game() {
                    panel.clipboard.request(window, key, &mut panel.editor);
                }
            } else {
                let generation = panel.generation;
                let native = crate::player::virtual_input::sdl::text_active();
                let mut deferred = None;
                panel.editor.key(key, mods, repeat, native, |source| {
                    send(runtime, generation, source, &mut deferred)
                });
                if let Some(work) = deferred {
                    dispatch(runtime, &mut input, work);
                } else if !panel.draw() {
                    input.suspend();
                }
            }
        } else {
            return false;
        }
        input.held.insert(key);
        true
    })
}

/// Route only SDL2 mouse events already delivered to this game. A button-up
/// belongs to its accepted press even if Escape closed the editor meanwhile.
pub(super) unsafe fn pointer(runtime: &Runtime, event: *const u8, kind: u32) -> bool {
    if !matches!(kind, 0x400..=0x403) || event.is_null() {
        return false;
    }
    let window = unsafe { event.add(8).cast::<u32>().read_unaligned() };
    let button = if matches!(kind, 0x401 | 0x402) {
        unsafe { *event.add(16) }
    } else {
        0
    };
    INPUT.with_borrow_mut(|input| {
        let release = if kind == 0x402 {
            input.pressed.remove(&(window, button))
        } else {
            None
        };
        let Some(panel) = &mut input.panel else {
            return release.is_some();
        };
        let Some(size) = crate::player::virtual_input::sdl::pointer_window(window) else {
            return release.is_some();
        };
        if !panel.surface.active() {
            return release.is_some();
        }
        let point = if kind == 0x403 {
            panel
                .mouse
                .filter(|(id, _)| *id == window)
                .map(|(_, xy)| xy)
        } else {
            let x = unsafe { event.add(20).cast::<i32>().read_unaligned() };
            let y = unsafe { event.add(24).cast::<i32>().read_unaligned() };
            let point = panel.surface.client_point(size, [x, y]);
            panel.mouse = point.map(|xy| (window, xy));
            point
        };
        let Some(point) = point else {
            return release.is_some();
        };
        let hit = panel.targets.hit(point);
        match kind {
            0x400 => return true,
            0x401 => {
                input
                    .pressed
                    .entry((window, button))
                    .or_insert((panel.generation, hit));
                return true;
            }
            0x402 => {
                let Some((generation, pressed)) = release else {
                    return false;
                };
                if generation != panel.generation || button != 1 || pressed != hit {
                    return true;
                }
                let Some(action) = hit else {
                    return true;
                };
                let mut deferred = None;
                panel.editor.action(action, |source| {
                    send(runtime, generation, source, &mut deferred)
                });
                if let Some(work) = deferred {
                    dispatch(runtime, input, work);
                    return true;
                }
            }
            0x403 => {
                let delta = unsafe { event.add(20).cast::<i32>().read_unaligned() };
                let direction = unsafe { event.add(24).cast::<u32>().read_unaligned() };
                let step = if direction == 1 { -3 } else { 3 };
                panel.editor.scroll(delta.clamp(-32, 32) as isize * step);
            }
            _ => unreachable!(),
        }
        if !panel.draw() {
            input.suspend();
        }
        true
    })
}

#[cfg(test)]
pub(super) fn fixture_frame() -> gatekit_overlay::Frame {
    let mut editor = Editor::default();
    editor.action(Action::New, |_| unreachable!());
    editor.insert("fn item_name() -> &'static str {\n    \"Щит\"\n}\nitem_name()");
    editor.action(Action::Preview, |s| s.starts_with("preview "));
    editor.reply(r#"{"op":"preview","value":"Щит"}"#);
    editor.write("Rust preview on a copied observation");
    layout::render(&mut editor, 1120, 720).0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn committed_edit_survives_an_unavailable_surface_with_a_fresh_revision() {
        let mut editor = Editor::default();
        editor
            .apply_edit(editor::Tab::Script, Some("Щит"), Some((6, 0)))
            .unwrap();
        editor.suspend();
        let mut input = Input {
            suspended: Some(editor),
            ..Default::default()
        };
        let mut slot = None;
        assert_eq!(input.commit_snapshot(&mut slot), 1);
        assert_eq!(input.snapshot(&mut slot), 1);
        assert_eq!(
            **slot.as_ref().unwrap(),
            serde_json::json!({"open": false, "revision":1})
        );
        assert_eq!(input.suspended.unwrap().document().text(), "Щит");
    }
    #[test]
    fn catalog_changes_replace_the_pinned_label_without_editing_the_draft() {
        let mut editor = Editor::default();
        let mut display = Display::default();
        editor.insert("reloadCatalog");
        let mut render = |title: &str, revision: u64| {
            display.label(Some(&serde_json::json!({
                "status":"literal","language":"ru","text":title,"revision":revision,
                "package":"gatekit/arcana","key":"mod.title"
            })));
            assert!(display.drain().apply(1, &mut editor));
            assert!(!display.drain().apply(1, &mut editor));
            let (frame, view, _) = layout::render(&mut editor, 1120, 720);
            assert!(view.preview.contains(title));
            assert!(view.input.contains("reloadCatalog"));
            assert!(view.output.is_empty());
            frame
        };
        let first = render("Магия", 1);
        let changed = render("Перевод", 2);
        #[cfg(feature = "visual-tests")]
        {
            let first = first.rasterize().unwrap();
            let changed = changed.rasterize().unwrap();
            assert!(
                first
                    .enumerate_pixels()
                    .any(|(x, y, p)| x < 100 && changed.get_pixel(x, y) != p)
            );
        }
        #[cfg(not(feature = "visual-tests"))]
        drop((first, changed));
        display.label(None);
        assert!(display.drain().apply(1, &mut editor));
        assert!(layout::render(&mut editor, 1120, 720).1.preview.is_empty());
    }
    #[test]
    fn command_completion_survives_notifications_and_is_local_to_its_panel() {
        let mut editor = Editor::default();
        let mut messages = Display::default();
        messages.reply(4, "stale reply".into());
        assert!(!messages.apply(5, &mut editor));
        editor.text("results");
        editor.key(RETURN, 0, false, false, |_| true);
        let mut messages = Display::default();
        messages.reply(5, "current reply".into());
        messages.reply(4, "late old reply".into());
        for n in 0..12 {
            messages.notice(format!("notice {n}"));
        }
        assert!(messages.apply(5, &mut editor));
        let (_, view, _) = layout::render(&mut editor, 1120, 720);
        assert!(view.output.contains("4 earlier notices dropped"));
        assert!(!view.output.contains("stale reply"));
        assert!(view.output.ends_with("current reply"));
    }

    #[test]
    fn console_frame_uses_the_editor_layout() {
        let _frame = fixture_frame();
    }

    #[test]
    fn layout_stays_clipped_on_small_and_wide_targets() {
        for (w, h) in [(1, 1), (320, 160), (1120, 720)] {
            let (frame, _, _) = layout::render(&mut Editor::default(), w, h);
            assert_eq!(frame.rgba().unwrap().len(), (w * h * 4) as usize);
        }
    }

    #[test]
    fn shifted_console_punctuation() {
        let symbols = "9i0[];'=-"
            .bytes()
            .map(|c| printable(c.into(), true).unwrap())
            .collect::<String>();
        assert_eq!(symbols, "(I){}:\"+_");
        assert_eq!(printable(F12, false), None);
    }
}
