use super::*;
use std::{fs, io::Cursor};

use gatekit_session::BUILD;

pub(crate) struct Fixture(pub(crate) PathBuf);
impl Fixture {
    pub(crate) fn new() -> io::Result<Self> {
        let target = std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into());
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(target);
        let root = crate::profile::resolve(&parent)?
            .join(format!("gatekit-packages-{}", crate::profile::unique()?));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }
    fn directory(&self, name: &str) -> io::Result<PathBuf> {
        let path = self.0.join(name);
        fs::create_dir(&path)?;
        Ok(path)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if crate::profile::resolve(&self.0).as_ref().ok() == Some(&self.0) {
            fs::remove_dir_all(&self.0).expect("remove the owned package test fixture");
        }
    }
}

fn manifest(id: &str, extra: &str) -> String {
    format!(
        r#"id = "{id}"
title = "Small fixture"
author = "GateKit"
version = "1.2.0"
description = "A fixture"
api = 2
builds = [{BUILD}]
side = "client"
{extra}
"#
    )
}

pub(crate) fn data(path: &Path, id: &str, extra: &str) -> io::Result<()> {
    fs::create_dir(path)?;
    let m = manifest(id, &format!("{extra}\n[resources]\nrules = \"data.txt\""));
    fs::write(path.join("manifest.toml"), m)?;
    fs::write(path.join("data.txt"), b"v1")
}

#[test]
fn effect_packages_require_loose_public_files() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let package = fixture.directory("EffectsMod")?;
    let effects = package.join("Effects/Public");
    fs::create_dir_all(&effects)?;
    fs::write(
        package.join("manifest.toml"),
        manifest("demo/effects", "[resources]\neffects = \"Effects\""),
    )?;
    fs::write(package.join("Effects/outside.lsf"), b"outside")?;
    assert!(verify(&package).is_err());
    fs::write(effects.join("Glow.lsfx"), b"effect")?;
    verify(&package)?;
    fs::write(effects.join("Extra.PaK"), b"archive")?;
    assert!(verify(&package).is_err());
    Ok(())
}

