use super::*;
use crate::{appcontainer::Container, profiles::Access};
use std::io::Write;

#[path = "library/native_packages/tests.rs"]
pub(crate) mod native_packages;

const FIRST: &str = "49f3fa90-6f58-4091-9a1b-80df6ecbad01";
const SECOND: &str = "49f3fa90-6f58-4091-9a1b-80df6ecbad02";
const A: &[u8] = include_bytes!("../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx");
const B: &[u8] = include_bytes!("../../fixtures/Research/Mods/GateKitResearch/meta.lsx");

fn install(root: &Path, path: &Path) -> io::Result<Value> {
    super::install(root, path, &|_| Ok(()))
}
fn deployment(root: &Path, settings: &Path) -> io::Result<library::Deployment> {
    super::deployment(root, settings, &[], &[])
}
fn remove(root: &Path, ids: &[String], confirm: bool) -> io::Result<Value> {
    super::remove(root, ids, confirm, &|_| Ok(()))
}
fn export(root: &Path, name: &str, path: &Path) -> io::Result<Value> {
    super::export(root, name, path, &|_| Ok(()))
}
fn list_saves(root: &Path) -> io::Result<Value> {
    super::list_saves(root, &|_| Ok(()))
}
fn delete(
    root: &Path,
    names: &[String],
    campaign: Option<&str>,
    confirm: Option<&str>,
) -> io::Result<Value> {
    super::delete(root, names, campaign, confirm, &|_| Ok(()))
}

pub(super) fn scratch_dir() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    profile::resolve(
        exe.parent()
            .ok_or_else(|| fail("Missing test output directory"))?,
    )
}

pub(crate) fn fixture(test: impl FnOnce(&Path, &Path, &Path) -> io::Result<()>) -> io::Result<()> {
    let scratch = scratch_dir()?;
    let parent = scratch.join(format!("content-{}", profile::unique()?));
    fs::create_dir(&parent)?;
    let game = parent.join("source");
    fs::create_dir_all(game.join("bin"))?;
    for name in ["bg3.exe", "bg3_dx11.exe"] {
        fs::write(game.join("bin").join(name), b"inert")?;
    }
    let a = parent.join("A");
    let b = parent.join("B");
    for root in [&a, &b] {
        profile::create_workspace(&game, root)?;
        Container::open(root)?;
    }
    let result = test(&parent, &a, &b);
    assert_eq!(profile::resolve(&parent)?.parent(), Some(scratch.as_path()));
    crate::validate_tree(&parent, true)?;
    fs::remove_dir_all(parent)?;
    result
}

