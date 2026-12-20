//! Recover interrupted slot moves under the profile lease. Current runs
//! pass the selected name directly and never create a parked directory.
use crate::{fail, move_new, validate_tree};
use std::{fs, io, path::Path};

pub(crate) fn restore_private(player: &Path) -> io::Result<()> {
    restore_slots(
        &player.join(".gatekit-parked"),
        &player.join("PlayerProfiles/Public/Savegames/Story"),
    )
}

fn restore_slots(parked: &Path, story: &Path) -> io::Result<()> {
    if !parked.try_exists()? {
        return Ok(());
    }
    validate_tree(parked, true)?;
    let destination = crate::profile::resolve(story)?;
    for item in fs::read_dir(parked)? {
        let slot = item?;
        let path = slot.path();
        if !slot.file_type()?.is_dir() {
            return Err(fail("Unexpected file in parked save directory"));
        }
        let target = destination.join(slot.file_name());
        move_new(&path, &target).map_err(|e| {
            fail(&format!(
                "Cannot restore {} to {}. Preserved both locations: {e}",
                path.display(),
                target.display()
            ))
        })?;
    }
    fs::remove_dir(parked)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_recovers_after_interruption_and_never_replaces_a_new_slot() -> io::Result<()> {
        let root =
            std::env::temp_dir().join(format!("gatekit-selection-{}", crate::profile::unique()?));
        let source = root.join("install");
        fs::create_dir_all(source.join("bin"))?;
        for exe in ["bg3_dx11.exe", "bg3.exe"] {
            fs::write(source.join("bin").join(exe), exe)?;
        }
        let workspace = root.join("named");
        crate::profile::create_workspace(&source, &workspace)?;
        let player = crate::appcontainer::Container::open(&workspace)?.player();
        let dir = player.join("PlayerProfiles/Public/Savegames/Story");
        for name in ["Astarion Ω", "other"] {
            fs::create_dir_all(dir.join(name))?;
            fs::write(dir.join(name).join("test.lsv"), name)?;
        }
        let parked = player.join(".gatekit-parked");
        fs::create_dir(&parked)?;
        fs::rename(dir.join("other"), parked.join("other"))?;
        fs::create_dir(dir.join("other"))?;
        fs::write(dir.join("other/test.lsv"), "new")?;
        assert!(crate::profiles::Access::lock(&workspace).is_err());
        assert_eq!(fs::read_to_string(dir.join("other/test.lsv"))?, "new");
        fs::rename(dir.join("other"), dir.join("new"))?;
        drop(crate::profiles::Access::lock(&workspace)?);
        assert_eq!(fs::read_to_string(dir.join("other/test.lsv"))?, "other");
        fs::remove_dir_all(root)
    }
}