#[test]
fn package_locales_validate_inactive_files_before_activation() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let package = fixture.directory("Demo_Equipment")?;
    let locales = package.join("Locales");
    fs::create_dir(&locales)?;
    fs::write(
        package.join("manifest.toml"),
        manifest("demo/equipment", "[resources]\nlocales = 'Locales'"),
    )?;
    let en = locales.join("en.json");
    let ru = locales.join("ru.json");
    let master = r#"{"mod":{"title":"Equipment"},"exports":{"mod.title":{}}}"#;
    fs::write(&en, master)?;
    fs::write(&ru, master)?;
    let error = verify(&package).expect_err("Exports outside en.json");
    assert!(error.to_string().contains("ru.json"));
    fs::write(&ru, r#"{"mod":{"title":"Снаряжение"}}"#)?;
    assert_eq!(verify(&package)?.manifest.title, "Equipment");
    fs::write(
        &en,
        r#"{"mod":{"title":"Equipment"},"item":"Equip {name}"}"#,
    )?;
    verify(&package)?;
    fs::write(&ru, r#"{"item":"Надеть {other}"}"#)?;
    assert!(
        verify(&package)
            .unwrap_err()
            .to_string()
            .contains("ru.json")
    );
    fs::write(&ru, r#"{"item":"Надеть {name}"}"#)?;
    verify(&package)?;
    fs::write(&ru, r#"{"mod":{"title":" "}}"#)?;
    assert!(verify(&package).is_err());

    let overlay = fixture.directory("Demo_Translation")?;
    fs::write(
        overlay.join("manifest.toml"),
        manifest("demo/translation", "[resources]\nlocales = 'Locales'"),
    )?;
    fs::create_dir(overlay.join("Locales"))?;
    let ru = overlay.join("Locales/ru.json");
    let translation = r#"{"overrides":{"demo/equipment":{"mod":{"title":"Снаряжение"}}}}"#;
    fs::write(&ru, translation)?;
    verify(&overlay)?;
    fs::write(&ru, translation.replace("Снаряжение", " "))?;
    assert!(verify(&overlay).is_err());
    fs::write(&ru, r#"{"variants":{"female":{"name":"Имя"}}}"#)?;
    assert!(verify(&overlay).is_err());
    Ok(())
}

#[test]
fn sdk_samples_and_strict_manifest() -> io::Result<()> {
    let examples = crate::project::author::samples::examples();
    assert!(
        verify(&examples.join("resources"))?
            .manifest
            .resources
            .contains_key("locales")
    );
    assert!(verify(&examples.join("data"))?.manifest.entry.is_none());
    let text = manifest("company/mod", "entry = \"main.wasm\"");
    for malformed in [
        text.replace("entry = ", "entry_point = "),
        text.replace("company/mod", "Example/mod"),
        text.replace("company/mod", "company/aux"),
        text.replace("company/mod", "mod"),
        text.replace("1.2.0", "stable"),
        text.replace("client", "both"),
        text.replace("main.wasm", "../main.wasm"),
        text.replace("main.wasm", "C:/main.wasm"),
        text.replace("main.wasm", "main.wasm:stream"),
        text.replace("main.wasm", "COM¹.txt"),
        text.replace("main.wasm", "name. /main.wasm"),
        format!("{text}[dependencies]\n\"a/b\" = \"???\""),
        format!("{text}conflicts = [\"company/mod\"]"),
    ] {
        assert!(
            validate::manifest(malformed.as_bytes()).is_err(),
            "{malformed}"
        );
    }
    Ok(())
}

#[test]
fn private_loaders_validate_destinations_and_follow_explicit_selection() -> io::Result<()> {
    let f = Fixture::new()?;
    let mods = f.directory("GateKitMods")?;
    let state = f.directory("state")?;
    let pack = mods.join("Loader");
    fs::create_dir(&pack)?;
    let id = "demo/loader";
    let config = pack.join("manifest.toml");
    fs::write(pack.join("DWrite.dll"), dll())?;
    fs::write(pack.join("settings.json"), b"{}")?;
    for dest in [
        "bin/steam_api64.dll",
        "bin/GateKit.dll",
        "bin/SDL2.dll",
        "bin/galaxy64.dll",
        "bin/bink2w64_original.dll",
        "bin/bg3.exe",
        "bin/../DWrite.dll",
        "Data/Public/DWrite.dll",
    ] {
        fs::write(
            &config,
            manifest(id, &format!("[deploy]\n'{dest}'='DWrite.dll'")),
        )?;
        assert!(verify(&pack).is_err(), "{dest}");
    }
    fs::write(
        &config,
        manifest(
            id,
            "[deploy]\n'bin/DWrite.dll'='DWrite.dll'\n'bin/Loader/settings.json'='settings.json'",
        ),
    )?;
    let p = verify(&pack)?;
    assert!(p.manifest.is_native());
    set_enabled(&mods, &state, id, true)?;
    assert_eq!(catalog(&mods, &state, BUILD)?.packages.len(), 1);
    fs::write(pack.join("settings.json"), b"{ }")?;
    assert_eq!(catalog(&mods, &state, BUILD)?.packages.len(), 1);
    assert!(pin(&p).is_err());
    Ok(())
}
#[test]
fn identifiers_are_stable_and_names_only_advise() -> io::Result<()> {
    for bad in [
        "aux/demo",
        "kit/com1",
        "kit/one--two",
        "kit/mod-",
        "kit/-foo",
        "x/a/b",
        "A/b",
        "a-/b",
    ] {
        assert!(validate::id(bad).is_err(), "{bad}");
    }
    assert_eq!(
        gatekit_sdk::package_name("fixture/test-provider").as_deref(),
        Some("Fixture_TestProvider")
    );
    let f = Fixture::new()?;
    let mods = f.directory("mods")?;
    let state = f.directory("state")?;
    let root = mods.join("Demo_OneTwo");
    data(&root, "demo/one-two", "")?;
    let p = verify(&root)?;
    assert!(p.warnings.is_empty());
    set_enabled(&mods, &state, &p.manifest.id, true)?;
    let new = mods.join("000");
    fs::rename(root, &new)?;
    let p2 = verify(&new)?;
    assert_eq!(p.sha256, p2.sha256);
    assert!(!p2.warnings.is_empty());
    data(&mods.join("Second"), "demo/onetwo", "")?;
    assert!(
        catalog(&mods, &state, BUILD)?.packages[0]
            .warnings
            .iter()
            .any(|s| s.contains("demo/onetwo"))
    );
    Ok(())
}

#[test]
fn an_incomplete_duplicate_prevents_activation() -> io::Result<()> {
    let f = Fixture::new()?;
    let mods = f.directory("mods")?;
    let state = f.directory("state")?;
    let id = "publisher/example";
    data(&mods.join("Complete"), id, "")?;
    set_enabled(&mods, &state, id, true)?;
    data(&mods.join("Partial"), id, "")?;
    fs::remove_file(mods.join("Partial/data.txt"))?;
    let view = catalog(&mods, &state, BUILD)?;
    assert!(view.packages.is_empty());
    assert_eq!(view.disabled.len(), 2);
    assert!(view.disabled.iter().all(|d| d.selected));
    assert!(
        view.disabled
            .iter()
            .all(|d| d.reason.contains("Complete") && d.reason.contains("Partial"))
    );
    Ok(())
}

#[test]
fn priority_breaks_ready_ties_without_reversing_dependencies() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let mods = fixture.directory("mods")?;
    let state = fixture.directory("A")?;
    for (folder, id, extra) in [
        ("zzz", "a/a", "[dependencies]\n\"z/z\"=\"^1\""),
        ("yyy", "b/b", "load_before=[\"z/z\"]"),
        ("xxx", "z/z", ""),
        ("ccc", "d/d", "load_after=[\"e/e\"]"),
        ("aaa", "e/e", "load_after=[\"d/d\"]"),
    ] {
        data(&mods.join(folder), id, extra)?;
        set_enabled(&mods, &state, id, true)?;
    }
    let ids = |c: &Catalog| {
        c.packages
            .iter()
            .map(|p| p.manifest.id.clone())
            .collect::<Vec<_>>()
    };
    let mut view = catalog(&mods, &state, BUILD)?;
    assert_eq!(
        view.rules
            .iter()
            .filter(|r| r.state == RuleState::Cycle)
            .count(),
        2
    );
    assert_eq!(ids(&view), ["b/b", "d/d", "e/e", "z/z", "a/a"]);
    let order = ["a/a", "z/z", "b/b"].map(str::to_owned);
    view.rank(&order)?;
    assert_eq!(ids(&view), ["z/z", "a/a", "b/b", "d/d", "e/e"]);
    assert!(
        view.rules
            .iter()
            .any(|r| r.state == RuleState::Superseded && r.source == RuleSource::Author)
    );
    set_enabled(&mods, &state, "z/z", false)?;
    let view = catalog(&mods, &state, BUILD)?;
    assert!(view.rules.iter().any(|r| r.state == RuleState::Inactive));
    assert!(!ids(&view).contains(&"a/a".to_owned()));
    Ok(())
}

#[test]
fn entry_points_require_a_supported_module_and_data_excludes_executables() -> io::Result<()> {
    let f = Fixture::new()?;
    let path = f.directory("Unknown")?;
    for entry in ["module.wasm.txt", "module.dll.json", "module"] {
        fs::write(
            path.join("manifest.toml"),
            manifest("example/unknown", &format!("entry='{entry}'")),
        )?;
        fs::write(path.join(entry), b"invalid")?;
        assert!(verify(&path).is_err());
        fs::remove_file(path.join(entry))?;
    }
    let folder = f.0.join("Rules");
    data(&folder, "example/rules", "")?;
    fs::write(folder.join("helper.dll"), b"ignored")?;
    assert!(verify(&folder).is_err());
    fs::remove_file(folder.join("helper.dll"))?;
    fs::remove_file(folder.join("data.txt"))?;
    assert!(
        verify(&folder)
            .unwrap_err()
            .to_string()
            .contains("Missing package resource")
    );
    Ok(())
}

#[test]
fn valid_webp_is_decoded_and_invalid_or_excessive_art_is_rejected() -> io::Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("Artwork");
    data(&path, "example/art", "icon = \"selection.webp\"")?;
    let icon = path.join("selection.webp");
    for width in [4, 4097] {
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(width, 2)
            .write_to(&mut cursor, image::ImageFormat::WebP)
            .map_err(io::Error::other)?;
        fs::write(&icon, cursor.get_ref())?;
        assert_eq!(verify(&path).is_ok(), width == 4);
    }
    fs::write(&icon, b"RIFF\0\0\0\0WEBP")?;
    assert!(
        verify(&path)
            .unwrap_err()
            .to_string()
            .contains("Invalid WebP")
    );
    fs::File::create(&icon)?.set_len((8 << 20) + 1)?;
    assert!(verify(&path).unwrap_err().to_string().contains("exceeds"));
    Ok(())
}

#[test]
fn gkm_rejects_aliases_traversal_links_duplicates_and_local_mismatch() -> io::Result<()> {
    let f = Fixture::new()?;
    let root = f.0.join("Data");
    data(&root, "demo/data", "")?;
    fs::write(root.join("copy.txt"), b"secondary")?;
    fs::write(root.join("copy"), b"parent")?;
    let path = f.0.join("input.gkm");
    gatekit_session::packages::pack(&root, &path)?;
    verify(&path)?;
    let good = fs::read(&path)?;
    let offsets = good
        .windows(8)
        .enumerate()
        .filter_map(|(i, s)| {
            (s == b"copy.txt"
                && ((i >= 30 && &good[i - 30..i - 26] == b"PK\x03\x04")
                    || (i >= 46 && &good[i - 46..i - 42] == b"PK\x01\x02")))
                .then_some(i)
        })
        .collect::<Vec<_>>();
    assert_eq!(offsets.len(), 2);
    let reject = |bytes: &[u8], reason: &str| -> io::Result<()> {
        fs::write(&path, bytes)?;
        let err = verify(&path).unwrap_err().to_string();
        assert!(err.contains(reason), "{err} (expected {reason})");
        Ok(())
    };
    for name in [
        "data.txt",
        "DATA.TXT",
        "copy/abc",
        "AUX.file",
        "../x.txt",
        "a:stream",
        "/foo.txt",
        "foo.txt.",
        "a//b.txt",
        "a\\bb.txt",
    ] {
        let mut bytes = good.clone();
        for &i in &offsets {
            bytes[i..i + 8].copy_from_slice(name.as_bytes());
        }
        let conflict = matches!(name, "data.txt" | "DATA.TXT" | "copy/abc");
        reject(
            &bytes,
            if conflict {
                "Conflicting member path"
            } else {
                "Invalid path component"
            },
        )?;
    }
    let mut bytes = good.clone();
    bytes[offsets[0]] = b'B';
    reject(&bytes, "ZIP local name")?;
    let central = offsets[1] - 46;
    for (field, mask) in [(39, 4), (41, 0xa0)] {
        let mut bytes = good.clone();
        bytes[central + field] |= mask;
        reject(&bytes, "Unsafe or unsupported ZIP member")?;
    }
    Ok(())
}

#[test]
fn same_package_by_folder_and_gkm_is_transactional_and_preserves_changes() -> io::Result<()> {
    let f = Fixture::new()?;
    let path = f.0.join("Cards");
    data(&path, "demo/cards", "")?;
    let archive = f.0.join("cards.gkm");
    gatekit_session::packages::pack(&path, &archive)?;
    let expected = verify(&path)?;
    assert_eq!(verify(&archive)?.sha256, expected.sha256);
    let mods = f.0.join("GateKitMods");
    let package = install(&mods, &archive, false)?;
    assert_eq!(expected.sha256, package.sha256);
    assert_eq!(verify(&package.root)?.sha256, expected.sha256);
    assert!(install(&mods, &path, false).is_err());
    let state = f.directory("state")?;
    let id = "demo/cards";
    assert!(catalog(&mods, &state, BUILD)?.packages.is_empty());
    set_enabled(&mods, &state, id, true)?;
    assert_eq!(catalog(&mods, &state, BUILD)?.packages.len(), 1);
    assert!(
        catalog(&mods, &f.0.join("guest"), BUILD)?
            .packages
            .is_empty()
    );
    assert!(catalog(&mods, &state, BUILD + 1)?.packages.is_empty());
    let pin1 = pin(&package)?;
    let pin2 = pin(&package)?;
    assert!(fs::write(package.root.join("data.txt"), b"changed").is_err());
    assert!(uninstall(&mods, id).is_err());
    fs::write(path.join("data.txt"), b"v2")?;
    fs::create_dir_all(path.join("more/empty"))?;
    assert!(install(&mods, &path, true).is_err());
    drop((pin1, pin2));
    let old = package.sha256.as_str();
    let new = verify(&path)?.sha256;
    assert!(install_reviewed(&mods, &path, true, Some(old), Some(old)).is_err());
    assert!(install_reviewed(&mods, &path, true, Some(&new), Some(&new)).is_err());
    assert_eq!(verify(&package.root)?.sha256, old);
    let update = install_reviewed(&mods, &path, true, Some(&new), Some(old))?;
    assert!(uninstall_reviewed(&mods, id, Some(old)).is_err());
    assert_ne!(package.sha256, update.sha256);
    assert_eq!(fs::read(update.root.join("data.txt"))?, b"v2");
    assert!(update.root.join("more/empty").is_dir());
    assert!(pin(&package).is_err());
    set_enabled(&mods, &state, id, false)?;
    assert!(catalog(&mods, &state, BUILD)?.packages.is_empty());
    let unowned = package.root.join("user.txt");
    fs::write(&unowned, b"keep")?;
    assert!(install(&mods, &archive, true).is_err());
    assert!(uninstall(&mods, id).is_err());
    assert_eq!(fs::read(&unowned)?, b"keep");
    fs::remove_file(unowned)?;
    uninstall(&mods, id)?;
    assert!(!package.root.exists());
    assert!(path.exists() && archive.exists());
    recover(&mods)?;
    Ok(())
}

#[test]
fn manual_install_cannot_be_claimed_and_links_are_rejected() -> io::Result<()> {
    let f = Fixture::new()?;
    let mods = f.directory("GateKitMods")?;
    let source = f.0.join("Source");
    let manual = mods.join("Manual");
    let id = "author/rules";
    data(&manual, id, "")?;
    data(&source, id, "")?;
    assert!(install(&mods, &source, true).is_err());
    assert!(uninstall(&mods, id).is_err());
    assert!(install(&source.join("GateKitMods"), &source, false).is_err());
    assert!(!source.join("GateKitMods").exists());
    let outside = f.directory("Outside")?;
    let file = outside.join("external");
    fs::write(&file, b"preserve")?;
    fs::hard_link(&file, manual.join("alias")).expect("create fixture hard link");
    assert!(verify(&manual).is_err());
    fs::remove_file(manual.join("alias"))?;
    junction::create(&outside, manual.join("alias")).expect("create fixture junction");
    let result = verify(&manual);
    junction::delete(manual.join("alias")).expect("remove fixture junction");
    assert!(result.is_err());
    assert_eq!(fs::read(file)?, b"preserve");
    Ok(())
}

// Headers, one section and a single export. No machine code.
mod contract_image;
pub(crate) use contract_image::dll;
use contract_image::dll_with_contracts;

#[test]
fn retained_native_references_merge_with_dynamic_requirements() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.directory("Native")?;
    let entry = root.join("native.dll");
    fs::write(
        root.join("manifest.toml"),
        manifest(
            "example/consumer",
            "entry='native.dll'\n[[contracts.imports]]\noperation='example/lamp/query'\ngeneration=1\noptional=true",
        ),
    )?;
    let data = b"GK1\toptional\texample/lamp/query\t1\tGauge\tmod:1\n\0\0\
        GK1\trequired\texample/lamp/query\t1\tLight\tmod:2\n\
        GK1\texport\texample/consumer/test\t1\t\tmod:3\n\0";
    fs::write(&entry, dll_with_contracts(data))?;
    let result = verify(&root)?.manifest.contracts;
    assert_eq!(result.imports.len(), 1);
    assert_eq!(result.exports.len(), 1);
    let item = &result.imports[0];
    assert!(!item.optional);
    assert_eq!(item.feature, "Light");
    assert_eq!(item.source.as_deref(), Some("mod:2"));
    for bad in [
        b"GK1\trequired\texample/lamp/query\t01\t\tmod:1\n".as_slice(),
        b"GK1\texport\texample/lamp/query\t1\t\tmod:2\n",
        b"GK1\trequired\texample/lamp/query\t1\t\tmod:1",
    ] {
        fs::write(&entry, dll_with_contracts(bad))?;
        assert!(verify(&root).is_err(), "{bad:?}");
    }
    Ok(())
}

mod service_imports {
    use super::*;
    use contracts::Status;
    include!("../../../../sdk/examples/first/lamp.rs");

    #[test]
    fn missing_optional_service_keeps_independent_imports_active() -> io::Result<()> {
        let fixture = Fixture::new()?;
        let generated = fixture.directory("Generated")?;
        let root = fixture.directory("Consumer")?;
        let optional = "example/dimmer/light.adjust";
        lamp::SERVICE.generate(&generated)?;
        fs::write(
            root.join("manifest.toml"),
            manifest("example/lights", "entry='lights.dll'"),
        )?;
        let records = format!(
            "GK1\toptional\t{optional}\t1\tDimmer\tlib.rs:15\nGK1\trequired\t{}\t{}\tLamp\tlib.rs:20\n",
            lamp::OPERATION,
            lamp::GENERATION,
        );
        fs::write(
            root.join("lights.dll"),
            dll_with_contracts(records.as_bytes()),
        )?;
        let provider = fixture.directory("Provider")?;
        fs::write(provider.join("first.dll"), dll())?;
        fs::write(
            provider.join("manifest.toml"),
            manifest(
                "gatekit/first",
                &format!(
                    "entry='first.dll'\n{}",
                    fs::read_to_string(generated.join("exports.toml"))?
                ),
            ),
        )?;
        let packages = [verify(&provider)?, verify(&root)?];
        let graph = operations(&packages);
        let missing = graph.reverse(optional).next().unwrap();
        assert_eq!(missing.status, Status::MissingPackage);
        assert!(missing.import.optional);
        assert!(graph.blocked.is_empty());
        assert_eq!(
            graph.dependencies("example/lights").collect::<Vec<_>>(),
            ["gatekit/first"]
        );
        let available = graph.reverse(lamp::OPERATION).next().unwrap();
        assert_eq!(available.status, Status::Available);
        assert_eq!(available.import.source.as_deref(), Some("lib.rs:20"));
        Ok(())
    }
}

#[test]
fn compiled_reference_needs_a_provider_and_surfaces_probe_failure() -> io::Result<()> {
    use contracts::Status;
    use gatekit_sdk::visibility::OPERATION as EQUIPMENT_VISIBILITY;
    let fixture = Fixture::new()?;
    let root = fixture.directory("Consumer")?;
    fs::write(
        root.join("manifest.toml"),
        manifest("example/gear", "entry='gear.dll'"),
    )?;
    let records = format!("GK1\trequired\t{EQUIPMENT_VISIBILITY}\t1\tVisibility\tlib.rs:1\n");
    fs::write(
        root.join("gear.dll"),
        dll_with_contracts(records.as_bytes()),
    )?;
    let packages = [verify(&root)?];
    let report = operations(&packages);
    assert_eq!(report.links.len(), 1);
    assert_eq!(report.links[0].provider, None);
    assert_eq!(report.links[0].status, Status::MissingOperation);
    assert_eq!(report.links[0].import.source.as_deref(), Some("lib.rs:1"));
    assert!(packages[0].manifest.required_packages(&report).is_empty());
    let contract = report.links[0].import.contract();
    let provider = fixture.directory("Provider")?;
    let declaration = format!(
        "entry='provider.dll'\n[[contracts.exports]]\noperation='{EQUIPMENT_VISIBILITY}'\ngeneration=1"
    );
    fs::write(provider.join("provider.dll"), dll())?;
    fs::write(
        provider.join("manifest.toml"),
        manifest("example/provider", &declaration),
    )?;
    assert!(verify(&provider).is_err());
    fs::write(
        provider.join("manifest.toml"),
        manifest(
            "example/provider",
            &format!("engine_provider=true\n{declaration}"),
        ),
    )?;
    let p = verify(&provider)?;
    let mut candidate = p.manifest.candidate();
    let report = contracts::inspect(&[candidate.clone(), packages[0].manifest.candidate()]);
    assert_eq!(report.links[0].status, Status::Available);
    assert_eq!(
        report.dependencies("example/gear").collect::<Vec<_>>(),
        ["example/provider"]
    );
    candidate.probe_failed(&contract, "Probe changed");
    let report = contracts::inspect(&[candidate, packages[0].manifest.candidate()]);
    assert_eq!(report.links[0].status, Status::ProbeFailed);
    assert!(report.blocked["example/gear"].contains("Probe changed"));
    Ok(())
}

#[test]
#[ignore = "set GATEKIT_NATIVE_SAMPLES to the release directory containing first.dll and second.dll"]
fn compiled_native_service_is_checked_without_source_or_loading_a_library() -> io::Result<()> {
    use contracts::Status;
    let samples = PathBuf::from(std::env::var_os("GATEKIT_NATIVE_SAMPLES").unwrap());
    let fixture = Fixture::new()?;
    let compiled = |name: &str| -> io::Result<Package> {
        let folder = fixture.directory(name)?;
        fs::write(
            folder.join("manifest.toml"),
            manifest(&format!("gatekit/{name}"), "entry='module.dll'"),
        )?;
        fs::copy(
            samples.join(format!("{name}.dll")),
            folder.join("module.dll"),
        )?;
        verify(&folder)
    };
    let consumer = compiled("second")?;
    let report = operations(std::slice::from_ref(&consumer));
    let link = &report.links[0];
    assert_eq!(link.status, Status::MissingPackage);
    assert_eq!(link.import.operation, "gatekit/first/lamp.adjust");
    assert_eq!(link.import.feature, "Startup brightness");
    assert!(link.import.source.as_ref().unwrap().starts_with("second:"));
    let mut provider = compiled("first")?;
    let report = operations(&[provider.clone(), consumer.clone()]);
    assert_eq!(report.links[0].status, Status::Available);
    assert_eq!(report.links[0].provider.as_deref(), Some("gatekit/first"));
    // Model an update from its metadata alone. Re-check the original binary.
    provider.manifest.contracts.exports[0].generation += 1;
    let report = operations(&[provider, verify(&consumer.root)?]);
    assert_eq!(report.links[0].status, Status::IncompatibleGeneration);
    let error = &report.blocked["gatekit/second"];
    for text in [
        "gatekit/first/lamp.adjust",
        "v1",
        "v2",
        "Startup brightness",
    ] {
        assert!(error.contains(text), "{error}");
    }
    Ok(())
}

#[test]
fn engine_exports_require_a_binding_before_activation() -> io::Result<()> {
    use gatekit_sdk::{equipment, ui};
    let fixture = Fixture::new()?;
    let root = fixture.directory("Provider")?;
    fs::write(root.join("provider.dll"), dll())?;
    for op in [
        equipment::visibility::OPERATION,
        equipment::withdraw::OPERATION,
        equipment::receipt::OPERATION,
        ui::observe::OPERATION,
    ] {
        let write = |engine| {
            fs::write(
                root.join("manifest.toml"),
                manifest(
                    "example/provider",
                    &format!(
                        "entry='provider.dll'\nengine_provider={engine}\n[[contracts.exports]]\noperation='{op}'\ngeneration=1"
                    ),
                ),
            )
        };
        write(false)?;
        let message = verify(&root).unwrap_err().to_string();
        assert!(
            message.contains(op) && message.contains("engine_provider"),
            "{message}"
        );
        write(true)?;
        verify(&root)?;
    }
    Ok(())
}

#[test]
fn unknown_build_keeps_portable_packages_and_blocks_explicit_requirements() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let mods = fixture.directory("GateKitMods")?;
    let state = fixture.directory("state")?;
    let portable = mods.join("Portable");
    data(&portable, "fixture/portable", "")?;
    let declaration = portable.join("manifest.toml");
    fs::write(
        &declaration,
        fs::read_to_string(&declaration)?.replace(&format!("builds = [{BUILD}]"), ""),
    )?;
    data(&mods.join("Pinned"), "fixture/pinned", "")?;
    let ids = ["fixture/portable", "fixture/pinned"];
    select(&mods, &state, ids, true)?;
    let known = catalog(&mods, &state, BUILD)?;
    assert_eq!(known.build, Some(BUILD));
    assert_eq!(known.packages.len(), 2);
    let unknown = catalog(&mods, &state, None)?;
    assert_eq!(unknown.build, None);
    assert_eq!(unknown.packages.len(), 1);
    assert_eq!(unknown.packages[0].manifest.id, ids[0]);
    assert_eq!(unknown.disabled.len(), 1);
    let pinned = &unknown.disabled[0];
    assert!(pinned.selected);
    assert!(pinned.reason.contains("Unknown game build"));
    assert!(pinned.reason.contains(&BUILD.to_string()));
    let candidate = pinned.package.as_ref().unwrap();
    let preview = preview_enable(&mods, &state, None, &[candidate])?;
    assert_eq!(preview.disabled[0].reason, pinned.reason);
    assert_eq!(catalog(&mods, &state, BUILD)?.packages.len(), 2);
    Ok(())
}

