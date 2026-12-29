use super::*;
use zip::{ZipWriter, write::SimpleFileOptions};

#[test]
fn sdk_projects_pin_only_explicit_build_requirements() -> io::Result<()> {
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdk");
    for path in ["template", "examples/data", "examples/first"] {
        let project = Project::read(&sdk.join(path).join("gatekit.toml"))?;
        assert!(project.package.unwrap().builds.is_empty(), "{path}");
    }
    for name in [
        "save-probe",
        "binding-check",
        "resources",
        "overrides",
        "story-probe",
    ] {
        let project = Project::read(&sdk.join("examples").join(name).join("gatekit.toml"))?;
        assert_eq!(
            project.package.unwrap().builds,
            [gatekit_session::BUILD],
            "{name}"
        );
    }
    let mut explicit = "[package]\nbuilds = [17, 23]"
        .parse::<toml::Table>()
        .unwrap();
    assert!(!Project::pin_reference_build(&mut explicit));
    assert_eq!(explicit["package"]["builds"][0].as_integer(), Some(17));
    assert_eq!(explicit["package"]["builds"][1].as_integer(), Some(23));
    Ok(())
}

fn fixture(test: impl FnOnce(&Path, &Path, &Path) -> io::Result<()>) -> io::Result<()> {
    let dir = std::env::temp_dir()
        .canonicalize()?
        .join(format!("gatekit-project-{}", crate::profile::unique()?));
    let source = dir.join("original");
    let profile = dir.join("profile");
    let project = dir.join("mod/gatekit.toml");
    fs::create_dir_all(project.parent().unwrap())?;
    fs::create_dir_all(source.join("bin"))?;
    fs::create_dir_all(source.join("Data"))?;
    for file in [
        "bin/bg3.exe",
        "bin/bg3_dx11.exe",
        "bin/SDL2.dll",
        "Data/Game.pak",
    ] {
        fs::write(source.join(file), file)?;
    }
    installation::create(&source, &profile, true)?;
    let result = test(&source, &profile, &project);
    installation::remove_data(&profile)?;
    assert_eq!(fs::read(source.join("Data/Game.pak"))?, b"Data/Game.pak");
    fs::remove_dir_all(dir)?;
    result
}

fn archive(path: &Path, entries: &[(&str, &str)]) -> io::Result<()> {
    let mut zip = ZipWriter::new(File::create(path)?);
    for (name, body) in entries {
        zip.start_file(*name, SimpleFileOptions::default())?;
        zip.write_all(body.as_bytes())?;
    }
    zip.finish()?;
    Ok(())
}

#[test]
fn projected_pak_reuse_requires_equal_inputs_and_an_intact_destination() -> io::Result<()> {
    fixture(|_, root, _| {
        let dest = Destination::ordinary(root)?;
        let owner = root.join("GateKit/package-resources");
        let name = "Mods/Translation.pak";
        let source = root.join("input.pak");
        fs::write(&source, "original")?;
        let imported = BTreeSet::from([name.to_string()]);
        let publish = |text: &[u8], rebuild: bool| -> io::Result<()> {
            let old = receipt(root)?;
            let mut files = Collect::new(root);
            files.previous = Some((&dest, &old));
            files.file(name, source.clone())?;
            let members = BTreeMap::from([("Text.xml".to_owned(), text.to_vec())]);
            let mut wrote = false;
            files.derived(name, &source, &members, |out| {
                wrote = true;
                out.write_all(text)
            })?;
            assert_eq!(wrote, rebuild);
            transaction::apply_local(
                &dest,
                &owner,
                &old,
                &files.items,
                &imported,
                &files.projections,
            )?;
            assert_eq!(fs::read(dest.path(name)?)?, text);
            Ok(())
        };
        publish(b"first", true)?;
        // A writer with a stale snapshot may not retire the current receipt.
        assert!(transaction::apply(&dest, &owner, &Receipt::new(), &BTreeMap::new()).is_err());
        assert!(receipt(root)?.contains_key(name));
        publish(b"first", false)?;
        publish(b"second", true)?;
        fs::write(&source, "revision")?;
        publish(b"second", true)?;
        let deployed = dest.path(name)?;
        fs::remove_file(&deployed)?;
        publish(b"second", true)?;
        fs::write(&deployed, "manual")?;
        assert!(publish(b"second", false).is_err());
        assert_eq!(fs::read(&deployed)?, b"manual");
        Ok(())
    })
}

