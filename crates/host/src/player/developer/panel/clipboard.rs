//! Clipboard owners can render text on demand. Keep that work off the SDL
//! thread and apply edits only to the original selection in the same draft.
use super::document::SCRIPT_LIMIT;
use super::editor::{Editor, Prompt, Tab};
use std::{
    ops::Range,
    sync::mpsc::{self, Receiver, TryRecvError},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*},
};

const UNICODE_TEXT: u32 = 13;
type Result<T> = std::result::Result<T, &'static str>;

struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

fn transfer(owner: usize, copy: Option<String>) -> Result<String> {
    if unsafe { OpenClipboard(owner as HWND) } == 0 {
        return Err("Clipboard unavailable");
    }
    let _open = Guard;
    if let Some(text) = copy {
        let wide: Vec<_> = text.encode_utf16().chain([0]).collect();
        // Ownership transfers to Windows only when SetClipboardData succeeds.
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(wide.as_slice()));
            if !handle.is_null() {
                let data = GlobalLock(handle).cast::<u16>();
                if !data.is_null() {
                    data.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
                    GlobalUnlock(handle);
                    if EmptyClipboard() != 0 && !SetClipboardData(UNICODE_TEXT, handle).is_null() {
                        return Ok(String::new());
                    }
                }
                GlobalFree(handle);
            }
        }
        return Err("Could not place text on the clipboard");
    }
    unsafe {
        let handle = GetClipboardData(UNICODE_TEXT);
        if handle.is_null() {
            return Err("The clipboard contains no Unicode text");
        }
        let len = (GlobalSize(handle) / 2).min(2 * SCRIPT_LIMIT + 1);
        let data = GlobalLock(handle).cast::<u16>();
        if data.is_null() {
            return Err("Cannot read clipboard text");
        }
        let text = decode(std::slice::from_raw_parts(data, len));
        GlobalUnlock(handle);
        text
    }
}

fn decode(input: &[u16]) -> Result<String> {
    let end = input
        .iter()
        .position(|n| *n == 0)
        .ok_or("Clipboard text is incomplete or too large")?;
    let text = String::from_utf16(&input[..end]).map_err(|_| "Invalid clipboard text")?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

#[derive(PartialEq)]
struct Selection {
    tab: Tab,
    prompt: Option<Prompt>,
    revision: u64,
    range: Range<usize>,
}

impl Selection {
    fn capture(editor: &Editor) -> Self {
        let doc = editor.active();
        Self {
            tab: editor.tab,
            prompt: editor.dialog.as_ref().map(|d| d.kind),
            revision: doc.revision(),
            range: doc.range(),
        }
    }
}

struct Job {
    rx: Receiver<Result<String>>,
    edit: Option<Selection>,
}
#[derive(Default)]
pub(super) struct Clipboard(Option<Job>);

impl Clipboard {
    pub fn request(&mut self, owner: HWND, key: u32, editor: &mut Editor) {
        if self.0.is_some() {
            editor.write("A clipboard operation is pending");
            return;
        }
        let copy = match key {
            99 if editor.explorer.active => editor.explorer.selected(),
            _ if editor.explorer.active => return,
            118 => None,
            99 | 120 if !editor.active().selected().is_empty() => {
                Some(editor.active().selected().to_owned())
            }
            _ => return,
        };
        let edit = (key != 99).then(|| Selection::capture(editor));
        let (tx, rx) = mpsc::channel();
        let owner = owner as usize;
        if std::thread::Builder::new()
            .name("GateKit clipboard".into())
            .spawn(move || {
                let _ = tx.send(transfer(owner, copy));
            })
            .is_err()
        {
            editor.write("Clipboard worker unavailable");
            return;
        }
        self.0 = Some(Job { rx, edit });
    }
    pub fn finish(&mut self, editor: &mut Editor) -> bool {
        let Some(job) = &self.0 else {
            return false;
        };
        let result = match job.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("Clipboard worker disconnected"),
        };
        let job = self.0.take().unwrap();
        match (result, job.edit) {
            (Err(error), _) => editor.write(error),
            (Ok(text), Some(selection)) if selection == Selection::capture(editor) => {
                editor.insert(&text)
            }
            (Ok(_), Some(_)) => editor.write("Selection changed. Clipboard edit cancelled."),
            (Ok(_), None) => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_and_unterminated_pastes_are_rejected() {
        assert!(decode(&[0xd800, 0]).is_err());
        assert!(decode(&[65]).is_err());
        assert_eq!(decode(&[65, 13, 10, 66, 0, 99]).unwrap(), "A\nB");
    }
    #[test]
    fn a_delayed_paste_never_replaces_other_edits() {
        let mut editor = Editor::default();
        let (tx, rx) = mpsc::channel();
        let mut clipboard = Clipboard(Some(Job {
            rx,
            edit: Some(Selection::capture(&editor)),
        }));
        editor.text("new");
        tx.send(Ok("paste".into())).unwrap();
        assert!(clipboard.finish(&mut editor));
        assert_eq!(editor.active().text(), "new");
    }
}
