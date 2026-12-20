//! Optional two-volume version of the synthetic launch-lease fixture.
use super::{Fixture, independent_profiles, target};
use gatekit_game::{player, profile, profiles};
use std::{env, fs, io, io::Write, path::Path};

#[test]
#[ignore = "set GATEKIT_ALTERNATE_VOLUME_ROOT to a new test folder on another fixed NTFS volume"]
fn independent_drives() -> io::Result<()> {
    let path = env::var("GATEKIT_ALTERNATE_VOLUME_ROOT").map_err(io::Error::other)?;
    if !Path::new(&path).is_absolute() {
        return Err(io::Error::other("Expected an absolute test folder"));
    }
    let path = profiles::named(&path)?;
    let source = profiles::local_volume(&target()?)?;
    let destination = profiles::local_volume(&path)?;
    let parent = profile::resolve(path.parent().unwrap())?;
    let root = parent.join(path.file_name().unwrap());
    if source == destination || profiles::local_volume(&parent)? != destination {
        return Err(io::Error::other("Choose a separate physical drive path"));
    }
    let _parents = player::hold_route(&parent)?;
    // Exclusive reservation. No file is opened in an existing folder.
    fs::create_dir(&root)?;
    let route = player::hold_route(&root)?;
    let marker = root.join("owner.txt");
    let owner = format!("GateKit independent_drives {}", profile::unique()?);
    let mut record = fs::File::create_new(&marker)?;
    record.write_all(owner.as_bytes())?;
    record.sync_all()?;
    drop(record);
    println!(
        "Reserved {} for {owner}. {source} -> {destination}",
        root.display()
    );
    let result = std::panic::catch_unwind(|| independent_profiles(&Fixture::new()?, &root));
    if profiles::local_volume(&root)? != destination || fs::read_to_string(&marker)? != owner {
        return Err(io::Error::other("Test volume or owner changed"));
    }
    drop(route);
    Fixture::remove_test_tree(&root, &parent)?;
    assert!(!root.try_exists()?);
    println!("Released {}", root.display());
    match result {
        Ok(status) => status,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
