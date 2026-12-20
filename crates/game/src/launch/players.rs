//! BG3 may switch a concurrent instance to Debug_Client_Profile_N. These
//! temporary aliases are private to this one Home. No save files are cloned.
use crate::{checked, fail, profile, project::PLAYER};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) struct Players(PathBuf);

fn names(count: u32) -> impl Iterator<Item = String> {
    (1..=count).map(|n| format!("Debug_Client_Profile_{n}"))
}

pub(crate) fn recover(root: &Path) -> io::Result<()> {
    let mark = root.join("GateKit/private-players");
    if !mark.try_exists()? {
        return Ok(());
    }
    crate::validate_writable_file(&mark)?;
    let dir = profile::resolve(&root.join(PLAYER).join("PlayerProfiles"))?;
    let public = dir.join("Public");
    checked(&public)?;
    let marker = fs::read(&mark)?;
    let count = u32::from_le_bytes(
        marker
            .try_into()
            .map_err(|_| fail("Invalid player mapping record"))?,
    );
    // Recovery is bounded by the directory contents, even for a corrupt count.
    for entry in fs::read_dir(&dir)? {
        let link = entry?.path();
        let Some(name) = link.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(index) = name
            .strip_prefix("Debug_Client_Profile_")
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if !(1..=count).contains(&index) || name != format!("Debug_Client_Profile_{index}") {
            continue;
        }
        match fs::symlink_metadata(&link) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        if !junction::exists(&link)? || !same_file::is_same_file(&link, &public)? {
            return Err(fail(
                "A private player mapping was replaced. Check PlayerProfiles.",
            ));
        }
        // RemoveDirectory on Windows detaches the junction in one operation.
        fs::remove_dir(link)?;
    }
    fs::remove_file(mark)
}

impl Drop for Players {
    fn drop(&mut self) {
        if !crate::process_job::can_restore() {
            return;
        }
        if let Err(e) = recover(&self.0) {
            eprintln!("Recover player profiles on next launch: {e}");
        }
    }
}

fn aliases(root: &Path, count: u32) -> io::Result<Players> {
    use std::io::Write;
    let dir = root.join(PLAYER).join("PlayerProfiles");
    let public = dir.join("Public");
    for name in names(count) {
        match fs::symlink_metadata(dir.join(&name)) {
            Ok(_) => {
                return Err(fail(&format!(
                    "Existing player profile {name}. Use a separate profile for parallel play."
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut mark = fs::File::create_new(root.join("GateKit/private-players"))?;
    mark.write_all(&count.to_le_bytes())?;
    mark.sync_all()?;
    drop(mark);
    let guard = Players(root.to_owned());
    for name in names(count) {
        let link = dir.join(name);
        junction::create(&public, &link)?;
        if !same_file::is_same_file(&link, &public)? {
            return Err(fail("Invalid private player mapping"));
        }
    }
    Ok(guard)
}

pub(crate) fn clear_mod_marker(player: &Path) -> io::Result<()> {
    // A stale empty marker makes the engine ignore selected mods and stay in
    // the title screen. Preserve any unexpected contents and incident files.
    let marker = player.join("ModCrashSanityCheck");
    if marker.try_exists()? {
        if !checked(&marker)?.is_dir() || fs::read_dir(&marker)?.next().is_some() {
            return Err(fail(
                "Check the private ModCrashSanityCheck folder; unexpected contents preserved",
            ));
        }
        fs::remove_dir(marker)?;
    }
    Ok(())
}

pub(crate) fn prepare(root: &Path) -> io::Result<Option<Players>> {
    clear_mod_marker(&root.join(PLAYER))?;
    let running = crate::cloud_guard::game_count()?;
    if running > 0 {
        return aliases(root, running + 1).map(Some);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_empty_mod_crash_marker_can_be_cleared() -> io::Result<()> {
        let player = std::env::temp_dir().join(format!("gatekit-marker-{}", profile::unique()?));
        fs::create_dir(&player)?;
        let marker = player.join("ModCrashSanityCheck");
        clear_mod_marker(&player)?;
        assert!(!marker.exists());
        fs::create_dir(&marker)?;
        let report = marker.join("report.txt");
        fs::write(&report, b"preserve")?;
        assert!(clear_mod_marker(&player).is_err());
        assert_eq!(fs::read(&report)?, b"preserve");
        fs::remove_file(&report)?;
        clear_mod_marker(&player)?;
        fs::remove_dir(player)
    }

    #[test]
    fn parallel_players_share_one_private_save_and_recover() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("gatekit-player-{}", profile::unique()?));
        let dir = root.join(PLAYER).join("PlayerProfiles");
        let public = dir.join("Public");
        fs::create_dir_all(&public)?;
        fs::create_dir(root.join("GateKit"))?;
        let guard = aliases(&root, 6)?;
        assert!(same_file::is_same_file(
            dir.join("Debug_Client_Profile_6"),
            &public
        )?);
        fs::write(dir.join("Debug_Client_Profile_1/save.lsv"), b"save")?;
        assert_eq!(fs::read(public.join("save.lsv"))?, b"save");
        drop(guard);
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        std::mem::forget(aliases(&root, 6)?);
        recover(&root)?;
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        fs::create_dir(dir.join("Debug_Client_Profile_1"))?;
        assert!(aliases(&root, 2).is_err());
        assert_eq!(fs::read(public.join("save.lsv"))?, b"save");
        fs::remove_dir_all(root)
    }
}