#[test]
fn direct_pak_tracks_order_and_retires_after_disabling_a_provider() -> io::Result<()> {
    use crate::{content, packages, resources::direct::TARGET};
    fixture(|source, root, _| {
        let workspace = root.with_file_name("workspace");
        crate::profile::create_workspace(source, &workspace)?;
        let ac = Container::open(&workspace)?;
        let view = ac.base().join("GameView/Workspace");
        ac.create_directory(view.parent().unwrap(), true)?;
        installation::create(source, &view, true)?;
        let root = view.as_path();
        let dest = Destination::container(root, &ac)?;
        let path = "Generated/Public/Example/Assets/Cone.DDS";
        for id in ["first.pak", "second.pak"] {
            let file = workspace.with_file_name(id);
            fs::write(&file, content::tests::pack(&[(path, id.as_bytes())]))?;
            content::install(&workspace, &file, &|_| Ok(()))?;
            content::toggle(&workspace, &[id.into()], true)?;
        }
        let report = content::content_list(
            &workspace,
            &packages::Catalog::default(),
            "en",
            true,
            &|_| Ok(()),
        )?;
        let mut order: Vec<String> = serde_json::from_value(report["priorities"].clone())?;
        assert_eq!(order.len(), 2);
        let publish = || {
            sync_packages(
                &dest,
                &[],
                None,
                None,
                &[],
                Some(&workspace),
                crate::resources::vanilla(&workspace)?.1,
            )
        };
        let output = dest.path(TARGET)?;
        for _ in 0..2 {
            let before = order.clone();
            order.reverse();
            content::content_order(&workspace, &order, &before)?;
            publish()?;
            let first = receipt(root)?[TARGET].projection.clone().unwrap();
            publish()?;
            assert_eq!(receipt(root)?[TARGET].projection.as_ref(), Some(&first));
            let body = content::Archive::open(&output)?.read(path)?;
            assert_eq!(
                body,
                order
                    .last()
                    .unwrap()
                    .strip_prefix("import:")
                    .unwrap()
                    .as_bytes()
            );
        }
        content::toggle(&workspace, &["second.pak".into()], false)?;
        publish()?;
        assert!(!output.exists());
        assert!(!receipt(root)?.contains_key(TARGET));
        installation::remove_data(root)?;
        Ok(())
    })
}

#[test]
fn loose_assets_follow_one_queue_in_preview_and_publication() -> io::Result<()> {
    use crate::{content, packages};
    fixture(|source, root, _| {
        let workspace = root.with_file_name("workspace");
        crate::profile::create_workspace(source, &workspace)?;
        let ac = Container::open(&workspace)?;
        let mut dest = Destination::ordinary(root)?;
        dest.player = Some(ac.player());
        let item = "Data/Public/Shared/Assets/icon.dds";
        let output = root.join("Game").join(item);
        for id in ["first", "second"] {
            let path = root.with_file_name(id);
            fs::create_dir_all(path.join(item).parent().unwrap())?;
            fs::write(path.join(item), id)?;
            content::install(&workspace, &path, &|_| Ok(()))?;
            content::toggle(&workspace, &[id.into()], true)?;
        }
        let mods = workspace.join("GateKitMods");
        let state = workspace.join("GateKit/Player");
        fs::create_dir_all(&mods)?;
        fs::create_dir_all(&state)?;
        for (id, declaration) in [
            ("third", format!("[deploy]\n'{item}' = 'icon.dds'")),
            ("fourth", "[resources]\nchanges = 'Changes.toml'".into()),
        ] {
            let path = root.with_file_name(id);
            fs::create_dir(&path)?;
            fs::write(
                path.join("manifest.toml"),
                format!(
                    "id='test/{id}'\ntitle='Test'\ndescription='Asset replacement'\nauthor='GateKit'\nversion='1.0.0'\napi=2\nbuilds=[{}]\nside='client'\n{declaration}\n",
                    crate::player::BUILD
                ),
            )?;
            fs::write(path.join("icon.dds"), id)?;
            if id == "fourth" {
                fs::write(
                    path.join("Changes.toml"),
                    format!(
                        "[[change]]\ntarget='{item}'\nkind='icon'\noperation='Replace'\nvalue='icon.dds'\n"
                    ),
                )?;
            }
            packages::install(&mods, &path, false)?;
            packages::set_enabled(&mods, &state, &format!("test/{id}"), true)?;
        }
        let catalog = || packages::catalog(&mods, &state, crate::player::BUILD);
        let preview = |current: &packages::Catalog| {
            content::content_list(&workspace, current, "en", true, &|_| Ok(()))
        };
        let mut order: Vec<String> =
            serde_json::from_value(preview(&catalog()?)?["priorities"].clone())?;
        assert_eq!(order.len(), 4);
        for (last, expected) in [
            ("import:first", "first"),
            ("gatekit:test/third", "third"),
            ("import:second", "second"),
            ("gatekit:test/fourth", "fourth"),
        ] {
            let before = order.clone();
            order.retain(|v| v != last);
            order.push(last.into());
            content::content_order(&workspace, &order, &before)?;
            let current = catalog()?;
            let report = preview(&current)?;
            let rows = report["conflicts"].as_array().unwrap();
            assert_eq!(rows.len(), 1, "{report}");
            assert_eq!(rows[0]["source"], last);
            assert_eq!(rows[0]["history"].as_array().unwrap().len(), 4);
            sync_packages(
                &dest,
                &[],
                None,
                None,
                &current.packages,
                Some(&workspace),
                Default::default(),
            )?;
            assert_eq!(fs::read_to_string(&output)?, expected);
            assert_eq!(receipt(root)?[item].local, last.starts_with("import:"));
        }
        content::toggle(&workspace, &["first".into(), "second".into()], false)?;
        sync_packages(
            &dest,
            &[],
            None,
            None,
            &[],
            Some(&workspace),
            Default::default(),
        )?;
        assert!(!output.exists());
        assert!(receipt(root)?.is_empty());
        Ok(())
    })
}