#[test]
fn operation_only_consumers_can_omit_builds_but_engine_providers_cannot() -> io::Result<()> {
    let declaration = manifest("example/consumer", "entry='client.dll'")
        .replace(&format!("builds = [{BUILD}]"), "");
    let consumer = validate::manifest(declaration.as_bytes())?;
    assert!(consumer.supports_build(BUILD + 1));
    for bad in [
        format!("{declaration}engine_provider=true"),
        format!("{declaration}[resources]\nchanges='Changes.toml'"),
        format!(
            "{declaration}[[contracts.exports]]\noperation='another/service/test'\ngeneration=1"
        ),
        format!(
            "{declaration}[[contracts.imports]]\noperation='gatekit/equipment.visibility'\ngeneration=0"
        ),
        manifest(
            "example/non-native",
            "entry='main.wasm'\nengine_provider=true",
        ),
        manifest(
            "example/non-native",
            "entry='main.wasm'\n[[contracts.exports]]\noperation='example/non-native/test'\ngeneration=1",
        ),
    ] {
        assert!(validate::manifest(bad.as_bytes()).is_err(), "{bad}");
    }
    Ok(())
}

#[test]
fn native_consumer_preflight_tracks_provider_versions_order_and_updates_without_execution()
-> io::Result<()> {
    use contracts::Status;
    let fixture = Fixture::new()?;
    let mods = fixture.directory("GateKitMods")?;
    let state = fixture.directory("state")?;
    let archive = fixture.0.join("Consumer.gkm");
    let operation = "fixture/test-provider/value.adjust";
    let consumer = "example/position";
    let provider = "fixture/test-provider";
    let import = format!("GK1\trequired\t{operation}\t1\tAdjust value\tposition:23\n");
    let manifest_bytes =
        manifest(consumer, "entry='position.dll'").replace(&format!("builds = [{BUILD}]"), "");
    // The PE fixture exports an entry but has no executable implementation.
    let src = fixture.directory("Input")?;
    fs::write(src.join("manifest.toml"), manifest_bytes)?;
    fs::write(
        src.join("position.dll"),
        dll_with_contracts(import.as_bytes()),
    )?;
    gatekit_session::packages::pack(&src, &archive)?;
    let preview = preview(&mods, &state, BUILD, None, &verify(&archive)?)?;
    assert_eq!(preview.contracts.links[0].status, Status::MissingPackage);
    let installed = install(&mods, &archive, false)?;
    set_enabled(&mods, &state, consumer, true)?;
    let make_provider = |path: &Path, generation, extra: &str| -> io::Result<()> {
        fs::create_dir(path)?;
        let entry = format!(
            "entry='equipment.dll'\nengine_provider=true\n{extra}\n[[contracts.exports]]\noperation='{operation}'\ngeneration={generation}"
        );
        fs::write(path.join("manifest.toml"), manifest(provider, &entry))?;
        fs::write(path.join("equipment.dll"), dll())
    };
    let original = mods.join("Equipment");
    make_provider(&original, 1, "")?;
    let previous = fs::read(state.join("packages.json"))?;
    assert!(select(&mods, &state, [provider, "missing/mod"], true).is_err());
    assert_eq!(fs::read(state.join("packages.json"))?, previous);
    assert_eq!(
        catalog(&mods, &state, BUILD)?.contracts.links[0].status,
        Status::Disabled
    );
    set_enabled(&mods, &state, provider, true)?;
    let next_build = catalog(&mods, &state, BUILD + 1)?;
    assert_eq!(
        catalog(&mods, &state, None)?.contracts.links[0].status,
        Status::UnsupportedImage
    );
    assert_eq!(
        next_build.contracts.links[0].status,
        Status::UnsupportedImage
    );
    let active = catalog(&mods, &state, BUILD)?;
    assert_eq!(active.packages[0].manifest.id, provider);
    assert_eq!(active.packages[1].manifest.id, consumer);
    assert_eq!(active.contracts.reverse(operation).count(), 1);
    assert_eq!(operations(&active.packages), active.contracts);
    assert_eq!(
        active.packages[1]
            .manifest
            .required_packages(&active.contracts),
        BTreeSet::from([provider])
    );
    let replacement = fixture.0.join("Replacement");
    make_provider(&replacement, 2, "")?;
    let incompatible = verify(&replacement)?;
    let failure = check_update(&active, &state, &active.packages[0], &incompatible).unwrap_err();
    for field in [consumer, operation, "v1", "v2", "Adjust value"] {
        assert!(failure.to_string().contains(field), "{failure}");
    }
    assert_eq!(verify(&installed.root)?.sha256, installed.sha256);
    let mixed = fixture.0.join("Cycle");
    make_provider(&mixed, 1, "[dependencies]\n'example/position'='*'")?;
    let failure = check_update(&active, &state, &active.packages[0], &verify(&mixed)?).unwrap_err();
    assert!(
        failure.to_string().contains("Dependency cycle"),
        "{failure}"
    );
    Ok(())
}

