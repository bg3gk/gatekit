//! Both the desktop and CLI validate the profile before accessing its library.
use super::*;
use crate::appcontainer::Container;

pub(super) fn acquire(name: &str, game: &Path) -> io::Result<(PathBuf, Container, fs::File)> {
    let (root, container) = profiles::open_player(name)?;
    let lease = profile::lock(&root)?;
    if profile::verify(&root)? != game || Container::reopen(&root)?.sid() != container.sid() {
        return Err(fail("This profile belongs to a different installation."));
    }
    Ok((root, container, lease))
}

pub struct Library {
    pub root: PathBuf,
    pub mods: PathBuf,
    pub state: PathBuf,
    pub saves: PathBuf,
    pub game: PathBuf,
    _view: Option<fs::File>,
    _lease: fs::File,
}

impl Library {
    pub fn open(name: &str, game: &Path) -> io::Result<Self> {
        let (root, container, lease) = acquire(name, game)?;
        // The renderer can outlive its launcher and the workspace lease.
        let (_, view) = profiles::lock_view(&root, container.base())?;
        let mods = directory(&root, "GateKitMods")?;
        let state = directory(&root.join("GateKit"), "Player")?;
        packages::recover(&mods)?;
        let saves = container
            .player()
            .join("PlayerProfiles/Public/Savegames/Story");
        Ok(Self {
            root,
            mods,
            state,
            saves,
            game: game.to_owned(),
            _view: view,
            _lease: lease,
        })
    }

    pub fn catalog(&self) -> io::Result<packages::Catalog> {
        packages::catalog(&self.mods, &self.state, BUILD)
    }
}
