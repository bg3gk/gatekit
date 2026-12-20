use super::{fail, lsf::decode};
use std::io;
#[test]
#[ignore = "read-only identity check of GATEKIT_TEST_SAVE against GATEKIT_TEST_SAVE_SHA256"]
fn save_revision_identity() -> io::Result<()> {
    use super::{
        saves::{Snapshot, metadata},
        slots::archive_path,
    };
    use std::path::PathBuf;
    let file = PathBuf::from(
        std::env::var_os("GATEKIT_TEST_SAVE")
            .ok_or_else(|| fail("Set GATEKIT_TEST_SAVE to an isolated LSV copy"))?,
    );
    let expected = std::env::var("GATEKIT_TEST_SAVE_SHA256").map_err(io::Error::other)?;
    let file = crate::profile::resolve(&file)?;
    let folder = file
        .parent()
        .ok_or_else(|| fail("Missing slot directory"))?;
    if archive_path(folder)? != file {
        return Err(fail("Expected the exact slot archive path"));
    }
    let mut snapshot = Snapshot::open(folder)?;
    let sha = crate::digest(&file)?;
    if !sha.eq_ignore_ascii_case(&expected) {
        return Err(fail("Save does not match the expected revision"));
    }
    let tree = decode(&snapshot.archive.read("meta.lsf")?)?;
    let meta = metadata(&tree)?;
    let field = |name: &str| {
        meta.get(name)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| fail(&format!("Missing save metadata field {name}")))
    };
    let campaign = field("GameSessionID")?;
    let game = field("GameID")?;
    if !super::valid_uuid(campaign) {
        return Err(fail("Invalid campaign UUID"));
    }
    if let Some(story) = folder.parent()
        && story.ends_with("PlayerProfiles/Public/Savegames/Story")
    {
        let player = story.ancestors().nth(4).unwrap();
        let source = super::SaveSource::new(player)?;
        let slot = folder.file_name().and_then(|s| s.to_str()).unwrap();
        let revision =
            source.revision(slot, field("SaveTime")?.parse().map_err(io::Error::other)?)?;
        assert_eq!(campaign, &revision.campaign);
        assert_eq!(game, &revision.game);
        assert_eq!(
            sha,
            revision
                .digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        revision.confirm()?;
    }
    snapshot.confirm()?;
    println!(
        "{}",
        serde_json::json!({
            "sha256":sha, "GameID":game, "GameSessionID":campaign,
            "PreviousGameID":meta.get("PreviousGameID"), "SaveTime":meta.get("SaveTime"),
            "Level":meta.get("Level"), "SaveType":meta.get("SaveType"),
        })
    );
    Ok(())
}

#[test]
#[ignore = "supply a read-only BG3 test save and the GameSessionID decoded by LSLib"]
fn reference_save() -> io::Result<()> {
    let path =
        std::env::var_os("GATEKIT_TEST_SAVE").ok_or_else(|| fail("Missing GATEKIT_TEST_SAVE"))?;
    let mut archive = super::archive::Archive::open(std::path::Path::new(&path))?;
    let tree = decode(&archive.read("meta.lsf")?)?;
    let expected = std::env::var("GATEKIT_TEST_SESSION").map_err(io::Error::other)?;
    let id = tree
        .iter()
        .find_map(|n| n.attrs.get("GameSessionID"))
        .ok_or_else(|| fail("No GameSessionID"))?;
    let preview = super::saves::image(std::path::Path::new(&path))?;
    let image = image::load_from_memory(&preview).map_err(io::Error::other)?;
    assert!(image.width() > 0 && image.height() > 0);
    let modules = tree
        .iter()
        .filter(|n| n.name == "ModuleShortDesc")
        .collect::<Vec<_>>();
    assert!(modules.iter().any(|n| {
        n.attrs
            .get("UUID")
            .is_some_and(|id| super::modules::builtin(id))
    }));
    println!(
        "GameSessionID {id}, {} modules, {} × {} preview",
        modules.len(),
        image.width(),
        image.height()
    );
    assert_eq!(id, &expected);
    Ok(())
}
