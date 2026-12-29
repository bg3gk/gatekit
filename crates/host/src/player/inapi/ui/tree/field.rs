use super::{Result, UI_MAX_TEXT, Ui};
use std::mem::transmute;

pub(in crate::player::inapi::ui) fn is_text_box(kind: &str) -> bool {
    matches!(kind, "TextBox" | "ls.LSTextBox")
}

/// # Safety
/// Supply a current visual and its exact class name from the locked traversal.
pub(super) unsafe fn read(ui: &Ui, node: usize, kind: &str) -> Result<Option<String>> {
    if !is_text_box(kind) {
        return Ok(None);
    }
    // ck:880 reads TextBox.Text (ck:882), including its empty default.
    // The placeholder is a separate attached property, even when visible.
    let get: unsafe extern "C" fn(usize) -> *const u8 =
        unsafe { transmute(ui.peer(0x466f450, 0x4655030)) };
    unsafe { Ui::copy_text(get(node), UI_MAX_TEXT).map(Some) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::inapi::Error;

    #[test]
    fn only_verified_text_controls_use_the_text_box_getter() {
        assert!(is_text_box("TextBox"));
        assert!(is_text_box("ls.LSTextBox"));
        for kind in [
            "Run",
            "TextBlock",
            "TextBoxView",
            "ls.LSPasswordBox",
            "PasswordBox",
        ] {
            assert!(!is_text_box(kind));
        }
    }

    #[test]
    fn empty_text_is_observed_and_invalid_text_is_never_substituted() {
        // SAFETY: these fixtures are terminated strings or null.
        unsafe {
            assert_eq!(Ui::copy_text(c"".as_ptr().cast(), UI_MAX_TEXT).unwrap(), "");
            assert_eq!(
                Ui::copy_text(std::ptr::null(), UI_MAX_TEXT),
                Err(Error::Unavailable)
            );
            assert_eq!(
                Ui::copy_text(c"\xff".as_ptr().cast(), UI_MAX_TEXT),
                Err(Error::Unavailable)
            );
            let text = c"é!";
            assert_eq!(Ui::copy_text(text.as_ptr().cast(), 3).unwrap(), "é!");
            assert_eq!(Ui::copy_text(text.as_ptr().cast(), 2), Err(Error::Capacity));
        }
    }
}