#[test]
fn optional_wasm_callbacks_preserve_their_feature_and_required_uses() -> io::Result<()> {
    let callback = "gatekit:example/lamp/query@1";
    let mut refs = contracts::Requirements::default();
    let import = wasm_import(&format!("{callback}?Brightness @ dusk?"))?.unwrap();
    assert!(import.optional);
    assert_eq!(import.feature, "Brightness @ dusk?");
    refs.imports.push(import);
    refs.validate("example/guest")?;
    refs.merge(contracts::Requirements {
        imports: vec![wasm_import(callback)?.unwrap()],
        ..Default::default()
    });
    assert_eq!(refs.imports.len(), 1);
    assert!(!refs.imports[0].optional);
    for suffix in ["?", "?  ", "?a\nb", "?a\0b"] {
        assert!(wasm_import(&format!("{callback}{suffix}")).is_err());
    }
    assert!(wasm_import("gatekit:example/lamp/query@01?Light").is_err());
    assert!(wasm_import("gatekit_buffer")?.is_none());
    assert_eq!(wasm_limits(2)?, (2 << 20, 2048));
    assert!(wasm_limits(0).is_err());
    assert!(wasm_limits(WASM_MEMORY_BYTES / WASM_SCRATCH_BYTES + 1).is_err());
    Ok(())
}