#[test]
fn local_bundles_share_project_publication_and_restore_original_settings() -> io::Result<()> {
    fixture(|_, root, project| {
        let _lease = crate::profile::lock(root)?;
        let mut dest = Destination::ordinary(root)?;
        let player = root.with_file_name("local-player");
        fs::create_dir_all(player.join("PlayerProfiles/Public"))?;
        dest.player = Some(player.clone());
        let current = player.join("PlayerProfiles/Public/modsettings.lsx");
        let before = include_str!("../../fixtures/Research-modsettings.lsx");
        fs::write(&current, before)?;
        let workspace = root.with_file_name("workspace");
        let home = workspace.join("GateKit/BG3Mods");
        let item = "Data/Public/Local/Stats/stat.txt";
        let src = home.join("Imports/Local").join(item);
        fs::create_dir_all(src.parent().unwrap())?;
        fs::write(&src, "local override")?;
        let state = home.join("selection.json");
        let selection = json!({"imports":{"Local":{item:digest(&src)?}},"enabled":["Local"],"order":[],
          "disabled":["49f3fa90-6f58-4091-9a1b-80df6ecbad01"]});
        fs::write(&state, serde_json::to_vec(&selection)?)?;
        fs::write(project, "[[files]]\nsource='modsettings.lsx'\n")?;
        fs::write(
            project.with_file_name("modsettings.lsx"),
            include_str!("../../fixtures/ModDev-modsettings.lsx"),
        )?;
        sync_packages(
            &dest,
            &[],
            None,
            Some(project),
            &[],
            Some(&workspace),
            Default::default(),
        )?;
        assert_eq!(
            crate::mods::selected(&fs::read_to_string(&current)?)?.len(),
            1
        );
        let output = root.join("Game").join(item);
        assert_eq!(fs::read(&output)?, b"local override");
        assert_eq!(receipt(root)?.len(), 2);
        // A game-driven reset to the exact original can be reapplied safely.
        let composed = fs::read(&current)?;
        fs::write(&current, before)?;
        sync_packages(
            &dest,
            &[],
            None,
            Some(project),
            &[],
            Some(&workspace),
            Default::default(),
        )?;
        assert_eq!(fs::read(&current)?, composed);
        let changed = before.replace("Research Marker", "Research Manual Edit");
        assert_ne!(changed, before);
        fs::write(&current, &changed)?;
        assert!(
            sync_packages(
                &dest,
                &[],
                None,
                Some(project),
                &[],
                Some(&workspace),
                Default::default()
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&current)?, changed);
        fs::write(&current, before)?;
        fs::remove_file(state)?;
        sync_packages(
            &dest,
            &[],
            None,
            None,
            &[],
            Some(&workspace),
            Default::default(),
        )?;
        assert!(!output.exists());
        assert_eq!(fs::read_to_string(current)?, before);
        assert!(receipt(root)?.is_empty());
        Ok(())
    })
}

