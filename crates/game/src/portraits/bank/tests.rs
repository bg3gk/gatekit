use super::*;
use crate::content::tests::pack;

const CHOICE: &str = "12345678-1234-4444-8888-123456789abc";
const HEAD: &str = "12345678-1234-4444-8888-123456789def";

fn head(name: &str, mesh: &[u8]) -> Vec<u8> {
    let xml = format!(
        r#"<save><node id="Resource">
    <attribute id="ID" value="{HEAD}"/>
    <attribute id="Name" value="{name}"/>
    <attribute id="SourceFile" value="Generated/Public/Character.GR2"/>
    </node></save>"#
    );
    pack(&[
        ("Public/Faces/Content/heads.lsx", xml.as_bytes()),
        ("Generated/Public/character.gr2", mesh),
    ])
}

#[test]
fn an_overridden_shader_uses_the_mod_node_limit() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe
        .parent()
        .unwrap()
        .join(format!("portrait-shader-{}", crate::profile::unique()?));
    fs::create_dir(&root)?;
    let path = "Public/Engine/Materials/char_skin_head_v3.lsf";
    let mut bytes = vec![0; 64];
    bytes[..8].copy_from_slice(b"LSOF\x07\0\0\0");
    let names = b"\x01\0\0\0\x01\0\x01\0X";
    bytes[16..20].copy_from_slice(&(names.len() as u32).to_le_bytes());
    bytes[32..36].copy_from_slice(&(32769u32 * 12).to_le_bytes());
    bytes.extend_from_slice(names);
    for _ in 0..32769 {
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&u64::MAX.to_le_bytes());
    }
    let pak = pack(&[(path, &bytes)]);
    fs::write(root.join("Assets.pak"), &pak)?;
    let mut catalog = Catalog::open(&root, &[])?;
    assert_eq!(catalog.assets().shader(path)?.len(), 32769);
    let custom = root.join("override.pak");
    fs::write(&custom, pak)?;
    catalog.refresh(&[custom])?;
    assert!(catalog.assets().shader(path).is_err());
    drop(catalog);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn selected_head_and_visual_share_one_ordered_snapshot() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe
        .parent()
        .unwrap()
        .join(format!("portrait-bank-{}", crate::profile::unique()?));
    fs::create_dir(&root)?;
    let choice = root.join("choice.pak");
    let faces = root.join("faces.pak");
    let overwrite = root.join("override.pak");
    let xml = format!(
        r#"<save><node id="CharacterCreationAppearanceVisual">
    <attribute id="UUID" value="{CHOICE}"/>
    <attribute id="SlotName" value="Head"/>
    <attribute id="VisualResource" value="{HEAD}"/>
    </node></save>"#
    );
    fs::write(
        &choice,
        pack(&[(
            "Public/Creator/CharacterCreation/choices.lsx",
            xml.as_bytes(),
        )]),
    )?;
    fs::write(&faces, head("Face", b"one"))?;
    fs::write(&overwrite, head("Another", b"two"))?;
    let mut mods = vec![choice];
    let mut c = Catalog::open(&root, &mods)?;
    assert_eq!(c.cc(CHOICE).unwrap()["VisualResource"], HEAD);
    assert!(!c.items.contains_key(HEAD));
    let incomplete = c.digest().to_owned();
    mods.push(faces.clone());
    c.refresh(&mods)?;
    let resolved = c.digest().to_owned();
    assert_ne!(resolved, incomplete);
    let source = c.items[HEAD].a["SourceFile"].clone();
    assert_eq!(c.read(&source)?.1, b"one");
    mods.push(overwrite);
    c.refresh(&mods)?;
    assert_eq!(c.items[HEAD].a["Name"], "Another");
    assert_eq!(c.read(&source)?.1, b"two");
    mods.swap(1, 2);
    c.refresh(&mods)?;
    assert_eq!(c.read(&source)?.1, b"one");
    mods.remove(1);
    c.refresh(&mods)?;
    assert_eq!(c.digest(), resolved);
    drop(c);
    fs::write(&faces, head("Face", b"new"))?;
    let mut c = Catalog::open(&root, &mods)?;
    assert_ne!(c.digest(), resolved);
    assert_eq!(c.read(&source)?.1, b"new");
    c.refresh(&mods[..1])?;
    assert_eq!(c.digest(), incomplete);
    assert!(!c.items.contains_key(HEAD));
    assert!(c.read(&source).is_err());
    drop(c);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}
