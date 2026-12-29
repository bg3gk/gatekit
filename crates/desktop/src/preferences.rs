use super::*;
use gatekit_manager::desktop::Appearance;
use windows::UI::Shell::{ITaskbarManagerDesktopAppSupportStatics, TaskbarManager};

#[derive(Clone)]
pub enum Setting {
    Appearance(Appearance),
    Language(String),
    HexColor,
    Dismiss,
    Shortcut,
    Pin,
}

fn hex_color(input: &str) -> Option<u32> {
    let raw = input.trim();
    let digits = raw.strip_prefix('#').unwrap_or(raw);
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

async fn pin_taskbar() -> windows::core::Result<&'static str> {
    if needs_pin_token() {
        return Ok(MANUAL_PIN);
    }
    windows::core::factory::<TaskbarManager, ITaskbarManagerDesktopAppSupportStatics>()?;
    let manager = TaskbarManager::GetDefault()?;
    if !manager.IsSupported()? || !manager.IsPinningAllowed()? {
        return Ok(MANUAL_PIN);
    }
    if manager.IsCurrentAppPinnedAsync()?.await? {
        return Ok("shortcut.already");
    }
    if manager.RequestPinCurrentAppAsync()?.await? {
        Ok("shortcut.pinned")
    } else {
        Ok(MANUAL_PIN)
    }
}

// Windows versions with limited access pinning require an application token.
// Follow Microsoft's TaskbarManager capability probe and use the shell UI there.
fn needs_pin_token() -> bool {
    use windows_sys::{Win32::System::Registry::*, core::w};
    let mut flag = 0u32;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(
                "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModel\\LimitedAccessFeatures\\com.microsoft.windows.taskbar.pin"
            ),
            w!("4096B239A7295B635C090E647E867B5707DA6AB6CB78340B01FE4E0C8F4953D4"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut flag).cast(),
            &mut size,
        )
    };
    status == 0 && flag != 0
}

const MANUAL_PIN: &str = "shortcut.manual";

impl Desktop {
    fn persist_preferences(&mut self) {
        if self.instance.is_none() {
            return;
        }
        if !self.preferences_valid {
            self.fail(tr("errors.settings"));
        } else if let Err(e) = self.preferences.save() {
            self.fail(message("errors.persist", json!({"error":e.to_string()})))
        }
    }
    pub fn before_close(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() || self.shortcut_pending {
            return false;
        }
        if self.captures.busy() {
            self.fail(tr("capture.wait"));
            cx.notify();
            return false;
        }
        if self.preferences_valid {
            // During initial discovery and moves, profile_id may still be a
            // pending lookup. Only record known IDs or a confirmed deselection.
            let resolved = self.profile_id.is_empty() || !self.profile().is_null();
            let changed = resolved && self.preferences.last_profile != self.profile_id;
            if changed || !self.preferences.shortcuts_offered {
                if changed {
                    self.preferences.last_profile.clone_from(&self.profile_id);
                }
                self.preferences.shortcuts_offered = true;
                if self.instance.is_some()
                    && let Err(e) = self.preferences.save()
                {
                    self.fail(message("errors.exit", json!({"error":e.to_string()})));
                    cx.notify();
                    return false;
                }
            }
        }
        if let Some(instance) = &self.instance {
            instance.withdraw();
        }
        self.artwork.clear(cx);
        true
    }
    pub fn reload_preferences(&mut self, cx: &mut Context<Self>) {
        if self.instance.is_none() {
            return;
        }
        let loaded = match Preferences::load() {
            Ok(data) => data,
            Err(e) => {
                self.preferences_valid = false;
                self.fail(e);
                cx.notify();
                return;
            }
        };
        self.preferences_valid = true;
        if self.preferences == loaded {
            return;
        }
        let old = self.preferences.appearance;
        if loaded.locale != self.preferences.locale && !self.switch_locale(&loaded.locale, cx) {
            return;
        }
        self.preferences = loaded;
        self.refresh_appearance(old, cx);
    }
    pub fn switch_locale(&mut self, locale: &str, cx: &mut Context<Self>) -> bool {
        let messages = match i18n::prepare(locale, self.instance.is_some()) {
            Ok(messages) => messages,
            Err(error) => {
                self.fail(message("errors.locale", json!({"error":error.to_string()})));
                cx.notify();
                return false;
            }
        };
        // Mod cards are localized in the background. Keep the current frame
        // intact until both the chrome and the selected card can switch.
        let wait_for_cards = self.page == Page::Mods
            && !self.content.is_null()
            && messages.locale() != i18n::locale();
        self.pending_locale = Some(messages);
        if !wait_for_cards {
            self.activate_locale(cx);
        }
        true
    }