#[test]
#[ignore = "supply a stock modsettings.lsx emitted by build 27290467"]
fn first_launch_reset_preserves_generated_settings() -> io::Result<()> {
    let input = PathBuf::from(
        std::env::var_os("GATEKIT_TEST_STOCK_LSX")
            .ok_or_else(|| fail("Missing reference settings"))?,
    );
    assert_eq!(digest(&input)?, crate::content::RESET_SETTINGS_SHA);
    let stock = fs::read(input)?;
    fixture(|_, root, project| {
        let _lease = crate::profile::lock(root)?;
        let mut dest = Destination::ordinary(root)?;
        let player = root.with_file_name("local-player");
        fs::create_dir_all(player.join("PlayerProfiles/Public"))?;
        dest.player = Some(player.clone());
        let current = player.join("PlayerProfiles/Public/modsettings.lsx");
        let xml = include_bytes!("../../fixtures/Research-modsettings.lsx");
        fs::write(project, "[[files]]\nsource='modsettings.lsx'\n")?;
        fs::write(project.with_file_name("modsettings.lsx"), xml)?;
        for retry in [false, true] {
            sync_selection(&dest, &[], None, Some(project))?;
            assert!(receipt(root)?["modsettings.lsx"].original.is_none());
            fs::write(&current, &stock)?;
            if retry {
                sync_selection(&dest, &[], None, Some(project))?;
                assert_eq!(fs::read(&current)?, xml);
                assert_eq!(
                    fs::read(root.join("GateKit/modsettings.original.lsx"))?,
                    stock
                );
            }
            sync_selection(&dest, &[], None, None)?;
            assert_eq!(fs::read(&current)?, stock);
            assert!(receipt(root)?.is_empty());
            assert!(!root.join("GateKit/modsettings.original.lsx").exists());
            fs::remove_file(&current)?;
        }
        Ok(())
    })
}

#[test]
fn one_player_receipt_routes_and_reconciles_both_roots() -> io::Result<()> {
    fixture(|source, root, project| {
        let _lock = crate::profile::lock(root)?;
        let player = root.with_file_name("private-home");
        let mut dest = Destination::ordinary(root)?;
        dest.player = Some(player.clone());
        let settings = player.join("PlayerProfiles/Public/modsettings.lsx");
        fs::create_dir_all(settings.parent().unwrap())?;
        let original = r#"<save><region id="ModuleSettings"><node id="root"><children><node id="Mods"/></children></node></region></save>"#;
        let modified = format!("{original}\n");
        fs::write(&settings, original)?;
        let resource = project.with_file_name("Effects");
        let effect = "Public/Pack/project.lsfx";
        fs::create_dir_all(resource.join(effect).parent().unwrap())?;
        fs::write(resource.join(effect), b"glow")?;
        let resources = std::slice::from_ref(&resource);
        let runtime = project.with_file_name("GateKit.dll");
        fs::write(&runtime, b"trusted")?;
        let zip = project.with_file_name("addon.zip");
        archive(
            &zip,
            &[
                ("Addon.pak", "addon"),
                ("modsettings.lsx", &modified),
                ("bin/Example.dll", "loader"),
                ("Data/Public/Pack/demo.dds", "texture"),
            ],
        )?;
        fs::write(project, "[[files]]\nsource='addon.zip'\n")?;
        sync_selection(&dest, resources, Some(&runtime), Some(project))?;
        assert_eq!(receipt(root)?.len(), 6);
        let pak = player.join("Mods/Addon.pak");
        let dll = root.join("Game/bin/Example.dll");
        let texture = dest.data.join("Public/Pack/demo.dds");
        assert_eq!(fs::read(&pak)?, b"addon");
        assert_eq!(fs::read_to_string(&settings)?, modified);
        assert_eq!(fs::read(&dll)?, b"loader");
        assert_eq!(fs::read(&texture)?, b"texture");
        assert!(!root.join(PLAYER).join("Mods/Addon.pak").exists());
        assert!(
            !root
                .join(PLAYER)
                .join("PlayerProfiles/Public/modsettings.lsx")
                .exists()
        );
        assert!(!source.join("Data").join(effect).exists());
        assert!(!root.join("GateKit/transaction").exists());
        crate::game_view::prepare(&crate::profile::resolve(source)?, root)?;

        // A changed file in Home must also prevent partial removal in Game.
        fs::write(&pak, b"foreign")?;
        assert!(sync_selection(&dest, resources, None, None).is_err());
        assert_eq!(fs::read(&pak)?, b"foreign");
        assert_eq!(fs::read(&dll)?, b"loader");
        assert_eq!(fs::read_to_string(&settings)?, modified);
        fs::write(&pak, b"addon")?;
        sync_selection(&dest, resources, None, None)?;
        assert_eq!(fs::read_to_string(&settings)?, original);
        assert_eq!(fs::read(dest.data.join(effect))?, b"glow");
        assert_eq!(receipt(root)?.len(), 1);
        for path in [pak, dll, texture, root.join("Game/bin/GateKit.dll")] {
            assert!(!path.exists());
        }
        sync_selection(&dest, &[], None, None)?;
        assert!(receipt(root)?.is_empty());
        assert!(!dest.data.join(effect).exists());
        // The game can change its own load order between projects.
        let updated = format!("{original}\r\n");
        fs::write(&settings, &updated)?;
        sync_selection(&dest, &[], None, Some(project))?;
        assert_eq!(fs::read_to_string(&settings)?, modified);
        sync_selection(&dest, &[], None, None)?;
        assert_eq!(fs::read_to_string(&settings)?, updated);
        assert!(!root.join("GateKit/modsettings.original.lsx").exists());
        archive(
            &project.with_file_name("addon.zip"),
            &[("bin/Example.dll", "different")],
        )?;
        sync_selection(&dest, resources, None, Some(project))?;
        assert_eq!(fs::read(root.join("Game/bin/Example.dll"))?, b"different");
        sync_selection(&dest, &[], None, None)?;
        assert!(receipt(root)?.is_empty());
        Ok(())
    })
}

