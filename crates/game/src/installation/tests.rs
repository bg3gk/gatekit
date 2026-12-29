use super::*;
use crate::game_view;
use std::fs::File;

fn fixture() -> io::Result<(PathBuf, PathBuf)> {
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()?;
    let root = parent.join(format!("installation-{}", profile::unique()?));
    fs::create_dir(&root)?;
    let source = root.join("Game source");
    for path in ["bin", "Data/Public", "Data/Localization/Russian"] {
        fs::create_dir_all(source.join(path))?;
    }
    for path in [
        "bin/bg3.exe",
        "bin/bg3_dx11.exe",
        "bin/version.dll",
        "bin/Galaxy64.dll",
        "Data/Game.pak",
        "Data/Loose.pak",
        "Data/Public/Mod.txt",
        "Data/Localization/Russian/Russian.pak",
    ] {
        fs::write(source.join(path), path)?;
    }
    fs::write(
        source.join("Data/Localization/language.lsx"),
        r#"<node id="ConfigEntry"><entry id="MapKey" value="Language"/>
           <entry id="Value" value="Russian"/><untrusted/></node>"#,
    )?;
    Ok((root, source))
}

#[test]
fn publish_waits_for_a_child_reader_and_never_replaces_a_racing_view() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let (root, stage) = fixture()?;
    let game = root.join("Game");
    let child = |view: &Path| {
        File::options()
            .read(true)
            .share_mode(1)
            .open(view.join("bin/bg3.exe"))
    };
    let mut reader = Some(child(&stage)?);
    refresh::move_view(&stage, &game, |_| drop(reader.take()))?;
    assert!(reader.is_none());
    assert_eq!(fs::read(game.join("bin/bg3.exe"))?, b"bin/bg3.exe");

    let mut reader = Some(child(&game)?);
    let result = refresh::move_view(&game, &stage, |_| {
        drop(reader.take());
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("unrelated"), b"keep").unwrap();
    });
    assert!(result.is_err());
    assert_eq!(fs::read(stage.join("unrelated"))?, b"keep");
    assert!(game.join("bin/bg3.exe").is_file());
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

fn verify_pins(view: &Path) -> io::Result<()> {
    use same_file::Handle;
    let files = protect(view)?
        .into_iter()
        .map(Handle::from_file)
        .collect::<io::Result<std::collections::HashSet<_>>>()?;
    let game = view.join("Game");
    let base = Base::read(&game)?;
    for path in [
        game.join(RECORD),
        game.join("Data"),
        base.source.join("Data"),
    ] {
        assert!(files.contains(&Handle::from_path(path)?));
    }
    for name in base.archives.keys() {
        let stock = base.source.join("Data").join(name);
        let local = game.join("Data").join(name);
        assert!(files.contains(&Handle::from_path(stock)?));
        assert!(files.contains(&Handle::from_path(local)?));
    }
    Ok(())
}