#[test]
fn wasm_provider_needs_matching_metadata_and_resolves_native_consumers() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.directory("Example_Shop")?;
    let entry = root.join("main.wasm");
    let id = "example/shop";
    let op = "example/shop/count";
    fs::write(
        root.join("manifest.toml"),
        manifest(id, "entry='main.wasm'"),
    )?;
    // Reuse the identity callback below as the dispatch function. Static
    // inspection must not call it or treat a runtime catalog as metadata.
    let module = wasm_callbacks(&[("gatekit_provider", 1)], 1);
    let record = format!("GK1\texport\t{op}\t1\t\tshop\n");
    let valid = with_metadata(&module, &record);
    fs::write(&entry, &valid)?;
    let archive = fixture.0.join("Shop.gkm");
    gatekit_session::packages::pack(&root, &archive)?;
    let package = verify(&archive)?;
    let mut installed = pin(&package)?;
    assert_eq!(installed.wasm(&package.manifest)?, valid);
    let contracts = &package.manifest.contracts;
    assert!(contracts.imports.is_empty());
    assert_eq!(contracts.exports.len(), 1);
    assert_eq!(contracts.exports[0].operation, op);
    let consumer = fixture.directory("Example_Client")?;
    fs::write(
        consumer.join("manifest.toml"),
        manifest("example/client", "entry='client.dll'"),
    )?;
    fs::write(
        consumer.join("client.dll"),
        dll_with_contracts(format!("GK1\trequired\t{op}\t1\t\tclient\n").as_bytes()),
    )?;
    let client = verify(&consumer)?;
    let report = contracts::inspect(&[package.manifest.candidate(), client.manifest.candidate()]);
    assert_eq!(report.links[0].status, contracts::Status::Available);
    assert_eq!(report.links[0].provider.as_deref(), Some(id));

    // Replacement can change the code but cannot redirect a compiled
    // import to a different operation of the same name length.
    let renamed = with_metadata(&module, &record.replace("count", "total"));
    assert_eq!(renamed.len(), valid.len());
    fs::write(&entry, renamed)?;
    assert!(installed.stage_code(&package.manifest, &root).is_err());
    assert_eq!(installed.wasm(&package.manifest)?, valid);
    fs::write(&entry, &valid)?;
    installed.stage_code(&package.manifest, &root)?;

    // An ordinary callback can coexist with a provider. Its isolated
    // instance splits the total 64 pages equally with the provider.
    let mixed = |pages| {
        wasm_callbacks(
            &[("gatekit_provider", 1), ("gatekit:example/lamp/query@1", 1)],
            pages,
        )
    };
    let shared = validate::wasm_entry(&with_metadata(&mixed(32), &record), id)?;
    assert_eq!(shared.imports.len(), 1);
    assert_eq!(shared.exports, contracts.exports);
    let wrong_signature = wasm_callbacks(&[("gatekit_provider", 0)], 1);
    for (bad, expected) in [
        (module.clone(), ".gkops"),
        (with_metadata(WASM_CALLBACK, &record), "gatekit_provider"),
        (with_metadata(&valid, &record), "one bounded"),
        (with_metadata(&mixed(33), &record), "Initial Wasm memory"),
        (
            with_metadata(&module, &record.replace(op, "gatekit/count")),
            "cannot export",
        ),
        (with_metadata(&module, &record.repeat(2)), "Duplicate"),
        (
            with_metadata(&module, &record.replace("export", "required")),
            "provider exports",
        ),
        (
            with_metadata(&module, &record.replace("shop/count", "fake/count")),
            "cannot export",
        ),
        (with_metadata(&wrong_signature, &record), "signature"),
    ] {
        fs::write(&entry, bad)?;
        let message = verify(&root).unwrap_err().to_string();
        assert!(message.contains(expected), "{expected}: {message}");
    }
    Ok(())
}