#[test]
fn private_project_rejects_stock_runtime_aliases_and_collisions() -> io::Result<()> {
    fixture(|_, root, project| {
        let _lock = crate::profile::lock(root)?;
        let mut dest = Destination::ordinary(root)?;
        let player = root.with_file_name("private-home");
        fs::create_dir(&player)?;
        dest.player = Some(player.clone());
        let resource = project.with_file_name("Effects");
        let path = "Public/Pack/test.lsfx";
        fs::create_dir_all(resource.join(path).parent().unwrap())?;
        fs::write(resource.join(path), b"glow")?;
        let resources = std::slice::from_ref(&resource);
        fs::write(project.with_file_name("addon.dll"), b"foreign")?;
        for target in [
            "bin/gATekit.dll",
            LOADER,
            ORIGINAL_DLL,
            "bin/SDL2.dll",
            "bin/steam_api64.dll",
            "bin/bg3.exe",
            "Data/Public/PACK/TEST.LSFX",
        ] {
            fs::write(
                project,
                format!("[[files]]\nsource='addon.dll'\ntarget='{target}'\n"),
            )?;
            assert!(
                sync_selection(&dest, resources, None, Some(project)).is_err(),
                "{target}"
            );
            assert!(!dest.data.join(path).exists());
            assert!(receipt(root)?.is_empty());
        }
        assert_eq!(fs::read(root.join("Game/bin/SDL2.dll"))?, b"bin/SDL2.dll");
        let foreign = root.with_file_name("control");
        fs::create_dir(&foreign)?;
        junction::create(&foreign, player.join("Mods"))?;
        fs::write(
            project,
            "[[files]]\nsource='addon.dll'\ntarget='Mods/Addon.pak'\n",
        )?;
        let linked = sync_selection(&dest, resources, None, Some(project));
        junction::delete(player.join("Mods"))?;
        assert!(linked.is_err());
        assert!(!foreign.join("Addon.pak").exists());
        assert!(!dest.data.join(path).exists());
        Ok(())
    })
}

#[test]
fn player_effects_and_runtime_update_only_their_owned_view() -> io::Result<()> {
    fixture(|source, root, project| {
        let effects = project.with_file_name("Effects");
        let runtime = project.with_file_name("GateKit.dll");
        let icon = "Public/Pack/Assets/Effect.dds";
        let input = effects.join(icon);
        let output = installation::data(root)?.join(icon);
        let local = root.join("Game/bin/GateKit.dll");
        fs::create_dir_all(input.parent().unwrap())?;
        fs::write(&input, b"first")?;
        fs::write(&runtime, b"runtime")?;
        let _lock = crate::profile::lock(root)?;
        let resources = std::slice::from_ref(&effects);
        sync_resources(root, resources, Some(&runtime))?;
        crate::game_view::prepare(&crate::profile::resolve(source)?, root)?;
        assert_eq!(fs::read(&output)?, b"first");
        assert_eq!(fs::read(&local)?, b"runtime");
        assert!(!source.join("Data").join(icon).exists());
        assert!(!source.join("bin/GateKit.dll").exists());
        let colliding = project.with_file_name("second");
        let other = colliding.join("Public/pack/assets/effect.DDS");
        fs::create_dir_all(other.parent().unwrap())?;
        fs::write(other, b"conflict")?;
        assert!(sync_resources(root, &[effects.clone(), colliding], None).is_err());
        assert_eq!(fs::read(&output)?, b"first");
        fs::write(&input, b"updated")?;
        sync_resources(root, resources, None)?;
        assert_eq!(fs::read(&output)?, b"updated");
        assert!(!local.exists());
        fs::write(&output, b"user change")?;
        assert!(sync_resources(root, &[], None).is_err());
        assert_eq!(fs::read(&output)?, b"user change");
        fs::write(&output, b"updated")?;
        sync_resources(root, &[], None)?;
        assert!(!output.exists());
        assert_eq!(fs::read(input)?, b"updated");
        Ok(())
    })
}