pub(crate) fn pack(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut bytes = vec![0; 40];
    bytes[..8].copy_from_slice(b"LSPK\x12\0\0\0");
    bytes[38] = 1;
    let mut index = Vec::new();
    for (name, data) in members {
        let mut row = [0; 272];
        row[..name.len()].copy_from_slice(name.as_bytes());
        row[256..264].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
        row[264..268].copy_from_slice(&(data.len() as u32).to_le_bytes());
        index.extend_from_slice(&row);
        bytes.extend_from_slice(data);
    }
    let index = lz4_flex::block::compress(&index);
    let offset = bytes.len() as u64;
    bytes[8..16].copy_from_slice(&offset.to_le_bytes());
    bytes[16..20].copy_from_slice(&(index.len() as u32 + 8).to_le_bytes());
    bytes.extend_from_slice(&(members.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(index.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&index);
    bytes
}

#[test]
fn derived_pak_preserves_unrelated_entries_and_recomputes_the_checksum() -> io::Result<()> {
    use md5::{Digest, Md5};
    fixture(|dir, _, _| {
        let source = dir.join("input.pak");
        let output = dir.join("staged.pak");
        let path = "Mods/Test/Localization/Russian/Spell.xml";
        let mut original = pack(&[(path, b"old"), ("Mods/Test/meta.lsx", A)]);
        original[21] = 10;
        original[22..38].fill(1);
        fs::write(&source, &original)?;
        let mut archive = archive::Archive::open(&source)?;
        archive.derive(
            &mut fs::File::create(&output)?,
            &[(path.into(), b"new text".to_vec())].into(),
        )?;
        assert_eq!(fs::read(&source)?, original);
        let mut staged = archive::Archive::open(&output)?;
        assert_eq!(staged.read(path)?, b"new text");
        assert_eq!(staged.read("Mods/Test/meta.lsx")?, A);
        let bytes = fs::read(&output)?;
        assert_eq!(bytes[21], 10);
        let digest = Md5::new()
            .chain_update(b"new text")
            .chain_update(A)
            .finalize();
        let expected = digest.iter().map(|b| b.wrapping_add(1)).collect::<Vec<_>>();
        assert_eq!(&bytes[22..38], expected);
        Ok(())
    })
}

fn meta(campaign: &str, stamp: u32) -> Vec<u8> {
    document(
        "MetaData",
        &[
            ("GameSessionID", campaign.to_owned()),
            ("SaveTime", stamp.to_string()),
            ("LeaderName", "Tester".to_owned()),
            ("TimeStamp", "9410".to_owned()),
        ],
    )
}

fn document(name: &str, values: &[(&str, String)]) -> Vec<u8> {
    resource(name, values, None)
}

fn resource(name: &str, values: &[(&str, String)], modules: Option<&[u64]>) -> Vec<u8> {
    let mut symbols = vec![name];
    symbols.extend(values.iter().map(|(key, _)| *key));
    let start = symbols.len() as i32;
    if modules.is_some() {
        symbols.extend([
            "ModuleSettings",
            "Mods",
            "ModuleShortDesc",
            "UUID",
            "Version64",
            "Folder",
            "Name",
        ]);
    }
    let mut names = 1u32.to_le_bytes().to_vec();
    names.extend_from_slice(&(symbols.len() as u16).to_le_bytes());
    for key in symbols {
        names.extend_from_slice(&(key.len() as u16).to_le_bytes());
        names.extend_from_slice(key.as_bytes());
    }
    let mut nodes = Vec::new();
    let head = if values.is_empty() { -1 } else { 0 };
    for n in [0i32, -1, -1, -1, 0, 0, -1, head] {
        nodes.extend_from_slice(&n.to_le_bytes());
    }
    let mut attrs = Vec::new();
    let mut raw = Vec::new();
    for (i, (_, v)) in values.iter().enumerate() {
        let next = if i + 1 == values.len() {
            u32::MAX
        } else {
            i as u32 + 1
        };
        for n in [
            i as u32 + 1,
            ((v.len() as u32 + 1) << 6) | 23,
            next,
            raw.len() as u32,
        ] {
            attrs.extend_from_slice(&n.to_le_bytes());
        }
        raw.extend_from_slice(v.as_bytes());
        raw.push(0);
    }
    if let Some(versions) = modules {
        for n in [start, 1, -1, -1, start + 1, 2, -1, -1] {
            nodes.extend_from_slice(&n.to_le_bytes());
        }
        for (index, version) in versions.iter().enumerate() {
            let first = (attrs.len() / 16) as i32;
            for n in [start + 2, 3, -1, first] {
                nodes.extend_from_slice(&n.to_le_bytes());
            }
            let guid = [index as u8 + 1; 16];
            let version = version.to_le_bytes();
            let fields: [(u32, &[u8]); 4] = [
                (31, &guid),
                (32, &version),
                (23, b"Example\0"),
                (23, "Ω\tName\0".as_bytes()),
            ];
            for (field, (ty, bytes)) in fields.into_iter().enumerate() {
                let next = if field == 3 {
                    u32::MAX
                } else {
                    first as u32 + field as u32 + 1
                };
                for n in [
                    start as u32 + 3 + field as u32,
                    ((bytes.len() as u32) << 6) | ty,
                    next,
                    raw.len() as u32,
                ] {
                    attrs.extend_from_slice(&n.to_le_bytes());
                }
                raw.extend_from_slice(bytes);
            }
        }
    }
    let mut buf = vec![0; 64];
    buf[..8].copy_from_slice(b"LSOF\x07\0\0\0");
    buf[8..16].copy_from_slice(&0x0204_0000_0000_02bcu64.to_le_bytes());
    buf[60] = 1;
    for (i, part) in [(16, names), (32, nodes), (40, attrs), (48, raw)] {
        buf[i..i + 4].copy_from_slice(&(part.len() as u32).to_le_bytes());
        buf.extend_from_slice(&part);
    }
    buf
}

#[test]
fn installed_paks_and_player_order_are_reported_separately() -> io::Result<()> {
    use crate::mods::deployed;
    fixture(|scratch, root, other| {
        let data = Container::reopen(root)?.player();
        let example = data.join("Mods/Example.pak");
        fs::write(&example, b"test fixture")?;
        let report = deployed(root)?;
        assert_eq!(report["profile"], "A");
        assert_eq!(report["paks"][0]["file"], "Example.pak");
        assert_eq!(report["paks"][0]["bytes"], 12);
        assert_eq!(report["paks"][0]["sha256"], crate::digest(&example)?);
        assert!(report["players"][0]["settings"].is_null());
        assert_eq!(report["players"][0]["order"], json!([]));
        let settings = data.join("PlayerProfiles/Public/modsettings.lsx");
        fs::write(
            &settings,
            r#"<save><region id="ModuleSettings"><node id="root"><children><node id="Mods"><children><node id="ModuleShortDesc"><attribute id="UUID" value="d9582df8-6eef-a756-117f-965e22007ff6"/><attribute id="Name" value="Example"/></node></children></node></children></node></region></save>"#,
        )?;
        let report = deployed(root)?;
        assert_eq!(report["players"][0]["order"][0]["name"], "Example");
        let player = Container::reopen(other)?.player();
        fs::write(player.join("Mods/Container.pak"), b"test")?;
        let private = deployed(other)?;
        assert_eq!(private["profile"], "B");
        assert_eq!(private["player"], json!(player));
        assert_eq!(private["paks"].as_array().unwrap().len(), 1);
        assert_eq!(private["paks"][0]["file"], "Container.pak");
        assert!(private["players"][0]["settings"].is_null());
        let lock = profile::lock(root)?;
        assert!(deployed(root).is_err());
        drop(lock);
        let alias = scratch.join("alias");
        junction::create(root, &alias)?;
        let redirected = deployed(&alias);
        junction::delete(&alias)?;
        assert!(redirected.is_err());
        Ok(())
    })
}

#[test]
fn saved_modules_follow_the_exact_profile_slot_and_archive_revision() -> io::Result<()> {
    use crate::mods::save_modules;
    fixture(|scratch, root, other| {
        let slot = "Mémoires Ω";
        let player = Container::reopen(root)?.player();
        let story = player.join("PlayerProfiles/Public/Savegames/Story");
        let dir = story.join(slot);
        fs::create_dir(&dir)?;
        let path = dir.join("QuickSave_1.lsv");
        let write = |versions: &[u64]| {
            let meta = resource("MetaData", &[("SaveTime", "60".into())], Some(versions));
            fs::write(&path, pack(&[("meta.lsf", &meta)]))
        };
        write(&[1 << 53, (1 << 53) + 1, u64::MAX])?;
        let first = save_modules(root, slot)?;
        assert_eq!(first["sha256"], crate::digest(&path)?);
        let rows = first["modules"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["version64"], "9007199254740992");
        assert_eq!(rows[1]["version64"], "9007199254740993");
        assert_eq!(rows[2]["version64"], "18446744073709551615");
        assert_eq!(rows[0]["folder"], "Example");
        assert_eq!(rows[0]["name"], "Ω\tName");
        assert_eq!(rows[0]["uuid"], "01010101-0101-0101-0101-010101010101");
        let listed = list_saves(root)?;
        assert_eq!(
            listed["saves"][0]["modules"][1]["version64"],
            rows[1]["version64"]
        );
        assert_eq!(listed["saves"][0]["modules"][0]["status"], "missing");
        assert!(save_modules(other, slot).is_err());
        assert!(save_modules(root, "../other").is_err());
        let lock = profile::lock(root)?;
        assert!(save_modules(root, slot).is_err());
        drop(lock);
        let writer = fs::File::options().write(true).open(&path)?;
        assert!(save_modules(root, slot).is_err());
        drop(writer);
        let shared = scratch.join("shared.lsv");
        fs::hard_link(&path, &shared)?;
        let linked = save_modules(root, slot);
        fs::remove_file(shared)?;
        assert!(linked.is_err());
        let alias = story.join("Alias");
        junction::create(&dir, &alias)?;
        let redirected = save_modules(root, "Alias");
        junction::delete(&alias)?;
        assert!(redirected.is_err());
        let second = dir.join("ambiguous.LSV");
        fs::copy(&path, &second)?;
        assert!(save_modules(root, slot).is_err());
        fs::remove_file(second)?;
        write(&[])?;
        let empty = save_modules(root, slot)?;
        assert_eq!(empty["modules"], json!([]));
        assert_ne!(empty["sha256"], first["sha256"]);
        assert_eq!(empty["sha256"], crate::digest(&path)?);
        let absent = meta(FIRST, 30);
        fs::write(&path, pack(&[("meta.lsf", &absent)]))?;
        assert!(save_modules(root, slot).is_err());
        let listed = list_saves(root)?;
        assert!(listed["saves"][0]["modules"].is_null());
        assert_eq!(listed["saves"][0]["campaign"], FIRST);
        assert!(
            listed["saves"][0]["issues"][0]
                .as_str()
                .unwrap()
                .contains("module settings")
        );
        fs::write(&path, pack(&[("meta.lsf", &absent), ("META.LSF", &absent)]))?;
        assert!(save_modules(root, slot).is_err());
        Ok(())
    })
}

#[test]
fn compressed_members_and_truncated_tables() -> io::Result<()> {
    let data = b"data for a bounded resource";
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
    encoder.write_all(data)?;
    let mut frame = lz4_flex::frame::FrameEncoder::new(Vec::new());
    frame.write_all(data)?;
    for (i, buf, framed) in [
        (1, encoder.finish()?, false),
        (2, frame.finish()?, true),
        (2, lz4_flex::block::compress(data), false),
        (3, zstd::bulk::compress(data, 1)?, false),
    ] {
        assert_eq!(archive::decompress(&buf, data.len(), i, framed)?, data);
        assert!(archive::decompress(&buf, data.len() - 1, i, framed).is_err())
    }
    let bytes = meta(FIRST, 100);
    for n in 0..bytes.len() {
        assert!(lsf::decode(&bytes[..n]).is_err())
    }
    let mut corrupted = bytes.clone();
    corrupted[48..52].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(lsf::decode(&corrupted).is_err());
    let mut cyclic = bytes;
    let start = 64 + archive::u32le(&cyclic, 16)? as usize + 32;
    cyclic[start + 8..start + 12].fill(0);
    assert!(lsf::decode(&cyclic).is_err());
    Ok(())
}

#[test]
fn module_art_is_local_bounded_and_independent_of_activation() -> io::Result<()> {
    fixture(|parent, root, other| {
        let mut png = std::io::Cursor::new(Vec::new());
        let white = image::RgbaImage::from_pixel(16, 16, image::Rgba([255; 4]));
        white
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(io::Error::other)?;
        let pak = parent.join("Artwork.pak");
        fs::write(
            &pak,
            pack(&[
                ("Mods/A/meta.lsx", A),
                ("Mods/A/thumbnail.png", b"unreadable"),
                ("Mods/A/art/banner.png", png.get_ref()),
                ("Mods/B/meta.lsx", B),
                ("Mods/B/thumbnail.jpg", b"invalid"),
                ("Mods/C/thumbnail.png", png.get_ref()),
            ]),
        )?;
        install(root, &pak)?;
        let rows = list_mods(root)?;
        let modules = rows["mods"][0]["modules"].as_array().unwrap();
        let art = &modules[0]["artwork"];
        assert_eq!(art["member"], "Mods/A/art/banner.png");
        let path = Path::new(art["path"].as_str().unwrap());
        let frame = mod_artwork(root, path, art["member"].as_str(), true)?;
        assert_eq!(frame.dimensions(), (256, 96));
        assert_eq!(frame.get_pixel(0, 0)[3], 0);
        assert_eq!(frame.get_pixel(255, 0)[3], 255);
        assert!(mod_artwork(other, path, art["member"].as_str(), true).is_err());
        assert!(mod_artwork(root, path, modules[1]["artwork"]["member"].as_str(), true).is_err());
        assert!(list_mods(root)?["order"].as_array().unwrap().is_empty());
        let file = root.join("icon.png");
        fs::write(&file, png.get_ref())?;
        assert_eq!(
            mod_artwork(root, &file, None, false)?.dimensions(),
            (72, 72)
        );
        for (width, height) in [(1, 4096), (4096, 1), (4097, 1)] {
            let strip = image::RgbaImage::from_pixel(width, height, image::Rgba([255; 4]));
            strip.save(&file).map_err(io::Error::other)?;
            let result = mod_artwork(root, &file, None, true);
            if width > 4096 {
                assert!(result.is_err());
            } else {
                assert_eq!(result?.dimensions(), (256, 96));
            }
        }
        fs::File::create(&file)?.set_len((archive::MAX + 1) as u64)?;
        assert!(mod_artwork(root, &file, None, true).is_err());
        let art = root.join("Data/Mods/Example");
        fs::create_dir_all(&art)?;
        fs::write(art.join("Banner.webp"), png.get_ref())?;
        fs::write(art.join("thumbnail.jpg"), png.get_ref())?;
        let imported = artwork::loose(
            root,
            &[
                "Data/Mods/Example/thumbnail.jpg".into(),
                "Data/Mods/Example/Banner.webp".into(),
            ],
        )
        .unwrap();
        assert!(imported.path.ends_with("Data/Mods/Example/Banner.webp"));
        assert!(!imported.version_key.is_empty());
        Ok(())
    })
}

#[test]
fn manage_multi_module_pak_overrides_and_order() -> io::Result<()> {
    fixture(|parent, root, _| {
        let pak = parent.join("双 Ω.pak");
        let id = "双 Ω.pak".to_owned();
        fs::write(
            &pak,
            pack(&[("Mods/A/meta.lsx", A), ("Mods/B/meta.lsx", B)]),
        )?;
        let imported = install(root, &pak)?;
        assert!(
            imported["issues"][0]
                .as_str()
                .unwrap()
                .contains("only metadata")
        );
        assert_eq!(imported["modules"][0]["version"], "1.0.0.0");
        assert_eq!(imported["modules"][0]["author"], "GateKit");
        assert_eq!(imported["modules"].as_array().unwrap().len(), 2);
        assert_eq!(imported["enabled"], false);
        assert!(install(root, &pak).is_err());
        let rows = toggle(root, std::slice::from_ref(&id), true)?;
        assert_eq!(rows["order"], json!([FIRST, SECOND]));
        let current = [format!("bg3:{FIRST}"), format!("bg3:{SECOND}")];
        let swapped = [format!("bg3:{SECOND}"), format!("bg3:{FIRST}")];
        assert!(content_order(root, &swapped, &swapped).is_err());
        assert_eq!(list_mods(root)?["order"], rows["order"]);
        assert!(content_order(root, &[current[0].clone(), current[0].clone()], &current).is_err());
        content_order(root, &swapped, &current)?;
        let state = deployment(root, &parent.join("missing"))?;
        assert_eq!(state.files.len(), 1);
        let loaded = crate::mods::selected(state.settings.as_ref().unwrap())?;
        assert_eq!(loaded[1].0, SECOND);
        assert_eq!(loaded[2].0, FIRST);
        drop(state);
        assert_eq!(
            toggle(root, &[FIRST.into()], false)?["order"],
            json!([SECOND])
        );
        let duplicate = parent.join("Conflict.pak");
        fs::write(&duplicate, pack(&[("Mods/B/meta.lsx", B)]))?;
        install(root, &duplicate)?;
        assert!(toggle(root, &["Conflict.pak".into()], true).is_err());
        assert!(toggle(root, &[SECOND.into()], false).is_err());
        assert!(toggle(root, &[format!("Conflict.pak/{FIRST}")], true).is_err());
        assert_eq!(
            toggle(root, &[format!("{id}/{SECOND}")], false)?["order"],
            json!([])
        );
        assert_eq!(
            toggle(root, &[format!("{id}/{SECOND}")], true)?["order"],
            json!([SECOND])
        );
        let locked = Access::lock(root)?;
        assert!(!list_mods(root)?["mods"].as_array().unwrap().is_empty());
        assert!(remove(root, std::slice::from_ref(&id), true).is_err());
        drop(locked);
        remove(root, &[id, "Conflict.pak".into()], true)?;
        assert_eq!(list_mods(root)?["mods"], json!([]));
        assert!(
            deployment(root, &parent.join("missing"))?
                .settings
                .is_none()
        );
        let other = parent.join("Override.pak");
        fs::write(&other, pack(&[("Public/Other/file", b"inert")]))?;
        assert_eq!(install(root, &other)?["kind"], "override");
        let toggle_id = ["Override.pak".to_owned()];
        toggle(root, &toggle_id, true)?;
        assert_eq!(deployment(root, &parent.join("missing"))?.files.len(), 1);
        toggle(root, &toggle_id, false)?;
        assert!(deployment(root, &parent.join("missing"))?.files.is_empty());
        let bytes = fs::read(&other)?;
        for end in [0, 39, bytes.len() - 1] {
            fs::write(&other, &bytes[..end])?;
            assert!(archive::Archive::open(&other).is_err());
        }
        Ok(())
    })
}

#[test]
fn selecting_a_sibling_cannot_mount_a_second_provider() -> io::Result<()> {
    fixture(|parent, root, _| {
        let one = parent.join("One.pak");
        let two = parent.join("Two.pak");
        fs::write(&one, pack(&[("Mods/A/meta.lsx", A)]))?;
        fs::write(
            &two,
            pack(&[("Mods/A/meta.lsx", A), ("Mods/B/meta.lsx", B)]),
        )?;
        install(root, &one)?;
        install(root, &two)?;
        toggle(root, &["One.pak".into()], true)?;
        let error = toggle(root, &[format!("Two.pak/{SECOND}")], true)
            .unwrap_err()
            .to_string();
        assert!(error.contains(FIRST) && error.contains("One.pak") && error.contains("Two.pak"));
        remove(root, &["Two.pak".into()], true)?;
        assert_eq!(list_mods(root)?["order"], json!([FIRST]));
        let settings = parent.join("modsettings.lsx");
        fs::write(
            &settings,
            include_bytes!("../../fixtures/ModDev-modsettings.lsx"),
        )?;
        assert!(super::deployment(root, &settings, &[two], &[]).is_err());
        Ok(())
    })
}

#[test]
fn retired_project_module_is_not_kept_by_a_disabled_duplicate() -> io::Result<()> {
    fixture(|parent, root, _| {
        let player = Container::reopen(root)?.player();
        let settings = player.join("PlayerProfiles/Public/modsettings.lsx");
        let projected = player.join("Mods/Project.pak");
        let local = parent.join("Local.pak");
        let duplicate = parent.join("Duplicate.pak");
        fs::write(&duplicate, pack(&[("Mods/A/meta.lsx", A)]))?;
        fs::write(&local, pack(&[("Mods/B/meta.lsx", B)]))?;
        install(root, &duplicate)?;
        install(root, &local)?;
        fs::copy(&duplicate, &projected)?;
        fs::write(
            &settings,
            include_bytes!("../../fixtures/ModDev-modsettings.lsx"),
        )?;
        let combined = toggle(root, &["Local.pak".into()], true)?;
        assert_eq!(combined["order"], json!([FIRST, SECOND]));

        // The next deployment drops the project. Its UUID also belongs to
        // a disabled import and must disappear from the editable order.
        fs::remove_file(&projected)?;
        fs::remove_file(&settings)?;
        let retired = list_mods(root)?;
        assert_eq!(retired["order"], json!([SECOND]));
        assert_eq!(retired["issues"], json!([]));
        let current = [format!("bg3:{FIRST}"), format!("bg3:{SECOND}")];
        content_order(root, &current, &current)?;
        assert_eq!(list_mods(root)?["order"], json!([SECOND]));
        toggle(root, &["Local.pak".into()], false)?;
        assert_eq!(list_mods(root)?["order"], json!([]));
        assert!(deployment(root, &settings)?.settings.is_none());

        // A separate missing reference in the user's LSX is still reported.
        fs::write(
            &settings,
            include_bytes!("../../fixtures/ModDev-modsettings.lsx"),
        )?;
        let absent = list_mods(root)?;
        assert_eq!(absent["order"], json!([]));
        assert!(absent["issues"].to_string().contains(FIRST));
        Ok(())
    })
}

#[test]
fn manual_module_selection_and_import_warnings() -> io::Result<()> {
    fixture(|parent, root, _| {
        let player = Container::reopen(root)?.player();
        let manual = player.join("Mods/Manual.pak");
        fs::write(&manual, pack(&[("Mods/A/meta.lsx", A)]))?;
        let labels = [FIRST.to_owned()];
        toggle(root, &labels, true)?;
        let base = parent.join("missing");
        let state = super::deployment(root, &base, std::slice::from_ref(&manual), &[])?;
        assert!(state.files.is_empty());
        assert_eq!(
            crate::mods::selected(state.settings.as_deref().unwrap())?[1].0,
            FIRST
        );
        drop(state);
        let rels = format!(
            r#"<node id="Dependencies"><node id="ModuleShortDesc"><attribute id="UUID" value="{}"/></node></node><node id="Conflicts"><node id="ModuleShortDesc"><attribute id="UUID" value="{FIRST}"/></node></node>"#,
            "41f18580-f123-4816-9ac3-d84f3caf1203"
        );
        let data = std::str::from_utf8(B)
            .unwrap()
            .replace("</save>", &format!("{rels}</save>"));
        let archive = parent.join("Warnings.pak");
        fs::write(&archive, pack(&[("Mods/B/meta.lsx", data.as_bytes())]))?;
        install(root, &archive)?;
        let issues = toggle(root, &[SECOND.into()], true)?["mods"][0]["issues"].clone();
        assert!(issues.to_string().contains("Missing dependency"));
        assert!(issues.to_string().contains("Conflicts"));
        assert!(remove(root, &labels, true).is_err());
        let bad = parent.join("Bad.pak");
        let base_module = std::str::from_utf8(A)
            .unwrap()
            .replace(FIRST, "cb555efe-2d9e-131f-8195-a89329d218ea");
        fs::write(&bad, pack(&[("Mods/A/meta.lsx", base_module.as_bytes())]))?;
        install(root, &bad)?;
        assert!(toggle(root, &["Bad.pak".into()], true).is_err());
        list_mods(root)?;
        assert!(manual.try_exists()?);
        Ok(())
    })
}

#[test]
fn cancellation_preserves_selection_and_cleans_staged_imports() -> io::Result<()> {
    fixture(|parent, root, _| {
        let folder = parent.join("Bundle/Data/Public/One");
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("a.txt"), b"asset")?;
        fs::write(folder.join("b.txt"), b"other asset")?;
        let source = parent.join("Bundle");
        let cancelled = super::install(root, &source, &|s| {
            if s.starts_with("Importing") && s.contains("b.txt") {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        });
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
        let dir = root.join("GateKit/BG3Mods");
        assert!(!dir.join("pending.json").exists());
        assert!(!dir.join("Imports/Bundle").exists());
        assert_eq!(list_mods(root)?["mods"], json!([]));
        install(root, &source)?;
        let ids = ["Bundle".to_owned()];
        let cancelled = super::remove(
            root,
            &ids,
            true,
            &|_| Err(io::ErrorKind::Interrupted.into()),
        );
        assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(dir.join("Imports/Bundle/Data/Public/One/a.txt").exists());
        remove(root, &ids, true)?;
        Ok(())
    })
}

#[test]
fn loose_zip_and_modified_imports() -> io::Result<()> {
    fixture(|parent, root, _| {
        let path = parent.join("Example.zip");
        let make = |name: &str| -> io::Result<()> {
            let mut zip = zip::ZipWriter::new(fs::File::create(&path)?);
            zip.start_file(name, zip::write::SimpleFileOptions::default())?;
            zip.write_all(b"override")?;
            zip.finish()?;
            Ok(())
        };
        for name in [
            "../x",
            "bin/GateKitMedia.dll",
            "bin/steam_api64.dll",
            "bin/DWrite.dll",
        ] {
            make(name)?;
            assert!(install(root, &path).is_err(), "{name}");
        }
        let name = "Data/Public/Brand/Stats/one.txt";
        make(name)?;
        install(root, &path)?;
        let ids = ["Example.zip".into()];
        toggle(root, &ids, true)?;
        let deployed = deployment(root, &parent.join("missing"))?;
        let file = deployed.files[name].clone();
        assert_eq!(fs::read(&file)?, b"override");
        assert!(fs::write(&file, b"concurrent change").is_err());
        drop(deployed);
        fs::write(&file, b"manual change")?;
        assert!(deployment(root, &parent.join("missing")).is_err());
        assert!(remove(root, &ids, true).is_err());
        assert_eq!(fs::read(file)?, b"manual change");
        Ok(())
    })
}

#[test]
fn exact_save_revision_rejects_a_reused_slot_or_changed_archive() -> io::Result<()> {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    let player = profile::resolve(&target)?.join(format!("save-{}", profile::unique()?));
    fs::create_dir(&player)?;
    let result = (|| {
        let name = "Сохранение Ω";
        let slot = player
            .join("PlayerProfiles/Public/Savegames/Story")
            .join(name);
        fs::create_dir_all(&slot)?;
        let saves = SaveSource::new(&player)?;
        let archive = slot.join("Test.lsv");
        let data = document(
            "MetaData",
            &[
                ("GameID", SECOND.to_owned()),
                ("GameSessionID", FIRST.to_owned()),
                ("SaveTime", "42".to_owned()),
            ],
        );
        fs::write(&archive, pack(&[("meta.lsf", &data)]))?;
        let original = saves.revision(name, 42)?;
        assert_eq!(original.game, SECOND);
        assert_eq!(original.campaign, FIRST);
        original.confirm()?;
        assert!(saves.revision(name, 41).is_err());
        assert!(saves.revision("../Story", 42).is_err());
        fs::write(&archive, pack(&[("meta.lsf", &data), ("story", A)]))?;
        assert!(original.confirm().is_err());
        let replacement = saves.revision(name, 42)?;
        assert_ne!(replacement.digest, original.digest);
        fs::write(&archive, b"Damaged slot")?;
        assert!(saves.revision(name, 42).is_err());
        fs::remove_file(archive)?;
        assert!(replacement.confirm().is_err());
        assert!(saves.revision(name, 42).is_err());
        Ok(())
    })();
    fs::remove_dir_all(player)?;
    result
}

fn startup_config(value: &str) -> Vec<u8> {
    document(
        "ConfigEntry",
        &[
            ("MapKey", "ShowFirstTimeSetup".into()),
            ("Value", value.into()),
        ],
    )
}

#[test]
fn startup_selects_one_compatible_slot_without_moving_anything() -> io::Result<()> {
    fixture(|_, root, _| {
        let profile = Access::lock(root)?;
        let player = &profile.player;
        let story = player.join("PlayerProfiles/Public/Savegames/Story");
        fs::create_dir_all(&story)?;
        assert!(startup_slot(player, None).is_err());
        for (name, date) in [("Первый слот Ω", 10), ("Latest", 30), ("Middle", 20)] {
            let slot = story.join(name);
            fs::create_dir(&slot)?;
            fs::write(
                slot.join("game.lsv"),
                pack(&[("meta.lsf", &meta(FIRST, date))]),
            )?;
        }
        let config = player.join("PlayerProfiles/Public/config.lsf");
        for contents in [None, Some(meta(FIRST, 50)), Some(startup_config("1"))] {
            if let Some(bytes) = contents {
                fs::write(&config, bytes)?;
            }
            assert!(
                startup_slot(player, None)
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("--menu")
            );
        }
        fs::write(&config, startup_config("0"))?;
        let selected = startup_slot(player, None)?;
        assert!(fs::write(story.join("Latest/game.lsv"), b"stale").is_err());
        assert_eq!(selected.confirm(player, &[])?, "Latest");
        assert_eq!(
            startup_slot(player, Some("Первый слот Ω"))?.confirm(player, &[])?,
            "Первый слот Ω"
        );
        assert_eq!(entries(&story)?.len(), 3);
        assert!(!player.join(".gatekit-parked").exists());
        for bad in ["..", "Missing", "../other", "Middle/anything"] {
            assert!(startup_slot(player, Some(bad)).is_err());
        }
        let lsv = story.join("Latest/game.lsv");
        let mut invalid = meta(FIRST, 50);
        invalid[8..16].fill(0xff);
        fs::write(&lsv, pack(&[("meta.lsf", &invalid)]))?;
        assert!(startup_slot(player, None).is_err());
        fs::write(lsv, b"broken")?;
        let error = startup_slot(player, Some("Latest")).err().unwrap();
        assert!(error.to_string().contains("Latest is incomplete"));
        Ok(())
    })
}

#[test]
fn direct_save_requires_selected_pak_or_mounted_gkm_with_exact_version() -> io::Result<()> {
    fixture(|parent, root, _| {
        let player = Container::reopen(root)?.player();
        let public = player.join("PlayerProfiles/Public");
        let dir = public.join("Savegames/Story/Study");
        fs::create_dir(&dir)?;
        fs::write(public.join("config.lsf"), startup_config("0"))?;
        let settings = public.join("modsettings.lsx");
        let id = "01010101-0101-0101-0101-010101010101";
        let module = std::str::from_utf8(A).unwrap().replace(FIRST, id);
        let selected = include_str!("../../fixtures/ModDev-modsettings.lsx").replace(FIRST, id);
        let save = |version| {
            let meta = resource(
                "MetaData",
                &[("GameSessionID", FIRST.into()), ("SaveTime", "60".into())],
                Some(&[version]),
            );
            fs::write(dir.join("Study.lsv"), pack(&[("meta.lsf", &meta)]))
        };
        let confirm = |packages: &[crate::packages::Package]| {
            startup_slot(&player, Some("Study"))?.confirm(&player, packages)
        };
        save(36028797018963968)?;
        fs::write(&settings, &selected)?;
        let pak = player.join("Mods/Study.pak");
        fs::write(
            &pak,
            pack(&[("Mods/GateKitModDev/meta.lsx", module.as_bytes())]),
        )?;
        assert_eq!(confirm(&[])?, "Study");
        fs::remove_file(&pak)?;
        assert!(confirm(&[]).unwrap_err().to_string().contains("missing"));
        for (name, nested) in [("direct", false), ("nested", true)] {
            let package = native_packages::create(parent, root, name, module.as_bytes(), nested)?;
            let active = std::slice::from_ref(&package);
            assert_eq!(confirm(active)?, "Study");
            fs::write(
                &settings,
                include_bytes!("../../fixtures/ModDev-modsettings.lsx"),
            )?;
            assert!(
                confirm(active)
                    .unwrap_err()
                    .to_string()
                    .contains("disabled")
            );
            fs::write(&settings, &selected)?;
            save(36028797018963969)?;
            assert!(
                confirm(active)
                    .unwrap_err()
                    .to_string()
                    .contains("version mismatch")
            );
            save(36028797018963968)?;
        }
        Ok(())
    })
}

#[test]
fn browsing_during_a_lease_does_not_block_or_publish_replaced_slots() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    fixture(|_, root, other| {
        let access = Access::lock(root)?;
        let story = slots::story(&access)?;
        let name = "Mémoires Ω";
        let dir = story.join(name);
        fs::create_dir(&dir)?;
        let file = dir.join("QuickSave_1.lsv");
        let party=br#"{"Active Party":{"Characters":[{"Origin":"Generic","Level":3,"Classes":[{"Main":"Bard"}]},{"Origin":"Gale","Level":3,"Classes":[{"Main":"Wizard"}]}]}}"#;
        fs::write(
            &file,
            pack(&[("meta.lsf", &meta(FIRST, 10)), ("SaveInfo.json", party)]),
        )?;
        let mut webp = io::Cursor::new(Vec::new());
        image::RgbaImage::new(16, 16)
            .write_to(&mut webp, image::ImageFormat::WebP)
            .map_err(io::Error::other)?;
        let side = dir.join("QuickSave_1.WebP");
        fs::write(&side, webp.into_inner())?;
        let gate = root.join("GateKit");
        fs::create_dir_all(&gate)?;
        let _starting = profile::begin_launch(root)?;
        let saves = list_saves(root)?;
        let row = &saves["saves"][0];
        assert_eq!(row["slot"], name);
        assert_eq!(row["party"][0]["class"], "Bard");
        assert_eq!(row["party"][1]["origin"], "Gale");
        let version = row["version_key"].as_str().unwrap();
        assert_eq!(
            latest_save(root, &|_| Ok(()))?["saves"][0]["version_key"],
            version
        );
        let banner = save_artwork(root, name, version, SaveImage::Banner)?
            .image
            .unwrap();
        assert_eq!(banner.dimensions(), (256, 96));
        assert!(save_artwork(other, name, version, SaveImage::Banner).is_err());
        assert!(save_artwork(root, "..", version, SaveImage::Banner).is_err());
        assert!(!gate.join("Cache/Saves").exists());
        assert!(delete(root, &[name.into()], None, None).is_err());
        {
            let reading = saves::Snapshot::open(&dir)?;
            fs::write(&side, b"replacement")?;
            assert_eq!(
                reading.confirm().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert!(save_artwork(root, name, version, SaveImage::Preview).is_err());
            fs::rename(&file, dir.join("old.tmp"))?;
        }
        fs::write(&file, pack(&[("meta.lsf", &meta(SECOND, 30))]))?;
        let writing = fs::File::options().write(true).share_mode(0).open(&file)?;
        let pending = list_saves(root)?;
        assert_eq!(pending["saves"][0]["pending"], true);
        drop(writing);
        let next = list_saves(root)?;
        assert_eq!(next["saves"][0]["campaign"], SECOND);
        assert_ne!(next["saves"][0]["version_key"], version);
        fs::write(&file, b"invalid")?;
        let bad = list_saves(root)?;
        assert!(bad["saves"][0]["pending"].is_null());
        assert!(bad["saves"][0]["issues"][0].is_string());
        Ok(())
    })
}

#[test]
#[ignore = "Measure metadata reads for 1,000 synthetic slots"]
fn campaign_scale() -> io::Result<()> {
    fixture(|_, root, _| {
        let access = Access::lock(root)?;
        let story = slots::story(&access)?;
        drop(access);
        for index in 0..1000 {
            let dir = story.join(format!("QuickSave_{index}"));
            fs::create_dir(&dir)?;
            let campaign = if index % 2 == 0 { FIRST } else { SECOND };
            fs::write(
                dir.join("slot.lsv"),
                pack(&[("meta.lsf", &meta(campaign, index))]),
            )?;
        }
        let start = std::time::Instant::now();
        let data = latest_save(root, &|_| Ok(()))?;
        assert_eq!(data["saves"][0]["slot"], "QuickSave_999");
        let latest = start.elapsed();
        let start = std::time::Instant::now();
        let data = list_saves(root)?;
        assert_eq!(data["campaigns"][0]["id"], SECOND);
        assert_eq!(data["campaigns"][1]["slots"].as_array().unwrap().len(), 500);
        println!(
            "1,000 metadata-only slots. Latest {latest:?}, list {:?}",
            start.elapsed()
        );
        Ok(())
    })
}

#[test]
fn campaigns_transfers_preview_and_exact_confirmation() -> io::Result<()> {
    fixture(|parent, root, other| {
        let mut png = io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(12, 10)
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(io::Error::other)?;
        let source = parent.join("Source slots");
        fs::create_dir(&source)?;
        for (name, id, stamp) in [
            ("QuickSave_5", FIRST, 10),
            ("AutoSave_1", SECOND, 20),
            ("Branch Ω", FIRST, 30),
            ("Unknown", "", 40),
        ] {
            let slot = source.join(name);
            fs::create_dir(&slot)?;
            let lsv = slot.join(format!("{name}.lsv"));
            fs::write(
                &lsv,
                pack(&[
                    ("meta.lsf", &meta(id, stamp)),
                    ("Screenshot.png", png.get_ref()),
                ]),
            )?;
            import(root, &lsv, &|_| Ok(()))?;
        }
        let saves = {
            let _launch = Access::lock(root)?;
            let latest = super::latest_save(root, &|_| Ok(()))?;
            let saves = list_saves(root)?;
            assert_eq!(latest["saves"][0]["slot"], saves["saves"][0]["slot"]);
            saves
        };
        assert_eq!(saves["campaigns"].as_array().unwrap().len(), 2);
        assert_eq!(
            saves["campaigns"][0]["slots"],
            json!(["Branch Ω", "QuickSave_5"])
        );
        assert!(saves["saves"][0]["campaign"].is_null());
        assert_eq!(saves["saves"][1]["kind"], "manual");
        assert_eq!(saves["saves"][2]["kind"], "auto");
        assert_eq!(saves["saves"][3]["kind"], "quick");
        assert_eq!(saves["saves"][1]["play_time"], "1:00:50");
        let preview = preview(root, "Branch Ω", None)?;
        let path = Path::new(preview["path"].as_str().unwrap());
        assert!(path.is_file());
        let cache = path.parent().unwrap();
        for i in 0..22u8 {
            let name = format!("{:x}.png", Sha256::digest([i]));
            fs::write(cache.join(name), [i])?;
        }
        fs::write(cache.join("other.txt"), b"keep")?;
        super::preview(root, "Branch Ω", None)?;
        assert_eq!(entries(cache)?.len(), 17);
        assert!(cache.join("other.txt").exists());
        assert!(
            copy(root, "Branch Ω", other, &|name| {
                if name.starts_with("Copying ") {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                Ok(())
            })
            .is_err()
        );
        assert_eq!(list_saves(other)?["saves"], json!([]));
        copy(root, "Branch Ω", other, &|_| Ok(()))?;
        let output = parent.join("out");
        assert!(
            super::export(root, "Branch Ω", &output, &|_| Err(
                io::ErrorKind::Interrupted.into()
            ))
            .is_err()
        );
        assert!(!output.join("Branch Ω").exists());
        export(root, "Branch Ω", &output)?;
        assert!(export(root, "Branch Ω", &output).is_err());
        assert_eq!(list_saves(other)?["saves"].as_array().unwrap().len(), 1);
        let pending = delete(root, &[], Some(FIRST), None)?;
        assert_eq!(pending["slots"], json!(["Branch Ω", "QuickSave_5"]));
        let file = Path::new(saves["saves"][1]["path"].as_str().unwrap()).join("Branch Ω.lsv");
        let initial = fs::read(&file)?;
        fs::write(&file, pack(&[("meta.lsf", &meta(FIRST, 45))]))?;
        assert!(delete(root, &[], Some(FIRST), pending["token"].as_str()).is_err());
        assert!(file.exists());
        fs::write(&file, initial)?;
        assert!(
            delete(
                root,
                &["QuickSave_5".into()],
                None,
                pending["token"].as_str()
            )
            .is_err()
        );
        delete(root, &[], Some(FIRST), pending["token"].as_str())?;
        assert_eq!(list_saves(root)?["saves"].as_array().unwrap().len(), 2);
        assert_eq!(list_saves(other)?["saves"].as_array().unwrap().len(), 1);
        assert!(delete(root, &["..".into()], None, None).is_err());
        let unknown = PathBuf::from(saves["saves"][0]["path"].as_str().unwrap());
        fs::write(unknown.join("unrelated"), b"keep")?;
        assert!(delete(root, &["Unknown".into()], None, None).is_err());
        Ok(())
    })
}

fn write_storage_slot(file: &Path, payload: &[u8], meta: &[u8]) -> io::Result<()> {
    let mut globals = vec![0; 64];
    globals[..8].copy_from_slice(b"LSOF\x07\0\0\0");
    let symbols = b"\x01\0\0\0\x02\0\x07\0GateKit\x07\0Payload";
    let node = [0u32, 0, u32::MAX].map(u32::to_le_bytes);
    let attr = [1u32, (payload.len() as u32) << 6 | 25, 33].map(u32::to_le_bytes);
    for (offset, data) in [
        (16, symbols.as_slice()),
        (32, node.as_flattened()),
        (40, attr.as_flattened()),
        (48, payload),
    ] {
        globals[offset..offset + 4].copy_from_slice(&(data.len() as u32).to_le_bytes());
        globals.extend(data);
    }
    fs::write(
        file,
        pack(&[
            ("meta.lsf", meta),
            ("Globals.lsf", &globals),
            ("StorySave.bin", b"opaque"),
        ]),
    )
}

#[test]
fn restore_spell_choice_from_the_saved_pak_queue() -> io::Result<()> {
    use crate::{resources::stats, storage::restore::fixture as restore};
    use gatekit_packages::storage::{Decision, Envelope, Snapshot};

    fixture(|parent, root, _| {
        fs::create_dir_all(parent.join("source/Data"))?;
        let state = root.join("GateKit/Player");
        fs::create_dir_all(&state)?;
        fs::create_dir_all(root.join("GateKitMods"))?;
        for (name, cost) in [("A", "ActionPoint:1"), ("B", "BonusActionPoint:1")] {
            let path = parent.join(format!("{name}.pak"));
            let member = format!("Public/{name}/Stats/Generated/Data/Spell_Pulse.txt");
            let text =
                format!("new entry \"Pulse\"\ntype \"SpellData\"\ndata \"UseCosts\" \"{cost}\"\n");
            fs::write(&path, pack(&[(&member, text.as_bytes())]))?;
            install(root, &path)?;
            toggle(root, &[format!("{name}.pak")], true)?;
        }
        let key = stats::key("Pulse");
        let field = ["UseCosts".to_owned()];
        let inputs = stats_inputs(root, &[])?;
        assert_eq!(inputs.len(), 2);
        let plan = stats::scan(&inputs, &[], &[])?;
        let first = &plan.resolution.records[&key].history[0];
        let choice =
            plan.resolution
                .choose(&key, &field, &first.package, first.operation.ordinal)?;
        let selected = stats::scan(&inputs, &[], std::slice::from_ref(&choice))?;
        let cost = selected.resolution.explain(&key, &field)?.result;
        assert_ne!(cost, plan.resolution.explain(&key, &field)?.result);

        let slot = "Spells";
        let dir = Container::reopen(root)?
            .player()
            .join("PlayerProfiles/Public/Savegames/Story")
            .join(slot);
        fs::create_dir(&dir)?;
        let file = dir.join("Spells.lsv");
        let meta = resource(
            "MetaData",
            &[("GameSessionID", FIRST.into()), ("GameID", SECOND.into())],
            Some(&[]),
        );
        let physical = physical_queue(root, &[], true)?;
        let mut saved = Envelope {
            snapshot: Snapshot {
                build: gatekit_session::BUILD.to_string(),
                image_sha256: "a".repeat(64),
                renderer: "dx11".into(),
                modules: Some(vec![]),
                packages: Some(vec![]),
                physical: Some(physical.clone()),
                decisions: vec![Decision {
                    choice: choice.clone(),
                    result: serde_json::to_string(&cost)?,
                }],
                outcomes: vec![],
                reloads: Default::default(),
            },
            frames: vec![],
        };
        write_storage_slot(&file, &saved.encode()?, &meta)?;
        toggle(root, &["A.pak".into()], false)?;
        let unknown = crate::storage::restore::preview(root, slot)?;
        assert_eq!(unknown["partial"], true);
        assert!(unknown["issues"].to_string().contains("unknown game build"));
        let preview = restore::preview(root, slot)?;
        assert_eq!(preview["partial"], false, "{preview}");
        assert_eq!(preview["decisions"], 1);
        assert_eq!(stats_inputs(root, &[])?.len(), 1);
        assert!(gatekit_session::packages::choices(&state)?.is_empty());
        let restored = restore::apply(root, slot, preview["sha256"].as_str().unwrap())?;
        assert_eq!(restored["partial"], false, "{restored}");
        assert_eq!(physical_queue(root, &[], true)?, physical);
        let choices = gatekit_session::packages::choices(&state)?;
        assert_eq!(choices, [choice]);
        let active = stats::scan(&stats_inputs(root, &[])?, &[], &choices)?;
        assert_eq!(active.resolution.explain(&key, &field)?.result, cost);

        // Matching participants cannot justify a different saved field result.
        let extra = parent.join("extra.pak");
        fs::write(
            &extra,
            pack(&[("Generated/Public/Extra/Icon.DDS", b"extra")]),
        )?;
        install(root, &extra)?;
        toggle(root, &["extra.pak".into()], true)?;
        let before = physical_queue(root, &[], true)?;
        assert_eq!(before.len(), 3);
        saved.snapshot.decisions[0].result =
            serde_json::to_string(&plan.resolution.explain(&key, &field)?.result)?;
        write_storage_slot(&file, &saved.encode()?, &meta)?;
        let mismatch = restore::preview(root, slot)?;
        assert_eq!(mismatch["partial"], true, "{mismatch}");
        assert_eq!(mismatch["decisions"], 0);
        assert_eq!(
            mismatch["issues"],
            json!(["Field result changed for Pulse"])
        );
        let partial = restore::apply(root, slot, mismatch["sha256"].as_str().unwrap())?;
        assert_eq!(partial["decisions"], 0);
        assert_eq!(physical_queue(root, &[], true)?, before);
        assert_eq!(gatekit_session::packages::choices(&state)?, choices);
        Ok(())
    })
}

#[test]
fn storage_inspection_separates_records_metadata_and_world() -> io::Result<()> {
    use crate::storage::{Scope, inspect, list, read};
    use gatekit_packages::storage::{Envelope, Frame, Record, Snapshot, Visibility};
    fixture(|_, root, other| {
        let slot = "Storage";
        let player = Container::reopen(root)?.player();
        let dir = player
            .join("PlayerProfiles/Public/Savegames/Story")
            .join(slot);
        fs::create_dir(&dir)?;
        let file = dir.join("Storage.lsv");
        let meta = resource(
            "MetaData",
            &[
                ("GameSessionID", FIRST.into()),
                ("GameID", SECOND.into()),
                ("Level", "Test".into()),
            ],
            Some(&[7]),
        );
        let bytes = [0xff, 0, 11];
        let frame = Frame::new(
            Record {
                owner: "sample/unknown".into(),
                key: "data".into(),
                encoding: "opaque".into(),
                schema_id: "test".into(),
                schema_digest: "b".repeat(64),
                visibility: Visibility::Internal,
            },
            &bytes,
        )?;
        let sample = crate::project::author::samples::examples().join("data");
        let mods = root.join("GateKitMods");
        fs::create_dir_all(&mods)?;
        let selected = crate::packages::install(&mods, &sample, false)?;
        let schemas = gatekit_session::packages::index(&selected)?
            .schemas
            .iter()
            .map(|s| Ok((s.id.clone(), s.digest()?)))
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let installed = gatekit_packages::storage::Package {
            id: selected.manifest.id.clone(),
            version: selected.manifest.version.clone(),
            sha256: selected.sha256,
            activation: gatekit_packages::storage::Activation::Active,
            variant: "default".into(),
            options: BTreeMap::new(),
            schemas,
        };
        let mut absent = installed.clone();
        absent.id = "sample/missing".into();
        let mut payload = Envelope {
            snapshot: Snapshot {
                build: gatekit_session::BUILD.to_string(),
                image_sha256: "a".repeat(64),
                renderer: "dx11".into(),
                modules: Some(vec![]),
                packages: Some(vec![installed, absent]),
                decisions: Vec::new(),
                outcomes: Vec::new(),
                physical: None,
                reloads: Default::default(),
            },
            frames: vec![frame],
        }
        .encode()?;
        let write_with_meta =
            |payload: &[u8], meta: &[u8]| write_storage_slot(&file, payload, meta);
        let write = |payload: &[u8]| write_with_meta(payload, &meta);
        let mut damaged = meta.clone();
        let descriptor = b"ModuleShortDesc";
        let offset = damaged
            .windows(descriptor.len())
            .position(|w| w == descriptor)
            .unwrap();
        damaged[offset] = b'X';
        write_with_meta(&payload, &damaged)?;
        let incomplete = inspect(root, slot)?;
        assert_eq!(
            incomplete["gatekit"]["module_declarations"]["status"],
            "invalid_metadata"
        );
        assert!(incomplete["module_comparison_error"].is_string());
        assert_eq!(
            incomplete["gatekit"]["records"][0]["owner"],
            "sample/unknown"
        );
        assert!(crate::storage::restore::preview(root, slot).is_err());
        write(&payload)?;
        let facts = inspect(root, slot)?;
        assert_eq!(facts["world"]["campaign"], FIRST);
        assert_eq!(facts["gatekit"]["state"], "present");
        assert_eq!(facts["story"]["length"], 6);
        assert_eq!(facts["modules"][0]["version64"], "7");
        assert_eq!(
            facts["gatekit"]["module_declarations"]["status"],
            "different"
        );
        assert_eq!(facts["gatekit"]["module_declarations"]["index"], 0);
        assert_eq!(
            facts["gatekit"]["records"],
            list(root, Scope::Save, Some(slot))?["records"]
        );
        assert_eq!(
            read(root, Scope::Save, Some(slot), "sample/unknown", "data")?,
            bytes
        );
        assert!(read(other, Scope::Save, Some(slot), "sample/unknown", "data").is_err());
        assert!(inspect(root, "..").is_err());
        assert_eq!(list(root, Scope::Profile, None)?["present"], false);
        assert_eq!(list(root, Scope::Campaign, Some(slot))?["present"], false);
        use crate::storage::restore::fixture as restore;
        assert_eq!(
            facts["gatekit"]["differences"]["build_matches"],
            Value::Null
        );
        let preview = restore::preview(root, slot)?;
        assert_eq!(preview["partial"], true);
        assert_eq!(preview["packages"], json!(["gatekit/palette"]));
        let revision = preview["sha256"].as_str().unwrap();
        {
            let access = Access::lock(root)?;
            let state = root.join("GateKit");
            let source = gatekit_session::saves::SaveSource::new(&player)?;
            drop(source.protect(&state, slot)?.unwrap());
            let personal = state.join("Storage-profile.bin");
            fs::write(&personal, b"untouched")?;
            let original = fs::read(&file)?;
            fs::write(&file, b"new save")?;
            let recover = || crate::storage::recover_copy(&access, &state, revision, &|_| Ok(()));
            let recovered = recover()?;
            let name = recovered["slot"].as_str().unwrap();
            let dest = source.slot(name)?.join(format!("{name}.lsv"));
            assert_eq!(fs::read(&dest)?, original);
            fs::write(&dest, b"different save")?;
            assert!(recover().is_err());
            assert_eq!(fs::read(&dest)?, b"different save");
            assert_eq!(fs::read(&file)?, b"new save");
            assert_eq!(fs::read(&personal)?, b"untouched");
            fs::write(&file, original)?;
        }
        assert!(restore::apply(root, slot, "wrong").is_err());
        assert_eq!(restore::apply(root, slot, revision)?["applied"], true);
        assert!(crate::packages::selected(
            &root.join("GateKit/Player"),
            "gatekit/palette"
        )?);
        let other_dir = Container::reopen(other)?
            .player()
            .join("PlayerProfiles/Public/Savegames/Story")
            .join(slot);
        // An overwritten source must not reach a fresh destination before
        // the archive is compared with the preview.
        let original = fs::read(&file)?;
        fs::write(&file, b"replacement after preview")?;
        let error = restore::copy(root, slot, other, revision, &|_| Ok(())).unwrap_err();
        assert_eq!(error.to_string(), "Save revision changed since preview");
        assert!(!other_dir.try_exists()?);
        fs::write(&file, &original)?;
        restore::copy(root, slot, other, revision, &|_| {
            assert!(fs::write(&file, b"replacement during copy").is_err());
            Ok(())
        })?;
        assert_eq!(fs::read(other_dir.join("Storage.lsv"))?, original);
        assert_eq!(
            restore::apply(other, slot, revision)?["packages"],
            json!([])
        );
        assert_eq!(
            read(other, Scope::Save, Some(slot), "sample/unknown", "data")?,
            bytes
        );
        let mut changed = Envelope::decode(&payload)?;
        changed.snapshot.packages.as_mut().unwrap()[0].variant = "other".into();
        write(&changed.encode()?)?;
        let variant = restore::preview(root, slot)?;
        assert!(variant["issues"].to_string().contains("Different variant"));
        assert!(restore::apply(root, slot, revision).is_err());
        changed.snapshot.packages = Some(vec![]);
        changed.snapshot.modules = None;
        write(&changed.encode()?)?;
        let partial = restore::preview(root, slot)?;
        assert!(partial["issues"].to_string().contains("Missing module"));
        let choices = root
            .join("GateKit/Player")
            .join(gatekit_session::packages::CHOICES);
        let unrelated = json!([{
            "record": {"schema":"sample/other/color","id":"lamp"},
            "path":["name"], "participants":"a".repeat(64), "selected":"b".repeat(64)
        }]);
        fs::write(&choices, serde_json::to_vec(&unrelated)?)?;
        restore::apply(root, slot, partial["sha256"].as_str().unwrap())?;
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&choices)?)?,
            unrelated
        );
        assert!(crate::packages::selected(
            &root.join("GateKit/Player"),
            "gatekit/palette"
        )?);
        // With no module UUID, provider identity comes from the PAK bytes.
        // Restore both import slots around a package and retire only the
        // additional managed import on a fully matched restoration.
        let mut combined = Envelope::decode(&payload)?;
        combined.snapshot.packages.as_mut().unwrap().truncate(1);
        let mut order = Vec::new();
        for name in ["a.pak", "b.pak", "extra.pak"] {
            let path = root.with_file_name(name);
            fs::write(
                &path,
                pack(&[("Generated/Public/Example/Icon.DDS", name.as_bytes())]),
            )?;
            install(root, &path)?;
            if name == "extra.pak" {
                toggle(root, &[name.to_owned()], true)?;
            } else {
                order.push(gatekit_packages::storage::Physical::Import {
                    sha256: crate::digest(&path)?,
                });
            }
        }
        order.reverse();
        order.insert(
            1,
            gatekit_packages::storage::Physical::Package {
                id: "gatekit/palette".into(),
                archive_sha256: None,
            },
        );
        combined.snapshot.physical = Some(order.clone());
        let empty = resource(
            "MetaData",
            &[("GameSessionID", FIRST.into()), ("GameID", SECOND.into())],
            Some(&[]),
        );
        write_with_meta(&combined.encode()?, &empty)?;
        let before = inspect(root, slot)?;
        assert_eq!(
            before["gatekit"]["differences"]["same_physical_order"],
            false
        );
        let plan = restore::preview(root, slot)?;
        assert_eq!(plan["partial"], false, "{plan}");
        assert_eq!(before["gatekit"]["differences"]["same_choices"], false);
        // An incomplete acknowledgement cannot justify discarding the
        // player's unrelated choices, even if every installed build matches.
        let mut uncertain = combined.clone();
        let schema = "sample/unknown/light";
        uncertain
            .snapshot
            .reloads
            .insert(schema.into(), gatekit_packages::storage::Adoption::Unknown);
        write_with_meta(&uncertain.encode()?, &empty)?;
        let preview = restore::preview(root, slot)?;
        let receipt = restore::apply(root, slot, preview["sha256"].as_str().unwrap())?;
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&choices)?)?,
            unrelated
        );
        assert_eq!(preview["partial"], true, "{preview}");
        assert!(preview["issues"].to_string().contains(schema));
        assert_eq!(receipt["partial"], true);
        uncertain.snapshot.reloads.insert(
            schema.into(),
            gatekit_packages::storage::Adoption::Acknowledged,
        );
        write_with_meta(&uncertain.encode()?, &empty)?;
        assert_eq!(restore::preview(root, slot)?["partial"], false);
        write_with_meta(&combined.encode()?, &empty)?;
        restore::apply(root, slot, plan["sha256"].as_str().unwrap())?;
        let after = inspect(root, slot)?;
        assert_eq!(after["gatekit"]["differences"]["same_choices"], true);
        assert_eq!(
            after["gatekit"]["differences"]["same_physical_order"], true,
            "{after}"
        );
        let mut changed_archive = combined.clone();
        changed_archive.snapshot.physical.as_mut().unwrap()[1] =
            gatekit_packages::storage::Physical::Package {
                id: "gatekit/palette".into(),
                archive_sha256: Some("a".repeat(64)),
            };
        write_with_meta(&changed_archive.encode()?, &empty)?;
        let different = inspect(root, slot)?;
        assert_eq!(
            different["gatekit"]["differences"]["packages"][0]["status"],
            "build-changed"
        );
        let preview = restore::preview(root, slot)?;
        assert_eq!(preview["partial"], true);
        assert!(
            preview["issues"]
                .to_string()
                .contains("Different native projection")
        );
        write_with_meta(&combined.encode()?, &empty)?;
        let copy = root.with_file_name("equivalent.pak");
        fs::copy(root.with_file_name("a.pak"), &copy)?;
        install(root, &copy)?;
        let ambiguous = restore::preview(root, slot)?;
        assert_eq!(ambiguous["partial"], true);
        assert!(
            ambiguous["issues"]
                .to_string()
                .contains("ambiguous physical import")
        );
        payload[28] ^= 1;
        write(&payload)?;
        assert_eq!(inspect(root, slot)?["gatekit"]["state"], "corrupt");
        assert!(list(root, Scope::Save, Some(slot)).is_err());
        Ok(())
    })
}

