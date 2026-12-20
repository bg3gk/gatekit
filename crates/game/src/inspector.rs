//! Discover the selected profile's active inspector and retire idle descriptors.
use crate::{launch, profiles};
pub use gatekit_session::inspector::{Channel, Client, Identity};
use gatekit_session::{
    hold_route,
    inspector::{descriptor_identity, descriptor_name},
    inspector_profile_id,
};
use std::{fs, io, path::Path};

pub fn connect(profile_name: &str, channel: Channel) -> io::Result<Client> {
    let root = profiles::open(profile_name)?;
    let profile_id = inspector_profile_id(&root)?;
    let workspace = profiles::view(&root)?;
    let _route = hold_route(&workspace)?;
    let target = launch::inspector_target(&workspace, profile_id)?;
    Client::open(&workspace, channel, &target)
}

/// Called before spawn while the workspace and view are idle and leased.
/// Only retire a private descriptor whose contents identify its exact path.
pub(crate) fn retire(state: &Path, profile: &str) -> io::Result<()> {
    for item in fs::read_dir(state)? {
        let path = item?.path();
        let Some((channel, session)) = descriptor_name(&path) else {
            continue;
        };
        let Some(file) = profiles::closed_artifact(&path) else {
            continue;
        };
        let Ok((recorded, id)) = descriptor_identity(&file) else {
            continue;
        };
        if recorded == channel && id.session == session && id.profile == profile {
            profiles::remove_artifact(file)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_session::{
        BUILD,
        inspector::{Server, Wake},
    };
    use std::{fs::File, io::Write};

    #[test]
    fn recovery_preserves_ambiguous_and_linked_channels() -> io::Result<()> {
        let state = std::env::current_exe()?
            .with_file_name(format!("recovery-{}", crate::profile::unique()?));
        fs::create_dir(&state)?;
        let token = "a".repeat(32);
        let path = state.join(format!("{token}.composition"));
        let other = state.join(format!("{}.composition", "b".repeat(32)));
        let mismatch = state.join(format!("{token}.developer"));
        let identity =
            Identity::current("test".into(), token, String::new(), "dx11".into(), BUILD)?;
        let wake = Wake::new()?;
        let server = Server::open(&state, &identity, &wake, Channel::Composition)?;
        retire(&state, "test")?;
        let data = fs::read(&path)?;
        drop(server);
        File::create_new(&path)?.write_all(&data)?;
        fs::write(&other, &data)?;
        fs::write(&mismatch, &data)?;
        retire(&state, "another-profile")?;
        let alias = state.join("alias");
        fs::hard_link(&path, &alias)?;
        retire(&state, "test")?;
        assert!(path.exists());
        fs::remove_file(alias)?;
        let writer = File::options().write(true).open(&path)?;
        retire(&state, "test")?;
        drop(writer);
        assert!(path.exists());
        retire(&state, "test")?;
        assert!(!path.exists());
        for preserved in [other, mismatch] {
            assert_eq!(fs::read(&preserved)?, data);
            fs::remove_file(preserved)?;
        }
        fs::remove_dir(state)
    }
}