#[test]
fn player_resources_refuse_links_and_other_owners() -> io::Result<()> {
    fixture(|_, root, project| {
        let effects = project.with_file_name("Effects");
        let icon = effects.join("Public/Pack/Icon.dds");
        let output = installation::data(root)?.join("Public/Pack/Icon.dds");
        fs::create_dir_all(icon.parent().unwrap())?;
        let original = project.with_file_name("original.dds");
        fs::write(&original, b"unchanged")?;
        fs::hard_link(&original, &icon)?;
        let resources = std::slice::from_ref(&effects);
        let _lock = crate::profile::lock(root)?;
        assert!(sync_resources(root, resources, None).is_err());
        fs::remove_file(&icon)?;
        fs::write(icon, b"new")?;
        let alias = project.with_file_name("alias");
        junction::create(&effects, &alias)?;
        let blocked = sync_resources(root, std::slice::from_ref(&alias), None);
        junction::delete(alias)?;
        assert!(blocked.is_err());
        assert!(!output.exists());
        fs::write(
            project,
            "[[files]]\nsource='original.dds'\ntarget='Data/Public/Pack/Icon.dds'\n",
        )?;
        sync(root, project)?;
        assert!(sync_resources(root, resources, None).is_err());
        sync_resources(root, &[], None)?;
        assert_eq!(fs::read(output)?, b"unchanged");
        Ok(())
    })
}

#[test]
fn zip_loose_update_and_reinstall() -> io::Result<()> {
    fixture(|source, root, project| {
        let base = project.parent().unwrap();
        let zip = base.join("package.zip");
        let data = "Data/Public/MyMod/Icon.dds";
        let dll = "bin/version.dll";
        let file = root.join("Game").join(dll);
        let icon = root.join("Game").join(data);
        let loose = root.join("Game/Data/Localization/Russian/MyMod.loca");
        fs::create_dir_all(base.join("local/Russian"))?;
        fs::write(base.join("local/Russian/MyMod.loca"), b"translations")?;
        let config = "[[files]]\nsource='package.zip'\n[[files]]\nsource='local'\ntarget='Data/Localization'\n";
        fs::write(project, config)?;
        let staging = root.join("GateKit/staging");
        fs::create_dir(&staging)?;
        fs::write(staging.join("private"), b"other")?;
        archive(
            &zip,
            &[
                (dll, "one"),
                (data, "icon"),
                ("bin/UI/Helper.exe", "ui"),
                ("Addon.pak", "pak"),
            ],
        )?;
        assert_eq!(deploy(root, project)?["changed"], 5);
        assert_eq!(deploy(root, project)?["unchanged"], 5);
        assert_eq!(fs::read(&file)?, b"one");
        assert_eq!(fs::read(&icon)?, b"icon");
        assert_eq!(fs::read(&loose)?, b"translations");
        assert_eq!(fs::read(root.join(PLAYER).join("Mods/Addon.pak"))?, b"pak");
        assert!(!source.join(data).exists() && !source.join(dll).exists());
        archive(&zip, &[(dll, "two")])?;
        assert_eq!(deploy(root, project)?["changed"], 4);
        assert_eq!(fs::read(&file)?, b"two");
        assert!(!icon.exists());
        fs::write(project, "")?;
        assert_eq!(deploy(root, project)?["managed"], 0);
        assert!(!file.exists() && !loose.exists());
        fs::write(project, config)?;
        assert_eq!(deploy(root, project)?["changed"], 2);
        assert_eq!(fs::read(staging.join("private"))?, b"other");
        assert!(!fs::read_dir(root.join("GateKit"))?.any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".unpack-")
        }));
        Ok(())
    })
}