#[test]
fn replacement_requires_a_verified_non_linked_backup() -> io::Result<()> {
    let (root, game) = fixture()?;
    let bin = game.join("bin");
    let original_image = bin.join("bink2w64_original.dll");
    let path = bin.join("bink2w64.dll");
    fs::write(&path, b"third-party")?;
    fs::write(&original_image, b"original")?;
    let expected = digest(&original_image)?;
    assert_eq!(original(&bin, "bink2w64.dll", &expected)?, original_image);
    assert!(original(&bin, "bg3.exe", &expected).is_err());
    let saved = bin.join("original-1");
    fs::rename(&original_image, &saved)?;
    assert_eq!(original(&bin, "bink2w64.dll", &expected)?, saved);
    fs::hard_link(&saved, &original_image)?;
    assert!(backup(&bin, &expected)?.is_none());
    fs::remove_file(saved)?;
    fs::write(&original_image, b"replaced")?;
    assert!(backup(&bin, &expected)?.is_none());
    assert_eq!(fs::read(&path)?, b"third-party");
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn steam_bin_and_data_sets() {
    let entries = stock_images();
    assert_eq!(entries.len(), 17);
    for (name, hash) in &entries {
        assert!(!name.contains(['/', '\\', ':']));
        assert_eq!(hash.len(), 64);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    assert!(entries.contains_key("bg3_dx11.exe") && entries.contains_key("bg3.exe"));
    assert!(admitted("Localization/Russian/Russian.pak"));
    assert!(!admitted("Patch8_HotFix9/../Foo.pak"));
    assert!(!admitted("Extra.pak"));
}

#[test]
fn alternate_media_checks_exact_private_bytes_and_supporting_libraries() -> io::Result<()> {
    let (root, source) = fixture()?;
    let mut base = scan(&source, true)?;
    base.shared_media = true;
    base.bin = stock_images();
    let path = source.join("bin/bg3.exe");
    let sdl = source.join("bin/SDL2.dll");
    fs::write(&sdl, "fixture SDL")?;
    base.bin.insert("bg3.exe".into(), digest(&path)?);
    base.bin.insert("SDL2.dll".into(), digest(&sdl)?);
    assert!(base.supports_media());
    base.check_renderer(&path)?;
    assert!(crate::player::verify_renderer(&path).is_err());
    assert!(
        base.check_renderer(&source.join("bin/version.dll"))
            .is_err()
    );
    fs::write(&sdl, "changed SDL")?;
    assert!(base.check_renderer(&path).is_err());
    fs::write(&sdl, "fixture SDL")?;
    fs::write(&path, "changed renderer")?;
    assert!(base.check_renderer(&path).is_err());
    base.bin.insert("bink2w64.dll".into(), "ab".repeat(32));
    assert!(!base.supports_media());
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn renderer_identity_and_private_media_are_independent() -> io::Result<()> {
    let (root, source) = fixture()?;
    let mut base = scan(&source, true)?;
    base.bin = stock_images();
    base.build = Some(crate::player::BUILD);
    let verified = status(&base, &[]);
    assert_eq!(verified["build"], crate::player::BUILD);
    assert_eq!(verified["verification"], "stock-bin");
    assert_eq!(verified["capabilities"]["isolated_launch"], true);
    for (name, field) in [
        ("bg3.exe", "vulkan_verified"),
        ("bg3_dx11.exe", "dx11_verified"),
        ("SDL2.dll", "sdl_verified"),
    ] {
        base.bin = stock_images();
        base.bin.insert(name.into(), "00".repeat(32));
        base.build = None;
        let info = status(&base, &[name.into()]);
        assert_eq!(info["mismatched_images"], json!([name]));
        assert_eq!(info["verification"], "unknown");
        assert_eq!(info["capabilities"][field], false);
        assert_eq!(info["capabilities"]["private_profiles"], true);
        assert_eq!(info["capabilities"]["isolated_launch"], true);
        assert_eq!(info["capabilities"]["host"], false);
        assert_eq!(info["capabilities"]["deployment"], false);
        assert_eq!(info["build"].is_number(), name == "SDL2.dll");
        if name == "SDL2.dll" {
            let recovered = status(&base, &[]);
            assert_eq!(recovered["capabilities"]["isolated_launch"], true);
            assert_eq!(recovered["capabilities"]["sdl_verified"], false);
        }
    }
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn selection_validates_structure_and_rechecks_changed_files() -> io::Result<()> {
    use std::io::Write;
    let (root, fixture) = fixture()?;
    let source = root.join("Игровая папка Ω");
    fs::rename(fixture, &source)?;
    let bin = source.join("bin");
    let pak = source.join("Data/Game.pak");
    let image = bin.join("bg3.exe");
    let sdl = bin.join("SDL2.dll");
    assert!(inspect(&source.join("bin")).is_err());
    assert!(inspect(&source).is_err());
    for name in ["bg3.exe", "bg3_dx11.exe", "SDL2.dll"] {
        fs::write(bin.join(name), crate::packages::tests::dll())?;
    }
    assert!(inspect(&source).is_err());
    let archive = crate::content::tests::pack(&[("data", b"fixture")]);
    fs::write(&pak, &archive[..40])?;
    assert!(inspect(&source).is_err());
    fs::write(&pak, archive)?;
    let info = inspect(&source)?;
    assert_eq!(info["store"], "gog");
    assert_eq!(info["verification"], "unknown");
    assert!(info["build"].is_null());
    assert_eq!(info["capabilities"]["private_profiles"], true);
    assert!(!info["capabilities"]["isolated_launch"].as_bool().unwrap());
    assert!(media_base(&source).is_err());
    let workspace = root.join("profile");
    profile::create_workspace(&source, &workspace)?;
    assert_eq!(profile_build(&workspace)?, None);
    assert_eq!(profile_info(&workspace)?, info);
    File::options()
        .append(true)
        .open(&image)?
        .write_all(b"updated")?;
    assert_ne!(inspect(&source)?["bin"]["bg3.exe"], info["bin"]["bg3.exe"]);
    assert!(profile_info(&workspace).is_err());
    fs::remove_file(bin.join("Galaxy64.dll"))?;
    assert_eq!(inspect(&source)?["store"], "local");
    fs::copy(&sdl, bin.join("steam_api64.dll"))?;
    assert_eq!(inspect(&source)?["store"], "steam");
    fs::remove_file(&sdl)?;
    assert!(inspect(&source).is_err());
    fs::write(&sdl, b"damaged")?;
    assert!(inspect(&source).is_err());
    fs::remove_file(&image)?;
    assert!(inspect(&source).is_err());
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn private_assets_in_local_view() -> io::Result<()> {
    let (root, source) = fixture()?;
    fs::write(source.join("bin/SDL2.dll"), b"fixture SDL")?;
    let a = root.join("A");
    let b = root.join("Second Ω");
    assert!(create(&source, &a, false).is_err());
    assert!(!a.exists());
    assert_eq!(scan(&source, true)?.store, "gog");
    for path in [&a, &b] {
        create(&source, path, true)?;
        game_view::prepare(&source, path)?;
        assert!(!path.join("Game/bin/version.dll").exists());
        assert!(path.join("Game/bin/Galaxy64.dll").is_file());
        assert_eq!(fs::read(path.join("Game/bin/SDL2.dll"))?, b"fixture SDL");
        let assets = data(path)?;
        assert!(!assets.join("Public/Mod.txt").exists());
        assert!(!assets.join("Loose.pak").exists());
        assert!(same_file::is_same_file(
            assets.join("Game.pak"),
            source.join("Data/Game.pak")
        )?);
        assert!(!same_file::is_same_file(
            assets.join("Localization/language.lsx"),
            source.join("Data/Localization/language.lsx")
        )?);
    }
    let sdl = a.join("Game/bin/SDL2.dll");
    fs::write(&sdl, b"substitute")?;
    assert!(game_view::prepare(&source, &a).is_err());
    game_view::prepare(&source, &b)?;
    fs::write(&sdl, b"fixture SDL")?;
    game_view::prepare(&source, &a)?;
    verify_pins(&a)?;
    let guard = protect(&a)?;
    assert!(fs::remove_file(a.join("Game").join(RECORD)).is_err());
    assert!(
        File::options()
            .write(true)
            .open(data(&b)?.join("Game.pak"))
            .is_err()
    );
    drop(guard);
    use std::os::windows::fs::MetadataExt;
    let splash = data(&a)?.join("Video/Splash_Logo_Larian.bk2");
    retire_splash(&a)?;
    assert!(!splash.exists());
    fs::create_dir(splash.parent().unwrap())?;
    let stamp = File::create_new(&splash)?.metadata()?.creation_time();
    let marker = a.join("Game/.gatekit-splash");
    fs::write(&marker, stamp.to_string())?;
    retire_splash(&a)?;
    assert!(!splash.exists() && !marker.exists());
    assert!(!data(&b)?.join("Video").exists());
    fs::write(&splash, b"own video")?;
    fs::write(&marker, stamp.to_string())?;
    assert!(retire_splash(&a).is_err());
    fs::remove_file(marker)?;
    retire_splash(&a)?;
    assert_eq!(fs::read(splash)?, b"own video");
    fs::write(data(&a)?.join("user.txt"), b"loose")?;
    fs::write(data(&a)?.join("Localization/language.lsx"), b"custom")?;
    fs::write(a.join("Game/bin/tool.cfg"), b"settings")?;
    fs::write(a.join("Home/keep"), b"save")?;
    fs::write(source.join("bin/bg3_dx11.exe"), b"updated")?;
    assert!(profile::verify(&a).is_err());
    let lock = profile::lock(&a)?;
    refresh(&source, &a, true)?;
    drop(lock);
    assert_eq!(profile::verify(&a)?, source);
    game_view::prepare(&source, &a)?;
    assert_eq!(fs::read(a.join("Home/keep"))?, b"save");
    assert_eq!(fs::read(data(&a)?.join("user.txt"))?, b"loose");
    assert_eq!(
        fs::read(data(&a)?.join("Localization/language.lsx"))?,
        b"custom"
    );
    assert_eq!(fs::read(a.join("Game/bin/tool.cfg"))?, b"settings");
    assert!(profile::verify(&b).is_err());
    remove_data(&a)?;
    remove_data(&b)?;
    assert_eq!(fs::read(source.join("Data/Game.pak"))?, b"Data/Game.pak");
    fs::remove_dir_all(root)
}

#[test]
fn rejects_replaced_links_and_preserves_conflicts() -> io::Result<()> {
    let (root, source) = fixture()?;
    let a = root.join("A");
    create(&source, &a, true)?;
    let link = data(&a)?.join("Game.pak");
    fs::remove_file(&link)?;
    fs::write(&link, "not the original")?;
    assert!(protect(&a).is_err());
    fs::write(a.join("Game/bin/bg3.exe"), "changed")?;
    let lock = profile::lock(&a)?;
    assert!(refresh(&source, &a, true).is_err());
    assert_eq!(fs::read(a.join("Game/bin/bg3.exe"))?, b"changed");
    drop(lock);
    remove_data(&a)?;
    junction::create(source.join("Data"), a.join("Game/Data"))?;
    assert!(retire_splash(&a).is_err());
    assert!(remove_data(&a).is_err());
    assert!(!source.join("Data/Video").exists());
    fs::remove_file(a.join("Game").join(RECORD))?;
    let lock = profile::lock(&a)?;
    assert!(refresh(&source, &a, true).is_err());
    assert!(same_file::is_same_file(
        source.join("Data"),
        a.join("Game/Data")
    )?);
    drop(lock);
    junction::delete(a.join("Game/Data"))?;
    fs::remove_dir_all(root)
}

#[test]
fn hard_link_view_rejects_redirects_and_unknown_files() -> io::Result<()> {
    let (root, source) = fixture()?;
    let profile = root.join("profile");
    create(&source, &profile, true)?;
    let data = data(&profile)?;
    for name in ["Foreign.pak", "foreign.txt"] {
        fs::write(data.join(name), b"preserve")?;
        assert!(protect(&profile).is_err());
        fs::remove_file(data.join(name))?;
    }
    let archive = data.join("Game.pak");
    assert!(same_file::is_same_file(
        &archive,
        source.join("Data/Game.pak")
    )?);
    fs::remove_file(&archive)?;
    junction::create(source.join("Data"), &archive)?;
    assert!(protect(&profile).is_err());
    assert!(remove_data(&profile).is_err());
    fs::remove_dir(&archive)?;
    remove_data(&profile)?;
    assert_eq!(fs::read(source.join("Data/Game.pak"))?, b"Data/Game.pak");
    fs::remove_dir_all(root)
}

// Synthetic stock metadata exercises the catalog without a game installation.
// The fixture's executable bytes are deliberately invalid for launch.
fn indexed_view(source: &Path, view: &Path) -> io::Result<Base> {
    for name in gatekit_session::media::ARCHIVES.lines() {
        fs::write(source.join("Data").join(name), name)?;
    }
    profile::create(source, view)?;
    let mut base = scan(source, true)?;
    base.shared_media = true;
    base.build = Some(crate::player::BUILD);
    base.bin = stock_images();
    let game = view.join("Game");
    fs::create_dir_all(game.join("bin"))?;
    fs::create_dir(game.join("Data"))?;
    fs::write(game.join(RECORD), serde_json::to_vec(&base)?)?;
    assert!(prepare_index(view).is_err());
    assert_eq!(fs::read_dir(game.join("Data"))?.count(), 0);
    fs::write(
        view.join("shared-install.txt"),
        format!(
            "gatekit-shared-install\n{}\n{}\n{}\n",
            source.display(),
            base.bin["bg3_dx11.exe"],
            base.bin["bg3.exe"]
        ),
    )?;
    Ok(base)
}

#[test]
fn language_records_round_trip_only_with_an_installed_archive() -> io::Result<()> {
    let (root, source) = fixture()?;
    let private = root.join("Private");
    fs::create_dir_all(private.join("Localization"))?;
    let file = private.join("Localization/language.lsx");
    let mut archives = BTreeMap::new();
    for (name, tag) in gatekit_i18n::BG3_LANGUAGES {
        if name != "English" {
            assert!(language_xml(name, &archives).is_err());
            archives.insert(format!("Localization/{name}/{name}.pak"), (1, 1));
        }
        let bytes = language_xml(name, &archives)?;
        fs::write(&file, &bytes)?;
        assert_eq!(active_locale(&private)?, tag);
        assert_eq!(language(&private, &archives)?, Some(bytes));
        assert_eq!(active_locale(&source.join("Data"))?, "ru");
    }
    fs::remove_dir_all(root)
}

#[test]
fn index_recovery_checks_stock_content_and_receipts() -> io::Result<()> {
    let (root, source) = fixture()?;
    let view = root.join("View");
    let base = indexed_view(&source, &view)?;
    let lock = profile::lock(&view)?;
    let data = data(&view)?;
    let shared: u64 = base.archives.values().map(|entry| entry.0).sum();
    assert_eq!(data_usage(&view)?, (0, shared));
    assert_eq!(fs::read_dir(&data)?.count(), 0);
    prepare_index(&view)?;
    let xml = data.join("Localization/language.lsx");
    assert!(!fs::read_to_string(&xml)?.contains("untrusted"));
    let local = fs::metadata(&xml)?.len();
    for name in base.archives.keys() {
        let path = data.join(name);
        assert_eq!(checked(&path)?.len(), 0);
        validate_writable_file(&path)?;
    }
    assert_eq!(data_usage(&view)?, (local, shared));
    assert!(!data.join("Loose.pak").exists());
    assert!(protect(&view).is_err()); // Fake executable hashes are not launchable.
    let catalog = data.join("Game.pak");
    fs::remove_file(&catalog)?;
    fs::remove_file(&xml)?;
    assert_eq!(data_usage(&view)?, (0, shared));
    prepare_index(&view)?;
    retire_splash(&view)?;
    let effect = data.join("Public/Mod.txt");
    fs::create_dir(effect.parent().unwrap())?;
    fs::write(&effect, "glow")?;
    assert!(prepare_index(&view).is_err());
    let receipt = view.join("GateKit/deployment.json");
    fs::write(
        &receipt,
        serde_json::to_vec(&json!({
            "Data/Public/Mod.txt":{"owner":source,"hash":digest(&effect)?}
        }))?,
    )?;
    prepare_index(&view)?;
    assert_eq!(data_usage(&view)?, (local + 4, shared));
    let pins = assets::retiring(&view)?;
    for path in [&effect, &catalog, &xml, &view.join("Game").join(RECORD)] {
        assert!(File::options().write(true).open(path).is_err());
        assert!(fs::remove_file(path).is_err());
    }
    drop(pins);
    fs::write(&effect, "other")?;
    assert!(prepare_index(&view).is_err());
    assert!(remove_data(&view).is_err());
    fs::remove_file(&effect)?;
    assert!(prepare_index(&view).is_err());
    fs::remove_file(&receipt)?;
    fs::write(source.join("Data/Game.pak"), "updated")?;
    assert!(data_usage(&view).is_err());
    assert!(prepare_index(&view).is_err());
    remove_data(&view)?;
    assert_eq!(fs::read(source.join("Data/Game.pak"))?, b"updated");
    drop(lock);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn no_external_data_even_with_an_old_owner_marker() -> io::Result<()> {
    let (root, game) = fixture()?;
    let view = root.join("View");
    create(&game, &view, true)?;
    let lock = profile::lock(&view)?;
    let record = view.join("Game").join(RECORD);
    let original = fs::read(&record)?;
    let mut old: Value = serde_json::from_slice(&original)?;
    assert!(old.get("external").is_none());
    let external = root.join("gatekit-retired");
    fs::create_dir(&external)?;
    fs::write(
        external.join(".gatekit-owner"),
        view.as_os_str().as_encoded_bytes(),
    )?;
    let keep = external.join("keep.bin");
    fs::write(&keep, b"preserve")?;
    let reject = || -> io::Result<()> {
        assert!(source(&view).is_err());
        assert!(data(&view).is_err());
        assert!(protect(&view).is_err());
        assert!(remove_data(&view).is_err());
        assert!(retire_splash(&view).is_err());
        assert!(refresh(&game, &view, true).is_err());
        assert!(!external.join("Video").try_exists()?);
        assert_eq!(fs::read(&keep)?, b"preserve");
        assert_eq!(fs::read_dir(&external)?.count(), 2);
        Ok(())
    };
    // A path in the record alone cannot authorize an operation.
    old["external"] = json!(external);
    fs::write(&record, serde_json::to_vec(&old)?)?;
    reject()?;
    fs::write(&record, &original)?;
    remove_data(&view)?;
    let map = view.join("Game/Data");
    junction::create(&external, &map)?;
    // A junction is rejected independently, including with a valid old marker.
    reject()?;
    fs::write(&record, serde_json::to_vec(&old)?)?;
    reject()?;
    assert!(junction::exists(&map)? && same_file::is_same_file(&map, &external)?);
    junction::delete(&map)?;
    drop(lock);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
fn index_never_replaces_foreign_files_or_aliases() -> io::Result<()> {
    let (root, game) = fixture()?;
    let view = root.join("View");
    let base = indexed_view(&game, &view)?;
    let lock = profile::lock(&view)?;
    let map = data(&view)?;
    for name in ["loose.txt", "Other.PAK", "Game.pak", "game.pak"] {
        let foreign = map.join(name);
        fs::write(&foreign, b"preserve")?;
        assert!(prepare_index(&view).is_err());
        assert!(remove_data(&view).is_err());
        assert_eq!(fs::read(&foreign)?, b"preserve");
        assert_eq!(fs::read_dir(&map)?.count(), 1);
        fs::remove_file(foreign)?;
    }
    let other = root.join("unrelated");
    File::create_new(&other)?;
    let index = map.join("Game.pak");
    fs::hard_link(&other, &index)?;
    assert!(prepare_index(&view).is_err());
    assert!(remove_data(&view).is_err());
    fs::remove_file(&index)?;
    let locale = map.join("Localization");
    junction::create(game.join("Data/Localization"), &locale)?;
    assert!(prepare_index(&view).is_err());
    assert!(remove_data(&view).is_err());
    junction::delete(&locale)?;
    let stage = root.join("stage");
    fs::create_dir(&stage)?;
    let staged = assets::stage(&stage, &base)?;
    assert_eq!(fs::metadata(staged.join("Game.pak"))?.len(), 0);
    prepare_index(&view)?;
    let xml = map.join("Localization/language.lsx");
    let raw = fs::read(&xml)?;
    fs::write(&xml, fs::read(game.join("Data/Localization/language.lsx"))?)?;
    assert!(prepare_index(&view).is_err());
    fs::write(&xml, raw)?;
    assert!(refresh(&game, &view, true).is_err());
    remove_data(&view)?;
    assert!(!map.exists());
    assert_eq!(fs::read(game.join("Data/Game.pak"))?, b"Game.pak");
    assert_eq!(fs::metadata(other)?.len(), 0);
    drop(lock);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
#[ignore = "requires BG3_ALTERNATE with non-reference renderer images, no game is launched"]
fn alternate_installation_keeps_its_own_pinned_images() -> io::Result<()> {
    let source = profile::resolve(&PathBuf::from(std::env::var_os("BG3_ALTERNATE").unwrap()))?;
    let info = inspect(&source)?;
    assert!(info["build"].is_null());
    assert_eq!(info["capabilities"]["isolated_launch"], true);
    assert_eq!(info["capabilities"]["host"], false);
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()));
    let root = profile::resolve(&parent)?.join(format!("alternate-{}", profile::unique()?));
    fs::create_dir(&root)?;
    let view = root.join("Private");
    create_with_media(&source, &view)?;
    let lock = profile::lock(&view)?;
    for update in [false, true] {
        if update {
            refresh(&source, &view, false)?;
        }
        let game = game_view::prepare(&source, &view)?;
        let base = Base::read(&game)?;
        assert!(base.shared_media && base.build.is_none());
        for name in ["bg3.exe", "bg3_dx11.exe"] {
            game_view::select_renderer(&view, name)?;
            let path = game.join("bin").join(name);
            assert!(!same_file::is_same_file(
                &path,
                source.join("bin").join(name)
            )?);
            base.check_renderer(&path)?;
            assert!(crate::player::verify_renderer(&path).is_err());
            assert_eq!(info["bin"][name], base.bin[name]);
            eprintln!("Private {name} SHA-256 {}", base.bin[name]);
        }
    }
    remove_data(&view)?;
    drop(lock);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}

#[test]
#[ignore = "requires a known Steam installation, no BG3 process is launched"]
fn steam_installation() -> io::Result<()> {
    let source = discover()?;
    let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .canonicalize()?;
    let root = parent.join(format!("retail-base-{}", profile::unique()?));
    let info = inspect(&source)?;
    assert_eq!(info["verification"], "stock-bin");
    let shared = source.components().next() != parent.components().next();
    if shared {
        create_with_media(&source, &root)?;
    } else {
        create(&source, &root, false)?;
    }
    let lock = profile::lock(&root)?;
    game_view::prepare(&source, &root)?;
    if shared {
        let bin = root.join("Game/bin");
        assert!(!bin.join("bg3.exe").exists() && !bin.join("bg3_dx11.exe").exists());
        assert!(game_view::select_renderer(&root, "../bg3.exe").is_err());
        game_view::select_renderer(&root, "bg3_dx11.exe")?;
        assert!(!bin.join("bg3.exe").exists());
        assert_eq!(
            digest(&bin.join("bg3_dx11.exe"))?,
            stock_images()["bg3_dx11.exe"]
        );
        game_view::select_renderer(&root, "bg3.exe")?;
        assert_eq!(digest(&bin.join("bg3.exe"))?, stock_images()["bg3.exe"]);
        assert!(!bin.join("version.dll").exists());
    }
    let map = data(&root)?;
    assert!(!map.join("Public").exists());
    assert_eq!(fs::metadata(map.join("Game.pak"))?.len() == 0, shared);
    assert_eq!(data_usage(&root)?.1, info["shared_bytes"]);
    retire_splash(&root)?;
    verify_pins(&root)?;
    if shared {
        let cache = root.join("GateKit/Cache/retail-paks.json");
        let verified = if cache.try_exists()? {
            let entries: serde_json::Value = serde_json::from_slice(&fs::read(cache)?)?;
            entries.as_object().unwrap().len()
        } else {
            0
        };
        eprintln!("PAK files eligible for NTFS reuse: {verified}");
    }
    refresh(&source, &root, false)?;
    game_view::prepare(&source, &root)?;
    assert_eq!(Base::read(&root.join("Game"))?.shared_media, shared);
    assert_eq!(fs::metadata(map.join("Game.pak"))?.len() == 0, shared);
    verify_pins(&root)?;
    remove_data(&root)?;
    drop(lock);
    crate::validate_tree(&root, true)?;
    fs::remove_dir_all(root)
}
