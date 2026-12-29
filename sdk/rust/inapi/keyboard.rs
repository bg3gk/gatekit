//! The same recipient observation for native and asynchronous clients.
use super::*;
use crate::INAPI_KEYBOARD_READ;

crate::__gatekit_record! {
    /// A keyboard recipient. World zero denotes the menu. The local UI
    /// player is independent of the party user. Keep the entire observation.
    KeyboardState {
        session:u64, world:u64, device:u64, revision:u64, local:u32, page:u8,
        /// Zero-padded UTF-8 widget name. See [KeyboardState::surface_name].
        surface:[u8;64],
        /// Opaque identity of the focused visual, or zero without element focus.
        focus:u64
    }
}
impl Reply for KeyboardState {
    fn valid(&self) -> bool {
        self.session != 0
            && self.device != 0
            && self.revision != 0
            && (self.world != 0 || self.local == 0)
            && self
                .surface_name()
                .is_ok_and(|name| self.page == Self::page_for(self.world, name))
    }
}
/// Keyboard routing surface on the single local client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardPage {
    MainMenu,
    LoadGame,
    Gameplay,
    SplashScreen,
    /// A live widget identified by [KeyboardState::surface_name].
    Widget,
}
pub(super) fn surface_name(surface: &[u8; 64]) -> Result<&str, Error> {
    let end = surface
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(surface.len());
    if end == 0 || surface[end..].iter().any(|&b| b != 0) {
        return Err(Error::Invalid);
    }
    std::str::from_utf8(&surface[..end]).map_err(|_| Error::Invalid)
}
impl KeyboardState {
    /// Read the observed widget name. Names alone never authorize input.
    pub fn surface_name(&self) -> Result<&str, Error> {
        surface_name(&self.surface)
    }

    #[doc(hidden)]
    pub fn page_for(world: u64, name: &str) -> u8 {
        match (world, name) {
            (0, "MainMenu") => 1,
            (0, "LoadGame") => 2,
            (1.., "HotBar") => 3,
            (0, "SplashScreen") => 4,
            _ => 5,
        }
    }
    /// Decode a supported recipient. Reject unknown wire values.
    pub fn recipient(&self) -> Result<KeyboardPage, Error> {
        if !self.valid() {
            return Err(Error::Invalid);
        }
        Ok(match self.page {
            1 => KeyboardPage::MainMenu,
            2 => KeyboardPage::LoadGame,
            4 => KeyboardPage::SplashScreen,
            3 => KeyboardPage::Gameplay,
            _ => KeyboardPage::Widget,
        })
    }
}

query! {
    @emit INPUT_KEYBOARD, Input::keyboard(&self) -> KeyboardState {
        read(self.0, INAPI_KEYBOARD_READ, &[])
    }
    "inapi.input.keyboard", "query", &[], KeyboardState,
    "Read the current keyboard recipient without sending a key.",
    r#"let state = game.input().keyboard()?;
client.log(&format!("{:?}", state.recipient()?));"#,
    steam_platform!(),
    "One offline keyboard player. Installed Wasm mods can use session_task! in the menu and in a world. An open Console can prevent game input.",
    "Session, world, device, local player, focus identity, widget name and observation revision. Page 1 is MainMenu, 2 LoadGame, 3 gameplay, 4 SplashScreen and 5 another widget. Shared menus have world and local zero. Keep the whole row for inapi.input.keyboard.send.",
    "Busy means no sample or device yet. Collect a pending native read again. Unavailable means no verified recipient. Ambiguous means conflicting recipients.",
    "inapi.input.keyboard",
    guest: KeyboardState {
        let bytes = self.0.request(INAPI_KEYBOARD_READ, &[]).await?;
        decode(&bytes)
    },
    script: r#"let state = game.input().keyboard().await?;
emit(format!("{:?}", state.recipient()?));"#
}