#[test]
fn explicit_mod_order_preserves_original_and_respects_ownership() -> io::Result<()> {
    fixture(|_, root, project| {
        let settings = root
            .join(PLAYER)
            .join("PlayerProfiles/Public/modsettings.lsx");
        let original=br#"<save><region id="ModuleSettings"><node id="root"><children><node id="Mods"/></children></node></region></save>"#;
        let order=br#"<save><region id="ModuleSettings"><node id="root"><children><node id="ModOrder"><children><node id="Module"><attribute id="UUID" value="d9582df8-6eef-a756-117f-965e22007ff6"/></node></children></node><node id="Mods"><children><node id="ModuleShortDesc"><attribute id="UUID" value="d9582df8-6eef-a756-117f-965e22007ff6"/><attribute id="Name" value="Example"/></node></children></node></children></node></region></save>"#;
        let backup = root.join("GateKit/modsettings.original.lsx");
        fs::write(&settings, original)?;
        fs::write(project.with_file_name("modsettings.lsx"), order)?;
        fs::write(project.with_file_name("Example.pak"), b"pak")?;
        let pak = "[[files]]\nsource='Example.pak'\n";
        fs::write(project, pak)?;
        deploy(root, project)?;
        assert_eq!(fs::read(&settings)?, original);
        assert!(!backup.exists());
        let config = format!("{pak}[[files]]\nsource='modsettings.lsx'\n");
        fs::write(project, &config)?;
        fs::write(&backup, original)?;
        assert!(deploy(root, project).is_err());
        assert_eq!(fs::read(&backup)?, original);
        assert_eq!(fs::read(&settings)?, original);
        fs::remove_file(&backup)?;
        deploy(root, project)?;
        assert_eq!(fs::read(&settings)?, order);
        assert_eq!(fs::read(&backup)?, original);
        assert_eq!(deploy(root, project)?["changed"], 0);
        let other = project.with_file_name("other.toml");
        fs::write(&other, "[[files]]\nsource='modsettings.lsx'\n")?;
        assert!(deploy(root, &other).is_err());
        fs::write(project, pak)?;
        deploy(root, project)?;
        assert_eq!(fs::read(&settings)?, original);
        assert!(!backup.exists());
        let changed = [original.as_slice(), b"\r\n"].concat();
        fs::write(&settings, &changed)?;
        archive(
            &project.with_file_name("order.zip"),
            &[
                ("modsettings.lsx", std::str::from_utf8(order).unwrap()),
                ("Example.pak", "pak"),
            ],
        )?;
        fs::write(project, "[[files]]\nsource='order.zip'\n")?;
        deploy(root, project)?;
        assert_eq!(fs::read(&settings)?, order);
        fs::write(&settings, b"user change")?;
        assert!(deploy(root, project).is_err());
        assert_eq!(fs::read(&settings)?, b"user change");
        assert_eq!(fs::read(&backup)?, changed);
        Ok(())
    })
}

#[test]
fn bad_inputs_never_erase_existing_files() -> io::Result<()> {
    fixture(|_, root, project| {
        let zip = project.with_file_name("package.zip");
        fs::write(project, "[[files]]\nsource='package.zip'\n")?;
        for invalid in [
            "../x",
            "bin/../x",
            "bin/Version.DLL",
            "Data/Game.pak",
            "bin/SDL2.dll",
            "modsettings.lsx",
        ] {
            archive(&zip, &[("bin/version.dll", "first"), (invalid, "second")])?;
            assert!(deploy(root, project).is_err(), "{invalid}");
            assert!(!root.join("Game/bin/version.dll").exists());
        }
        let tx = root.join("GateKit/transaction");
        fs::create_dir(&tx)?;
        fs::write(tx.join("other"), b"foreign data")?;
        archive(&zip, &[("bin/version.dll", "first")])?;
        assert!(deploy(root, project).is_err());
        assert_eq!(fs::read(tx.join("other"))?, b"foreign data");
        Ok(())
    })
}

