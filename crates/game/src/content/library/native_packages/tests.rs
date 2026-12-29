use super::*;
use crate::content::library::portrait_inputs;
use crate::packages::{self, Package};

pub(crate) fn create(
    parent: &Path,
    root: &Path,
    id: &str,
    meta: &[u8],
    nested: bool,
) -> io::Result<Package> {
    let src = parent.join(id);
    fs::create_dir(&src)?;
    fs::write(
        src.join("manifest.toml"),
        format!(
            r#"id = "test/{id}"
title = "Fixture"
author = "GateKit"
version = "1.0.0"
description = "Native module"
api = 2
side = "client"
"#
        ),
    )?;
    let folder = modules::parse(std::str::from_utf8(meta).unwrap())?.folder;
    let name = format!("Mods/{folder}/meta.lsx");
    if nested {
        fs::write(
            src.join("content.pak"),
            pack(&[(&name, meta), ("Public/Test/nested.txt", b"GKM")]),
        )?;
    } else {
        let path = src.join("Data").join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, meta)?;
        fs::write(src.join("Data/extra.txt"), b"GKM")?;
    }
    let target = parent.join(format!("{id}.gkm"));
    gatekit_session::packages::pack(&src, &target)?;
    packages::install(&root.join("GateKitMods"), &target, false)
}

fn catalog(root: &Path) -> io::Result<packages::Catalog> {
    packages::profile_catalog(root)
}

#[test]
fn native_header_changes_physical_identity_with_the_same_payload() -> io::Result<()> {
    fixture(|parent, root, _| {
        let mut package = create(parent, root, "priority", A, false)?;
        let file = parent.join("priority.gkm");
        package.archive = Some(file.clone());
        let first = physical_package(&package)?;
        let mut bytes = fs::read(&file)?;
        assert_eq!(&bytes[..4], b"LSPK");
        bytes[21] ^= 1;
        fs::write(&file, bytes)?;
        let second = physical_package(&package)?;
        assert_ne!(first, second);
        assert_eq!(
            package.sha256,
            gatekit_session::packages::index(&package)?.build
        );
        Ok(())
    })
}

fn selected(root: &Path, other: &[PathBuf]) -> io::Result<Vec<String>> {
    let active = catalog(root)?;
    let path = Container::reopen(root)?
        .player()
        .join("PlayerProfiles/Public/modsettings.lsx");
    let plan = super::super::deployment(root, &path, other, &active.packages)?;
    let Some(xml) = plan.settings else {
        return Ok(Vec::new());
    };
    Ok(crate::mods::selected(&xml)?
        .into_iter()
        .map(|p| p.0)
        .filter(|id| !modules::builtin(id))
        .collect())
}

fn with_relation(label: &str, uuid: &str) -> String {
    let rel = format!(
        r#"<node id="{label}"><node id="ModuleShortDesc"><attribute id="UUID" value="{uuid}"/></node></node>"#
    );
    std::str::from_utf8(B)
        .unwrap()
        .replace("</children>", &format!("{rel}</children>"))
}

#[test]
fn gkm_direct_and_nested_module_order_tracks_package_position_and_selection() -> io::Result<()> {
    fixture(|parent, root, other| {
        let first = create(parent, root, "first", A, false)?;
        assert_eq!(selected(root, &[])?, [FIRST]);
        assert!(selected(other, &[])?.is_empty());
        let second = create(parent, root, "second", B, true)?;
        assert_eq!(selected(root, &[])?, [FIRST, SECOND]);
        let current = [
            "gatekit:test/first".to_owned(),
            "gatekit:test/second".to_owned(),
        ];
        let swapped = [current[1].clone(), current[0].clone()];
        content_order(root, &swapped, &current)?;
        assert_eq!(selected(root, &[])?, [SECOND, FIRST]);
        let state = root.join("GateKit/Player");
        fs::create_dir_all(&state)?;
        packages::set_enabled(&root.join("GateKitMods"), &state, "test/second", false)?;
        assert_eq!(selected(root, &[])?, [FIRST]);
        let available = library::available(root, &|_| Ok(()))?;
        assert!(available[FIRST].enabled && !available[SECOND].enabled);
        packages::set_enabled(&root.join("GateKitMods"), &state, "test/second", true)?;
        assert_eq!(selected(root, &[])?, [SECOND, FIRST]);
        assert!(first.root.is_file() && second.root.is_file());
        Ok(())
    })
}