// Keep the two function signatures of WASM_CALLBACK. Function 0 returns
// the scratch pointer and function 1 echoes its argument.
fn wasm_callbacks(names: &[(&str, u8)], pages: u8) -> Vec<u8> {
    let mut module = WASM_CALLBACK.to_vec();
    let export = module.windows(2).position(|s| s == b"\x07\x3a").unwrap();
    let callback = module.windows(4).position(|s| s == b"\x1cgat").unwrap();
    let end = export + 2 + usize::from(module[export + 1]);
    let mut functions = Vec::new();
    for &(name, index) in names {
        functions.push(name.len() as u8);
        functions.extend(name.as_bytes());
        functions.extend([0, index]);
    }
    let size = callback - export - 2 + functions.len();
    assert!(size < 128 && pages < 128);
    module[export - 1] = pages;
    module[export + 1] = size as u8;
    module[export + 2] = 2 + names.len() as u8;
    module.splice(callback..end, functions);
    module
}

fn with_metadata(module: &[u8], row: &str) -> Vec<u8> {
    let mut guest = module.to_vec();
    let len = row.len() + 7;
    assert!(len < 128);
    guest.extend([0, len as u8, 6]);
    guest.extend(b".gkops");
    guest.extend(row.as_bytes());
    guest
}

#[test]
fn wasm_outbound_calls_share_one_instance_and_keep_dependencies_on_reload() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.directory("Client")?;
    let entry = root.join("client.wasm");
    let id = "example/client";
    fs::write(
        root.join("manifest.toml"),
        manifest(id, "entry='client.wasm'"),
    )?;
    // All 64 pages fit because a declared lookup does not add an instance.
    let code = wasm_callbacks(&[("gatekit_provider", 1)], 64);
    let rows = "GK1\texport\texample/client/go\t1\t\tgo\n\
                GK1\trequired\texample/lamp/query\t1\t\tq\n\
                GK1\toptional\texample/lamp/set\t2\tEdit\ts\n";
    let original = with_metadata(&code, rows);
    fs::write(&entry, &original)?;
    let archive = fixture.0.join("Client.gkm");
    gatekit_session::packages::pack(&root, &archive)?;
    let package = verify(&archive)?;
    let mut installed = pin(&package)?;
    let imports = &package.manifest.contracts.imports;
    assert_eq!(imports.len(), 2);
    assert!(!imports[0].optional);
    assert_eq!(imports[0].operation, "example/lamp/query");
    assert!(imports[1].optional);
    assert_eq!(imports[1].feature, "Edit");
    assert_eq!(imports[1].generation, 2);
    let missing = contracts::inspect(&[package.manifest.candidate()]);
    assert!(missing.blocked[id].contains("example/lamp/query"));
    for changed in [
        rows.replace("query", "other"),
        rows.replace("set\t2", "set\t1"),
        rows.replace("required", "optional"),
        rows.replace("set\t2", "query\t1"),
        rows.replace("set\t2", "set\t0"),
    ] {
        fs::write(&entry, with_metadata(&code, &changed))?;
        assert!(installed.stage_code(&package.manifest, &root).is_err());
    }
    fs::write(
        &entry,
        with_metadata(&code, &rows.replace("\tq\n", "\tx\n")),
    )?;
    installed.stage_code(&package.manifest, &root)?;
    assert_eq!(installed.wasm(&package.manifest)?, original);
    Ok(())
}

#[test]
fn wasm_transform_is_distinct_from_a_batch_and_has_an_isolated_budget() -> io::Result<()> {
    let name = "gatekit_transform:example/lamp/adjust@1?Light";
    let batch = "gatekit:example/lamp/adjust@1";
    let id = "example/client";
    let inspect =
        |names: &[(&str, u8)], pages| validate::wasm_entry(&wasm_callbacks(names, pages), id);
    let valid = inspect(&[(name, 1)], 64)?;
    assert_eq!(
        valid.imports,
        [gatekit_packages::wasm_transform(name)?.unwrap()]
    );
    let import = &valid.imports[0];
    assert_eq!(import.operation, "example/lamp/adjust");
    assert_eq!(import.feature, "Light");
    assert!(import.optional);
    assert!(wasm_import(name)?.is_none());
    assert!(gatekit_packages::wasm_transform(batch)?.is_none());
    assert!(inspect(&[(name, 0)], 1).is_err());
    assert!(inspect(&[(name, 1), (batch, 1)], 1).is_err());
    let pair = [(name, 1), ("gatekit:example/lamp/query@1", 1)];
    inspect(&pair, 32)?;
    assert!(inspect(&pair, 33).is_err());
    Ok(())
}