#[test]
#[ignore = "requires the verified Steam bink2w64.dll, no image is executed"]
fn loader_restore_uses_only_the_verified_private_copy() -> io::Result<()> {
    let game = installation::discover()?;
    let stock = game.join(LOADER);
    let sha = digest(&stock)?;
    assert_eq!(sha, installation::stock_images()["bink2w64.dll"]);
    fixture(|_, root, project| {
        let _lock = crate::profile::lock(root)?;
        let mut dest = Destination::ordinary(root)?;
        dest.player = Some(root.join("Home"));
        let owner = root.join("GateKit/package-resources");
        let file = dest.path(LOADER)?;
        let backup = dest.path(ORIGINAL_DLL)?;
        crate::place_artifact(&stock, &file, &sha)?;
        let loader = project.with_file_name("fixture.dll");
        fs::write(&loader, b"inert loader")?;
        let mut inputs = BTreeMap::from([(LOADER.to_owned(), (loader.clone(), digest(&loader)?))]);
        assert!(transaction::apply(&dest, &owner, &receipt(root)?, &inputs).is_err());
        assert_eq!(digest(&file)?, sha);
        inputs.insert(ORIGINAL_DLL.to_owned(), (stock.clone(), sha.clone()));
        transaction::apply(&dest, &owner, &receipt(root)?, &inputs)?;
        assert_eq!(digest(&backup)?, sha);
        assert_eq!(digest(&file)?, digest(&loader)?);
        assert!(!same_file::is_same_file(&backup, &stock)?);
        let old = receipt(root)?;
        fs::write(&backup, b"foreign")?;
        assert!(transaction::apply(&dest, &owner, &old, &BTreeMap::new()).is_err());
        assert_eq!(fs::read(&backup)?, b"foreign");
        fs::copy(&stock, &backup)?;
        let late = project.with_file_name("late");
        fs::write(&late, b"changed")?;
        let conflict = BTreeMap::from([("bin/z.dll".into(), (late, sha.clone()))]);
        assert!(transaction::apply(&dest, &owner, &old, &conflict).is_err());
        assert_eq!(old, receipt(root)?);
        assert_eq!(digest(&backup)?, sha);
        assert_eq!(digest(&file)?, digest(&loader)?);
        transaction::apply(&dest, &owner, &old, &BTreeMap::new())?;
        assert_eq!(digest(&file)?, sha);
        assert_eq!(digest(&stock)?, sha);
        assert!(!backup.try_exists()?);
        assert!(receipt(root)?.is_empty());
        Ok(())
    })
}

#[test]
fn stats_projection_reuses_exact_source_and_retires_only_owned_files() -> io::Result<()> {
    fixture(|_, root, _| {
        use gatekit_packages::resources::{Decision, Index};
        use gatekit_packages::stats::{Catalog, OWNER, key};
        let path = "Public/Pulse/Stats/Generated/Data/Spell_Pulse.txt";
        let target = format!("Data/{path}");
        let raw = "new entry \"Pulse\"\r\ntype \"SpellData\"\r\nusing \"Pulse\"\r\ndata \"UseCosts\" \"ActionPoint:1\"\r\n";
        let source = root.join("source.txt");
        fs::write(&source, raw)?;
        let build = |choices: &[Decision]| {
            let mut input = Catalog::default();
            input.add(OWNER,"Public/Base/Stats/Generated/Data/Spell_Basic.txt",b"new entry \"Pulse\"\ntype \"SpellData\"\ndata \"UseCosts\" \"BonusActionPoint:1\"\n".to_vec())?;
            input.add("example/pulse", path, raw.as_bytes().to_vec())?;
            input.finish(
                [OWNER, "example/pulse"]
                    .into_iter()
                    .map(|package| Index {
                        package: package.into(),
                        ..Default::default()
                    })
                    .collect(),
                choices,
            )
        };
        let pick = build(&[])?
            .resolution
            .choose(&key("Pulse"), &["UseCosts".into()], OWNER, 0)?;
        let dest = Destination::ordinary(root)?;
        let owner = root.join("GateKit/package-resources");
        let publish = |loose: bool| -> io::Result<()> {
            let old = receipt(root)?;
            let mut files = Collect::new(root);
            files.previous = Some((&dest, &old));
            if loose {
                files.file(&target, source.clone())?
            }
            let mut imported = BTreeSet::new();
            files.publish_stats(
                build(std::slice::from_ref(&pick))?.into_parts().2,
                &mut imported,
            )?;
            transaction::apply_local(
                &dest,
                &owner,
                &old,
                &files.items,
                &imported,
                &files.projections,
            )?;
            Ok(())
        };
        publish(false)?;
        publish(true)?;
        let served = dest.path(&target)?;
        let expected = raw.replace("ActionPoint", "BonusActionPoint");
        assert_eq!(fs::read_to_string(&served)?, expected);
        assert_eq!(fs::read_to_string(&source)?, raw);
        fs::write(&source, "unrelated")?;
        assert!(publish(true).is_err());
        assert_eq!(fs::read_to_string(&served)?, expected);
        transaction::apply(&dest, &owner, &receipt(root)?, &BTreeMap::new())?;
        assert!(!served.try_exists()?);
        assert_eq!(fs::read_to_string(&source)?, "unrelated");
        Ok(())
    })
}