#[test]
fn gkm_requires_a_mounted_dependency_and_respects_its_priority() -> io::Result<()> {
    fixture(|parent, root, _| {
        create(
            parent,
            root,
            "consumer",
            with_relation("Dependencies", FIRST).as_bytes(),
            true,
        )?;
        assert!(selected(root, &[]).unwrap_err().to_string().contains(FIRST));
        let pak = parent.join("Provider.pak");
        fs::write(&pak, pack(&[("Mods/GateKitModDev/meta.lsx", A)]))?;
        install(root, &pak)?;
        toggle(root, &["Provider.pak".to_owned()], true)?;
        let current = [format!("bg3:{FIRST}"), "gatekit:test/consumer".to_owned()];
        content_order(root, &[current[1].clone(), current[0].clone()], &current)?;
        assert_eq!(selected(root, &[])?, [FIRST, SECOND]);
        toggle(root, &["Provider.pak".to_owned()], false)?;
        assert!(selected(root, &[]).unwrap_err().to_string().contains(FIRST));
        Ok(())
    })
}

#[test]
fn gkm_and_pak_variants_require_one_physical_provider() -> io::Result<()> {
    fixture(|parent, root, _| {
        let pak = parent.join("Alternative.pak");
        fs::write(&pak, pack(&[("Mods/GateKitModDev/meta.lsx", A)]))?;
        install(root, &pak)?;
        toggle(root, &["Alternative.pak".to_owned()], true)?;
        create(parent, root, "alternative", A, true)?;
        let mods = root.join("GateKitMods");
        let state = root.join("GateKit/Player");
        packages::uninstall(&mods, "test/alternative")?;
        let candidate = packages::verify(&parent.join("alternative.gkm"))?;
        let proposed = packages::preview(&mods, &state, None, None, &candidate)?;
        let mut review = json!({"compatible":true,"problems":[]});
        native_preview(root, &proposed, &[&candidate], &mut review)?;
        assert_eq!(review["compatible"], false);
        assert!(review["problems"].to_string().contains(FIRST));
        assert_eq!(selected(root, &[])?, [FIRST]);
        packages::install(&mods, &candidate.root, false)?;
        let reason = selected(root, &[]).unwrap_err().to_string();
        assert!(reason.contains(FIRST) && reason.contains("test/alternative"));
        let portrait_error = portrait_inputs(root, &catalog(root)?.packages).unwrap_err();
        assert_eq!(portrait_error.to_string(), reason);
        // Vanilla excludes the GKM, leaving the selected PAK.
        let vanilla_inputs = portrait_inputs(root, &[])?;
        assert_eq!(vanilla_inputs.len(), 1);
        assert!(vanilla_inputs[0].path.ends_with("Alternative.pak"));
        let comparison = module_comparison(
            root,
            &[crate::mods::SavedModule {
                uuid: FIRST.into(),
                name: "Fixture",
                folder: "GateKitModDev",
                version64: "36028797018963968",
            }],
        )?;
        assert_eq!(comparison[0]["status"], "ambiguous provider");
        assert!(comparison[0]["installed"].is_null());
        let vanilla = content_list(root, &catalog(root)?, "en", false, &|_| Ok(()))?;
        assert!(
            !vanilla["issues"]
                .to_string()
                .contains("Choose one provider")
        );
        assert_eq!(vanilla["native_providers"][FIRST][1]["mounted"], false);
        let preview = content_list(root, &catalog(root)?, "en", true, &|_| Ok(()))?;
        assert_eq!(
            preview["native_providers"][FIRST].as_array().unwrap().len(),
            2
        );
        assert!(
            preview["issues"]
                .to_string()
                .contains("Choose one provider")
        );
        toggle(root, &["Alternative.pak".to_owned()], false)?;
        assert_eq!(selected(root, &[])?, [FIRST]);
        let package_inputs = portrait_inputs(root, &catalog(root)?.packages)?;
        assert_eq!(package_inputs.len(), 1);
        assert!(extension(&package_inputs[0].path, "gkm"));
        assert!(selected(root, std::slice::from_ref(&pak)).is_err());
        fs::create_dir_all(&state)?;
        packages::set_enabled(&root.join("GateKitMods"), &state, "test/alternative", false)?;
        toggle(root, &["Alternative.pak".to_owned()], true)?;
        assert_eq!(selected(root, &[])?, [FIRST]);
        Ok(())
    })
}

#[test]
fn gkm_reports_native_conflicts_and_dependency_cycles() -> io::Result<()> {
    fixture(|parent, root, _| {
        create(parent, root, "base", A, false)?;
        create(
            parent,
            root,
            "conflict",
            with_relation("Conflicts", FIRST).as_bytes(),
            true,
        )?;
        assert!(
            selected(root, &[])
                .unwrap_err()
                .to_string()
                .contains("Conflicting")
        );
        Ok(())
    })?;
    fixture(|parent, root, _| {
        create(
            parent,
            root,
            "cycle",
            with_relation("Dependencies", SECOND).as_bytes(),
            false,
        )?;
        assert!(
            selected(root, &[])
                .unwrap_err()
                .to_string()
                .contains("cycle")
        );
        Ok(())
    })
}