#[test]
fn installed_tasks_are_optional_and_share_the_package_budget() -> io::Result<()> {
    use gatekit_packages::{WASM_SESSION, WASM_WORLD, resources::prepare};
    let inspect = |names: &[(&str, u8)], pages| {
        validate::wasm_entry(&wasm_callbacks(names, pages), "example/client")
    };
    assert!(inspect(&[("gatekit_task", 1)], 1).is_err());
    for entry in [WASM_WORLD, WASM_SESSION] {
        assert!(inspect(&[(entry, 1)], 64)?.is_empty());
        assert!(inspect(&[(entry, 0)], 1).is_err());
        let pair = [(entry, 1), ("gatekit:example/lamp/query@1", 1)];
        assert_eq!(inspect(&pair, 32)?.imports.len(), 1);
        assert!(inspect(&pair, 33).is_err());
        assert!(prepare::inspect(&wasm_callbacks(&[(entry, 1), (prepare::EXPORT, 1)], 1)).is_err());
    }
    let both = [(WASM_WORLD, 1), (WASM_SESSION, 1)];
    assert!(inspect(&both, 32)?.is_empty());
    assert!(inspect(&both, 33).is_err());
    Ok(())
}

#[test]
fn private_guests_cannot_substitute_inapi_for_a_declared_callback() -> io::Result<()> {
    use gatekit_packages::resources::prepare;
    prepare::inspect(&wasm_callbacks(&[(prepare::EXPORT, 1)], 1))?;
    let fake = with_metadata(
        &wasm_callbacks(&[("gatekit_provider", 1)], 1),
        "GK1\texport\texample/mod/query\t1\t\ts\n\
         GK1\trequired\tprepare\t1\t\tgatekit:prepare@1\n",
    );
    assert!(prepare::inspect(&fake).is_err());

    let fixture = Fixture::new()?;
    let root = fixture.directory("Translation")?;
    fs::write(
        root.join("manifest.toml"),
        manifest(
            "example/words",
            "[resources]\nlocales='Locales'\nlocale_formatters='labels.wasm'",
        ),
    )?;
    fs::create_dir(root.join("Locales"))?;
    fs::write(
        root.join("Locales/ru.json"),
        r#"{"overrides":{"example/items":{"title":{"$formatter":"title","params":{}}}}}"#,
    )?;
    let labels = root.join("labels.wasm");
    fs::write(&labels, wasm_callbacks(&[("gatekit:title@1", 1)], 1))?;
    verify(&root)?;
    for entry in [gatekit_packages::WASM_WORLD, gatekit_packages::WASM_SESSION] {
        fs::write(
            &labels,
            wasm_callbacks(&[("gatekit:title@1", 1), (entry, 1)], 1),
        )?;
        assert!(verify(&root).is_err());
    }
    fs::write(
        &labels,
        wasm_callbacks(&[("gatekit_transform:title@1", 1)], 1),
    )?;
    assert!(
        verify(&root)
            .unwrap_err()
            .to_string()
            .contains("unexpected locale formatter")
    );
    Ok(())
}

// A single page, a scratch pointer returning zero and an identity callback.
const WASM_CALLBACK: &[u8] = b"\0asm\x01\0\0\0\
        \x01\x0a\x02\x60\x00\x01\x7f\x60\x01\x7f\x01\x7f\
        \x03\x03\x02\x00\x01\
        \x05\x03\x01\x00\x01\
        \x07\x3a\x03\x06memory\x02\x00\x0egatekit_buffer\x00\x00\
        \x1cgatekit:example/lamp/query@1\x00\x01\
        \x0a\x0b\x02\x04\x00\x41\x00\x0b\x04\x00\x20\x00\x0b";

#[test]
fn wasm_uses_pinned_bytes_and_rejects_invalid_section_framing() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.directory("Wasm")?;
    let entry = root.join("main.wasm");
    fs::write(
        root.join("manifest.toml"),
        manifest("example/wasm", "entry='main.wasm'"),
    )?;
    let module = WASM_CALLBACK;
    fs::write(&entry, module)?;
    let package = verify(&root)?;
    assert!(package.manifest.is_wasm());
    let import = &package.manifest.contracts.imports[0];
    assert_eq!(import.operation, "example/lamp/query");
    assert_eq!(import.generation, 1);
    assert_eq!(pin(&package)?.wasm(&package.manifest)?, module);
    // Keep the executable and callback signatures unchanged. A larger
    // maximum is legal when the initial allocation fits in the Host.
    let memory = module
        .windows(5)
        .position(|s| s == b"\x05\x03\x01\x00\x01")
        .unwrap();
    let check = |section: &[u8]| {
        let mut guest = module.to_vec();
        guest.splice(memory..memory + 5, section.iter().copied());
        fs::write(&entry, guest)?;
        verify(&root)
    };
    check(b"\x05\x04\x01\x01\x40\x41")?;
    assert!(
        check(b"\x05\x03\x01\x00\x41")
            .unwrap_err()
            .to_string()
            .contains("Initial Wasm memory")
    );
    let table = |bytes: &[u8]| check(&[bytes, &module[memory..memory + 5]].concat());
    table(b"\x04\x05\x01\x70\x00\x80\x20")?;
    assert!(
        table(b"\x04\x05\x01\x70\x00\x81\x20")
            .unwrap_err()
            .to_string()
            .contains("Initial Wasm table")
    );
    assert!(
        table(b"\x04\x07\x02\x70\x00\x01\x70\x00\x01")
            .unwrap_err()
            .to_string()
            .contains("Wasm table count")
    );
    let mut wrong_signature = module.to_vec();
    wrong_signature[module.len() - 14] = 0;
    fs::write(&entry, wrong_signature)?;
    assert!(verify(&root).unwrap_err().to_string().contains("signature"));
    // A valid, imported global. A module cannot acquire ambient host data.
    let mut with_import = module.to_vec();
    with_import.splice(20..20, *b"\x02\x08\x01\x01x\x01y\x03\x7f\x00");
    fs::write(&entry, with_import)?;
    assert!(verify(&root).unwrap_err().to_string().contains("imports"));
    for data in [
        b"not wasm".as_slice(),
        b"\0asm\x02\0\0\0",
        b"\0asm\x01\0\0\0\x0e\0",
        b"\0asm\x01\0\0\0\x01\xff\xff\xff\xff\x10",
        &module[..module.len() - 1],
    ] {
        fs::write(&entry, data)?;
        assert!(verify(&root).is_err(), "{data:?}");
    }
    fs::write(&entry, module)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&entry)?
        .set_len(validate::WASM_LIMIT + 1)?;
    assert!(verify(&root).is_err());
    Ok(())
}