#[test]
#[ignore = "requires a private reference LSV and its independent SHA-256"]
fn storage_inspection_reference_save() -> io::Result<()> {
    let input = PathBuf::from(std::env::var_os("GATEKIT_TEST_SAVE").unwrap());
    let expected = std::env::var("GATEKIT_TEST_SAVE_SHA256").unwrap();
    assert_eq!(crate::digest(&input)?, expected);
    fixture(|_, root, _| {
        let dir = Container::reopen(root)?
            .player()
            .join("PlayerProfiles/Public/Savegames/Story/Reference");
        fs::create_dir(&dir)?;
        fs::copy(&input, dir.join("Reference.lsv"))?;
        let facts = crate::storage::inspect(root, "Reference")?;
        assert_eq!(facts["sha256"], expected);
        assert!(facts["world"]["campaign"].is_string());
        assert!(
            facts["globals"]["references"].is_object(),
            "{}",
            facts["globals"]
        );
        assert!(facts["story"]["sha256"].is_string());
        let levels = facts["levels"].as_array().unwrap();
        for level in levels {
            assert!(level["observations"]["references"].is_object(), "{level}");
        }
        println!(
            "archive={expected} modules={} story={} globals={} levels={} observed_levels={}",
            facts["modules"].as_array().unwrap().len(),
            facts["story"]["length"],
            facts["globals"]["references"].as_object().unwrap().len(),
            levels.len(),
            levels
                .iter()
                .filter(|l| l["observations"]["references"].is_object())
                .count()
        );
        Ok(())
    })
}