    pub fn activate_locale(&mut self, cx: &mut Context<Self>) {
        if let Some(messages) = self.pending_locale.take() {
            messages.activate();
            self.profiles_scroll.remeasure();
            cx.refresh_windows();
        }
    }

    fn refresh_appearance(&mut self, old: Appearance, cx: &mut Context<Self>) {
        if old.accent != self.preferences.appearance.accent {
            let v = format!("#{:06X}", self.preferences.appearance.accent);
            self.accent_field.update(cx, |f, c| f.set(v, c));
        }
        if old.scale != self.preferences.appearance.scale
            || old.font != self.preferences.appearance.font
        {
            self.profiles_scroll.remeasure();
        }
        cx.refresh_windows()
    }
    pub fn campaign_collapsed(&self, id: &str) -> bool {
        self.preferences
            .collapsed
            .get(&self.profile_id)
            .is_some_and(|ids| ids.contains(id))
    }
    pub fn toggle_campaign(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.profile_id.is_empty() {
            return;
        }
        let current = self
            .preferences
            .collapsed
            .entry(self.profile_id.clone())
            .or_default();
        if !current.remove(id) {
            current.insert(id.to_owned());
        }
        if current.is_empty() {
            self.preferences.collapsed.remove(&self.profile_id);
        }
        self.persist_preferences();
        cx.notify()
    }
    pub fn setting(&mut self, setting: Setting, _w: &mut Window, cx: &mut Context<Self>) {
        if self.instance.is_none() && matches!(setting, Setting::Shortcut | Setting::Pin) {
            self.fail(tr("errors.preview"));
            return;
        }
        let old = self.preferences.appearance;
        match setting {
            Setting::Language(tag) => {
                if !self.switch_locale(&tag, cx) {
                    return;
                }
                self.preferences.locale = tag;
                if self.page == Page::Mods {
                    self.refresh(false, cx);
                }
            }
            Setting::Appearance(new) => self.preferences.appearance = new,
            Setting::HexColor => {
                let Some(value) = hex_color(&self.accent_field.read(cx).text) else {
                    self.fail(tr("errors.color"));
                    return;
                };
                self.preferences.appearance.accent = value;
            }
            Setting::Dismiss => self.preferences.shortcuts_offered = true,
            Setting::Shortcut => {
                if self.shortcut_pending {
                    return;
                }
                self.shortcut_pending = true;
                let task = cx
                    .background_executor()
                    .spawn(async { gatekit_manager::desktop::manager_shortcut() });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |s, cx| {
                        s.shortcut_pending = false;
                        match result {
                            Ok(_) => s.message = tr("shortcut.created"),
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                                s.message = tr("shortcut.exists")
                            }
                            Err(e) => s.fail(e),
                        }
                        cx.notify()
                    });
                })
                .detach();
                return;
            }
            Setting::Pin => {
                if self.pin_pending {
                    return;
                }
                self.pin_pending = true;
                cx.spawn(async move |this, cx| {
                    let message = pin_taskbar().await.unwrap_or(MANUAL_PIN);
                    let _ = this.update(cx, |s, cx| {
                        s.pin_pending = false;
                        s.message = tr(message);
                        cx.notify()
                    });
                })
                .detach();
                return;
            }
        }
        self.persist_preferences();
        self.refresh_appearance(old, cx)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn custom_color_accepts_exact_rgb() {
        assert_eq!(hex_color(" #a78bfA "), Some(0xa78bfa));
        for invalid in ["-01234", "+01234", "00ff00ff", "abc", "#g45678"] {
            assert_eq!(hex_color(invalid), None);
        }
    }
}