#[test]
fn static_native_export_and_launch_pins_cover_private_files() -> io::Result<()> {
    let f = Fixture::new()?;
    let mods = f.directory("GateKitMods")?;
    let state = f.directory("profile")?;
    let archive = f.0.join("Native.gkm");
    let id = "demo/native";
    let m = manifest(id, "entry = \"lib/Example.dll\"");
    let src = f.directory("Input")?;
    fs::create_dir(src.join("lib"))?;
    fs::write(src.join("manifest.toml"), m)?;
    fs::write(src.join("lib/Example.dll"), dll())?;
    fs::write(src.join("lib/helper.dll"), b"not a separate plugin")?;
    gatekit_session::packages::pack(&src, &archive)?;
    let preview = verify(&archive)?;
    let package = install(&mods, &archive, false)?;
    assert_eq!(preview.sha256, package.sha256);
    set_enabled(&mods, &state, id, true)?;
    assert_eq!(catalog(&mods, &state, BUILD)?.packages.len(), 1);
    let mut altered = package.clone();
    altered.manifest.entry = Some("lib/helper.dll".into());
    assert!(pin(&altered).is_err());
    fs::write(package.root.join("lib/helper.dll"), b"changed helper")?;
    assert!(pin(&package).is_err());
    assert!(catalog(&mods, &state, BUILD)?.packages.is_empty());
    fs::write(
        package.root.join("lib/helper.dll"),
        b"not a separate plugin",
    )?;
    let path = package.root.join("lib/Example.dll");
    for (offset, bad) in [
        (0x84, 0x14cu32),
        (0x96, 0x22),
        (0x240, 0),
        (0x230, 0x1040),
        (0x1ac, 0x40000040),
        (0x214, 8193),
    ] {
        let mut image = dll();
        image[offset..offset + 4].copy_from_slice(&bad.to_le_bytes());
        fs::write(&path, image)?;
        assert!(
            verify(&package.root).is_err(),
            "accepted corrupt field at {offset:x}"
        );
    }
    Ok(())
}

#[test]
fn unconfirmed_host_resources_and_dependents_stay_out_of_the_client_catalog() -> io::Result<()> {
    let f = Fixture::new()?;
    let mods = f.directory("GateKitMods")?;
    let state = f.directory("profile")?;
    let host = mods.join("Host");
    data(&host, "demo/host", "")?;
    let path = host.join("manifest.toml");
    fs::write(&path, fs::read_to_string(&path)?.replace("client", "host"))?;
    data(
        &mods.join("Addon"),
        "demo/addon",
        "[dependencies]\n\"demo/host\" = \"*\"",
    )?;
    data(&mods.join("Client"), "demo/client", "")?;
    for id in ["demo/host", "demo/addon", "demo/client"] {
        set_enabled(&mods, &state, id, true)?;
    }
    let catalog = catalog(&mods, &state, BUILD)?;
    assert_eq!(catalog.packages.len(), 1);
    assert_eq!(catalog.packages[0].manifest.id, "demo/client");
    assert_eq!(catalog.disabled.len(), 2);
    assert!(
        catalog
            .disabled
            .iter()
            .any(|d| d.reason.contains("cannot yet confirm"))
    );
    assert!(
        catalog
            .disabled
            .iter()
            .any(|d| d.reason.contains("disabled dependency demo/host"))
    );
    Ok(())
}

#[test]
fn selected_dependency_graph_is_stable_and_failures_are_local() -> io::Result<()> {
    let f = Fixture::new()?;
    let mods = f.directory("GateKitMods")?;
    let state = f.directory("profile")?;
    for (name, extra) in [
        ("standalone", ""),
        ("base", ""),
        ("addon", "[dependencies]\n\"a/base\" = \"^1.0\""),
        ("broken", "[dependencies]\n\"a/base\" = \">=2\""),
        ("cycle", "[dependencies]\n\"a/cycle-next\" = \"*\""),
        ("cycle-next", "[dependencies]\n\"a/cycle\" = \"*\""),
        ("blocked", "[dependencies]\n\"a/cycle-next\" = \"*\""),
        ("missing", "[dependencies]\n\"a/not-there\" = \"*\""),
        ("incompatible", "conflicts = [\"a/conflict\"]"),
        ("conflict", ""),
        ("affected", "[dependencies]\n\"a/conflict\" = \"*\""),
        ("duplicate", ""),
    ] {
        let id = format!("a/{name}");
        data(&mods.join(name), &id, extra)?;
        set_enabled(&mods, &state, &id, true)?;
    }
    data(&mods.join("extra"), "a/duplicate", "")?;
    fs::create_dir(mods.join("invalid"))?;
    assert!(set_enabled(&mods, &state, "a/duplicate", true).is_err());
    for _ in 0..2 {
        let loaded = catalog(&mods, &state, BUILD)?;
        assert_eq!(
            loaded
                .packages
                .iter()
                .map(|p| p.manifest.id.as_str())
                .collect::<Vec<_>>(),
            ["a/base", "a/addon", "a/standalone"]
        );
        for (reason, count) in [
            ("Dependency cycle", 2),
            ("Conflicts with", 2),
            ("Blocked dependency", 2),
            ("Duplicate package ID", 2),
            ("Missing or disabled dependency", 1),
            ("Requires a/base", 1),
        ] {
            assert_eq!(
                loaded
                    .disabled
                    .iter()
                    .filter(|p| p.reason.contains(reason))
                    .count(),
                count,
                "{reason}"
            );
        }
        assert_eq!(
            loaded
                .disabled
                .iter()
                .filter(|p| p.package.is_none())
                .count(),
            1
        );
    }
    Ok(())
}

#[test]
fn manual_gkm_selection_follows_id_and_stays_in_one_profile() -> io::Result<()> {
    let f = Fixture::new()?;
    let game = f.0.join("Game");
    fs::create_dir_all(game.join("bin"))?;
    for name in ["bg3.exe", "bg3_dx11.exe"] {
        fs::write(game.join("bin").join(name), b"inert")?;
    }
    let src = f.0.join("Source");
    let id = "demo/cards";
    data(&src, id, "")?;
    for label in ["First", "Second"] {
        let root = f.0.join(label);
        crate::profile::create_workspace(&game, &root)?;
        let ac = crate::appcontainer::Container::open(&root)?;
        let dir = ac.player().join("Mods");
        fs::create_dir_all(&dir)?;
        let state = root.join("GateKit/Player");
        fs::create_dir_all(&state)?;
        let mods = root.join("GateKitMods");
        fs::create_dir_all(&mods)?;
        let first = dir.join("cards.gkm");
        gatekit_session::packages::pack(&src, &first)?;
        let read = || catalog(&mods, &state, BUILD);
        let active = read()?;
        assert_eq!(active.packages.len(), 1, "{:?}", active.disabled);
        let pin = pin(&active.packages[0])?;
        let second = dir.join("updated.GKM");
        assert!(fs::rename(&first, &second).is_err());
        drop(pin);
        set_enabled(&mods, &state, id, false)?;
        fs::rename(&first, &second)?;
        assert!(read()?.packages.is_empty());
        fs::write(src.join("data.txt"), label)?;
        gatekit_session::packages::pack(&src, &first)?;
        assert_eq!(read()?.disabled.len(), 2);
        assert!(set_enabled(&mods, &state, id, true).is_err());
        fs::remove_file(second)?;
        assert!(read()?.packages.is_empty());
        if label == "Second" {
            set_enabled(&mods, &state, id, true)?;
            assert_eq!(read()?.packages.len(), 1);
        }
    }
    let root = f.0.join("First");
    assert!(
        catalog(
            &root.join("GateKitMods"),
            &root.join("GateKit/Player"),
            BUILD
        )?
        .packages
        .is_empty()
    );
    Ok(())
}
