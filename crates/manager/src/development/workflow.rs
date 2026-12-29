use super::*;
use gatekit_session::packages::source::Source;
use std::path::Path;
const PROJECT: &str = include_str!("../../../../sdk/examples/native-project/gatekit.toml");
const STATUS: &[u8] = include_bytes!(
    "../../../../sdk/examples/native-project/Data/BG3/Public/ExampleLanterns_4b88fbcd-f5ba-409d-b05e-c352a97e8e91/Stats/Generated/Data/Status_Lanterns.txt"
);
const FOLDER: &str = "ExampleLanterns_4b88fbcd-f5ba-409d-b05e-c352a97e8e91";

fn package(root: &Path) -> Result<Value> {
    Ok(crate::execute(vec![
        "--project".into(),
        root.join("gatekit.toml").display().to_string(),
        "package".into(),
    ])?)
}

fn fixture(project: &str, test: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dir = scratch(env::current_exe()?.parent().unwrap())?;
    let source = dir.join(format!("Data/BG3/Public/{FOLDER}/Stats/Generated/Data"));
    fs::create_dir_all(&source)?;
    fs::write(source.join("Status_Lanterns.txt"), STATUS)?;
    fs::write(dir.join("gatekit.toml"), project)?;
    let outcome = test(&dir);
    game::validate_tree(&dir, true)?;
    fs::remove_dir_all(&dir)?;
    outcome
}

#[test]
fn author_notices_are_optional_local_and_indexed() -> Result<()> {
    fixture(PROJECT, |root| {
        fs::write(root.join("THIRD_PARTY.md"), "unrelated dependencies")?;
        let project = root.join("mod");
        fs::create_dir(&project)?;
        let config = project.join("gatekit.toml");
        fs::write(&config, author::data_template("sample/notices")?)?;
        fs::write(project.join("LICENSE"), "mod license")?;
        let first = package(&project)?;
        let gkm = Path::new(first["gkm"].as_str().unwrap());
        assert_eq!(inspect(&config)?["index"], inspect(gkm)?["index"]);
        assert!(Source::open(gkm)?.size("THIRD_PARTY.md").is_err());

        let text = b"# Dependencies\r\n\r\n- Sample (MIT)\r\n";
        fs::write(project.join("THIRD_PARTY.md"), text)?;
        let second = package(&project)?;
        assert_ne!(first["sha256"], second["sha256"]);
        assert_eq!(inspect(&config)?["index"], inspect(gkm)?["index"]);
        let mut source = Source::open(gkm)?;
        assert_eq!(source.bytes("LICENSE", 64)?, b"mod license");
        assert_eq!(source.bytes("THIRD_PARTY.md", 64)?, text);
        assert_eq!(source.files().count(), 4);
        let expanded = root.join("expanded");
        unpack_project(gkm, &expanded)?;
        assert_eq!(package(&expanded)?["sha256"], second["sha256"]);
        Ok(())
    })
}

#[test]
fn author_notices_reject_links_and_windows_name_collisions() -> Result<()> {
    fixture(PROJECT, |root| {
        let config = root.join("gatekit.toml");
        let notice = root.join("THIRD_PARTY.md");
        let other = root.join("other.md");
        fs::write(&other, "unrelated notices")?;
        fs::hard_link(&other, &notice)?;
        assert!(inspect(&config).is_err());
        assert!(package(root).is_err());
        fs::remove_file(&notice)?;
        fs::write(&notice, "author notices")?;
        fs::create_dir(root.join("package"))?;
        fs::write(root.join("package/third_party.MD"), "other notices")?;
        for error in [
            inspect(&config).unwrap_err().to_string(),
            package(root).unwrap_err().to_string(),
        ] {
            assert!(
                error.contains("Duplicate or conflicting Windows path"),
                "{error}"
            );
        }
        assert!(root.join("dist").read_dir()?.next().is_none());
        Ok(())
    })
}

#[test]
fn diagnostic_variant_names_both_exports_and_survives_unpack() -> Result<()> {
    let project = PROJECT.replace("[content]", "[content]\nvariant = 'trace'");
    fixture(&project, |root| {
        let first = package(root)?;
        let gkm = Path::new(first["gkm"].as_str().unwrap());
        let pak = Path::new(first["pak"].as_str().unwrap());
        assert!(gkm.ends_with("Example_Lanterns-1.0.0-trace.gkm"));
        assert!(pak.ends_with("Example_Lanterns-1.0.0-trace.pak"));
        assert_eq!(inspect(gkm)?["warnings"], json!([]));
        let expanded = root.join("expanded");
        unpack_project(gkm, &expanded)?;
        let rebuilt = package(&expanded)?;
        assert_eq!(first["sha256"], rebuilt["sha256"]);
        assert_eq!(
            Path::new(rebuilt["gkm"].as_str().unwrap()).file_name(),
            gkm.file_name()
        );
        Ok(())
    })
}

#[test]
fn variant_cannot_introduce_a_path() -> Result<()> {
    let project = PROJECT.replace("[content]", "[content]\nvariant = 'trace/other'");
    fixture(&project, |root| {
        assert!(package(root).is_err());
        Ok(())
    })
}

#[test]
fn pair_restores_the_previous_pak_when_gkm_is_locked() -> Result<()> {
    fixture(PROJECT, |root| {
        let old = package(root)?;
        let gkm = Path::new(old["gkm"].as_str().unwrap());
        let pak = Path::new(old["pak"].as_str().unwrap());
        let lock = gatekit_session::pin(gkm, false)?;
        fs::write(root.join("Data/BG3/Public/extra.txt"), b"extra")?;
        assert!(package(root).is_err());
        assert_eq!(game::digest(pak)?, old["native"]["sha256"]);
        assert_eq!(game::digest(gkm)?, old["sha256"]);
        fs::remove_file(pak)?;
        assert!(package(root).is_err());
        assert!(!pak.try_exists()?);
        drop(lock);
        let new = package(root)?;
        assert_ne!(new["native"]["sha256"], old["native"]["sha256"]);
        assert_ne!(new["sha256"], old["sha256"]);
        Ok(())
    })
}

#[test]
fn native_identity_rebuild_and_preserved_import() -> Result<()> {
    fixture(PROJECT, |root| {
        let first = package(root)?;
        assert_eq!(first, package(root)?);
        let pak = Path::new(first["pak"].as_str().unwrap());
        let gkm = Path::new(first["gkm"].as_str().unwrap());
        assert_eq!(
            first["native"]["modules"][0]["uuid"],
            "4b88fbcd-f5ba-409d-b05e-c352a97e8e91"
        );
        let mut native = game::content::Archive::open(pak)?;
        let mut combined = game::content::Archive::open(gkm)?;
        let mut source = Source::open(gkm)?;
        assert_eq!(native.names().count(), 2);
        assert_eq!(combined.names().count(), 2);
        let names = native.names().map(str::to_owned).collect::<Vec<_>>();
        let meta = String::from_utf8(native.read(&format!("Mods/{FOLDER}/meta.lsx"))?)?;
        assert!(
            meta.contains(r#"value="Story""#) && meta.contains(r#"value="144255927717549775""#)
        );
        assert!(meta.contains(r#"value="36028797018963976""#));
        for name in names {
            let bytes = native.read(&name)?;
            assert_eq!(bytes, combined.read(&name)?);
            assert_eq!(bytes, source.bytes(&format!("Data/{name}"), 1 << 20)?);
        }
        let expanded = root.join("expanded");
        let validation = crate::execute(vec![
            "validate".into(),
            root.join("gatekit.toml").display().to_string(),
        ])?;
        assert_eq!(validation["index"], inspect(gkm)?["index"]);
        crate::execute(vec![
            "unpack".into(),
            gkm.display().to_string(),
            expanded.display().to_string(),
        ])?;
        assert!(unpack_project(gkm, &expanded).is_err());
        let rebuilt = package(&expanded)?;
        assert_eq!(first["sha256"], rebuilt["sha256"]);
        let imported = root.join("imported");
        crate::execute(vec![
            "import-pak".into(),
            pak.display().to_string(),
            imported.display().to_string(),
            "--id".into(),
            "example/lanterns".into(),
        ])?;
        let rebuilt = package(&imported)?;
        assert_eq!(first["native"]["sha256"], rebuilt["native"]["sha256"]);
        let mut archive = Source::open(Path::new(rebuilt["gkm"].as_str().unwrap()))?;
        assert_eq!(archive.bytes("content.pak", 1 << 20)?, fs::read(pak)?);
        let nested = root.join("nested");
        unpack_project(Path::new(rebuilt["gkm"].as_str().unwrap()), &nested)?;
        assert_eq!(
            fs::read(nested.join("package/content.pak"))?,
            fs::read(pak)?
        );
        let both = crate::execute(vec![
            "package".into(),
            "--project".into(),
            nested.join("gatekit.toml").display().to_string(),
            "--target".into(),
            "both".into(),
        ])?;
        assert_eq!(rebuilt["sha256"], both["sha256"]);
        assert_eq!(first["native"]["sha256"], both["native"]["sha256"]);
        let project = nested.join("gatekit.toml");
        let mut config = Project::read(&project)?;
        config.content.targets = BTreeSet::from([Target::Pak]);
        fs::write(&project, toml::to_string_pretty(&config)?)?;
        let archive = runtime_archive(
            &project,
            &Job {
                send: &|_| {},
                cancelled: &crate::Cancellation::default(),
            },
        )?;
        assert_eq!(game::digest(&archive)?, rebuilt["sha256"]);
        Ok(())
    })
}

#[test]
#[ignore = "requires a GKM with a verified prebuilt entry"]
fn runtime_reuses_prebuilt_entry_without_rust_sources() -> Result<()> {
    let original =
        PathBuf::from(env::var_os("GATEKIT_TEST_PREBUILT").expect("Choose a prebuilt GKM"));
    let verified = game::packages::verify(&original)?;
    let entry = verified.manifest.entry.as_deref().unwrap();
    fixture(PROJECT, |root| {
        let extracted = root.join("editable");
        unpack_project(&original, &extracted)?;
        let project = extracted.join("gatekit.toml");
        assert!(!extracted.join("Cargo.toml").exists());
        assert!(Project::read(&project)?.build.is_none());
        assert_eq!(inspect(&project)?["requires_build"], false);
        let package = runtime_archive(
            &project,
            &Job {
                send: &|_| {},
                cancelled: &crate::Cancellation::default(),
            },
        )?;
        assert_eq!(game::packages::verify(&package)?.sha256, verified.sha256);
        let bytes = Source::open(&original)?.bytes(entry, 256 << 20)?;
        assert_eq!(fs::read(extracted.join("package").join(entry))?, bytes);
        assert_eq!(Source::open(&package)?.bytes(entry, 256 << 20)?, bytes);
        assert!(!extracted.join(".gatekit").exists());
        Ok(())
    })
}

#[test]
fn edit_unpacked_patch_against_its_owner_without_cargo() -> Result<()> {
    fixture(PROJECT, |root| {
        let owner = root.join("owner");
        fs::create_dir(&owner)?;
        let file = owner.join("gatekit.toml");
        let init = || {
            crate::execute(vec![
                "init".into(),
                "--data".into(),
                "--id".into(),
                "sample/lights".into(),
                "--project".into(),
                file.display().to_string(),
            ])
        };
        init()?;
        assert!(init().is_err());
        assert!(!owner.join(".gatekit").exists());
        assert!(!owner.join("Cargo.toml").exists());
        let built = package(&owner)?;
        let gkm = Path::new(built["gkm"].as_str().unwrap());
        let schema = "sample/lights/rule";
        let digest = inspect(gkm)?["schemas"][schema]
            .as_str()
            .unwrap()
            .to_owned();
        let patch = root.join("patch");
        fs::create_dir(&patch)?;
        let text = format!(
            r#"[package]
id="sample/dim"
title="Dim"
author="Sample"
version="1.0.0"
description="Overrides a light."
side="client"
api=2
[content.requires]
"{schema}"="{digest}"
[[content.operations]]
ordinal=0
record={{schema="{schema}",id="sample"}}
path=["enabled"]
original=true
action={{action="set",value=false}}
"#
        );
        fs::write(patch.join("gatekit.toml"), text)?;
        let first = package(&patch)?;
        assert_eq!(first["external_schemas"]["unchecked"], json!([schema]));
        let input = Path::new(first["gkm"].as_str().unwrap());
        let editable = root.join("editable");
        unpack_project(input, &editable)?;
        let config = editable.join("gatekit.toml");
        let check = |cmd: &str, owner: &Path| {
            let mut args = vec![
                cmd.to_owned(),
                "--schema".into(),
                owner.display().to_string(),
            ];
            if cmd == "package" {
                args.push("--project".into())
            }
            args.push(config.display().to_string());
            crate::execute(args)
        };
        let verified = check("validate", &file)?;
        assert_eq!(verified["external_schemas"]["checked"], json!([schema]));
        assert_eq!(verified["index"], inspect(input)?["index"]);
        assert_eq!(check("package", gkm)?["sha256"], first["sha256"]);
        let old = fs::read_to_string(&config)?;
        assert!(old.contains("value = false"));
        fs::write(&config, old.replace("value = false", "value = 1"))?;
        assert!(inspect(&config).is_ok());
        assert!(check("validate", &file).is_err());
        assert!(check("package", gkm).is_err());
        let prior = editable.join("dist").join(input.file_name().unwrap());
        assert_eq!(game::digest(&prior)?, first["sha256"]);
        fs::write(&config, old.replace("value = false", "value = true"))?;
        let changed = check("package", gkm)?;
        assert_ne!(changed["sha256"], first["sha256"]);
        let next = inspect(&prior)?;
        let op = &next["index"]["operations"][0];
        assert_eq!(op["original"], true);
        assert_eq!(op["action"]["value"], true);
        assert_eq!(op["path"], json!(["enabled"]));
        assert_eq!(next["index"]["requires"][schema], digest);
        fs::write(&config, old.replace(&digest, &"f".repeat(64)))?;
        assert!(check("validate", gkm).is_err());
        Ok(())
    })
}

#[test]
fn unsupported_import_preserves_source_and_creates_no_project() -> Result<()> {
    fixture(PROJECT, |root| {
        let first = package(root)?;
        let pak = fs::read(first["pak"].as_str().unwrap())?;
        let destination = root.join("imported");
        for (name, offset, flag) in [("solid.pak", 20, 4), ("multipart.pak", 38, 2)] {
            let mut bytes = pak.clone();
            bytes[offset] = flag;
            let source = root.join(name);
            fs::write(&source, &bytes)?;
            let error = import_pak(&source, &destination, "example/unsupported").unwrap_err();
            assert!(error.to_string().contains("single-part"), "{error}");
            assert!(!destination.try_exists()?);
            assert_eq!(fs::read(&source)?, bytes);
        }
        Ok(())
    })
}

#[test]
fn project_and_package_reject_the_same_invalid_assets() -> Result<()> {
    for (file, declaration) in [
        (
            "make.wasm",
            r#"[package.generators.make]
wasm = "make.wasm"
reads = []
writes = [{ schema = "sample/check/rule", id = "second" }]"#,
        ),
        ("icon.webp", ""),
        (
            "locales/en.json",
            "[package.resources]\nlocales = \"locales\"",
        ),
        ("plugin.exe", ""),
    ] {
        let mut project = author::data_template("sample/check")?;
        if file == "icon.webp" {
            project = project.replace("[package]", "[package]\nicon = \"icon.webp\"");
        }
        fixture(&format!("{project}\n{declaration}"), |root| {
            let target = root.join("package").join(file);
            fs::create_dir_all(target.parent().unwrap())?;
            fs::write(&target, b"invalid asset")?;
            let author = inspect(&root.join("gatekit.toml")).unwrap_err().to_string();
            let delivery = package(root).unwrap_err().to_string();
            assert_eq!(author, delivery, "{file}");
            assert!(root.join("dist").read_dir()?.next().is_none());
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "requires a locally built GATEKIT_TEST_SDK archive and the pinned wasm32 target"]
fn rust_projects_build_wasm_entries_from_the_distributed_sdk() -> Result<()> {
    let archive = PathBuf::from(env::var_os("GATEKIT_TEST_SDK").expect("Choose GateKit-SDK.zip"));
    fixture(PROJECT, |root| {
        let dir = scratch(root)?;
        unpack(&archive, &dir, env!("CARGO_PKG_VERSION"))?;
        for (name, exports, imports) in [
            ("reputation", 7, 0),
            ("courier", 2, 5),
            ("lookout", 2, 2),
            ("bonus", 0, 1),
        ] {
            let project = dir.join("sdk/examples").join(name);
            let file = project.join("gatekit.toml");
            assert_eq!(inspect(&file)?["requires_build"], true);
            let report = crate::execute(vec![
                "--project".into(),
                file.display().to_string(),
                "build".into(),
            ])?;
            let built = Path::new(report["wasm"].as_str().unwrap());
            assert!(built.ends_with(format!("wasm32-unknown-unknown/release/{name}.wasm")));
            let packaged = package(&project)?;
            let archive = Path::new(packaged["gkm"].as_str().unwrap());
            let verified = game::packages::verify(archive)?;
            assert!(verified.manifest.is_wasm());
            assert_eq!(verified.manifest.contracts.exports.len(), exports);
            assert_eq!(verified.manifest.contracts.imports.len(), imports);
            let entry = verified.manifest.entry.unwrap();
            assert_eq!(
                Source::open(archive)?.bytes(&entry, 4 << 20)?,
                fs::read(built)?
            );
        }
        Ok(())
    })
}

#[test]
fn author_validation_checks_a_prebuilt_entry() -> Result<()> {
    for entry in ["Sample_Invalid.dll", "Sample_Invalid.wasm"] {
        let project = author::data_template("sample/invalid")?
            .replace("[package]", &format!("[package]\nentry=\"{entry}\""));
        fixture(&project, |root| {
            fs::create_dir(root.join("package"))?;
            let file = root.join("gatekit.toml");
            let missing = inspect(&file).unwrap_err();
            assert!(
                missing.to_string().contains("Missing package file"),
                "{missing}"
            );
            assert!(package(root).is_err());
            fs::write(root.join("package").join(entry), b"invalid module")?;
            let error = inspect(&file).unwrap_err();
            assert!(error.to_string().contains(entry), "{error}");
            assert!(package(root).is_err());
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn mixed_capability_and_directory_contracts() -> Result<()> {
    let project = format!(
        "{PROJECT}\n{}",
        r#"
[[content.schemas]]
id="example/lanterns/brightness"
directory="Rules"
fields=[{path=["power"],kind="integer"}]

[[content.schemas]]
id="example/lanterns/other"
directory="Rules"
fields=[]
"#
    );
    fixture(&project, |root| {
        fs::create_dir(root.join("Data/Rules"))?;
        fs::write(
            root.join("Data/Rules/lighting.toml"),
            r#"
[[records]]
id="default"
action={action="create",value={power=0}}
"#,
        )?;
        assert!(package(root).unwrap_err().to_string().contains("Ambiguous"));
        let project =
            format!("{project}\n[content.directories]\nRules=\"example/lanterns/brightness\"\n");
        fs::write(root.join("gatekit.toml"), &project)?;
        assert!(
            package(root)
                .unwrap_err()
                .to_string()
                .contains("required capabilities")
        );
        fs::write(
            root.join("gatekit.toml"),
            project.replace("[content]", "[content]\npak_optional=[\"resources\"]"),
        )?;
        let report = package(root)?;
        assert_eq!(report["omitted"], json!(["resources"]));
        let path = Path::new(report["gkm"].as_str().unwrap());
        let first = inspect(path)?;
        let folder = root.join("editable");
        unpack_project(path, &folder)?;
        let next = package(&folder)?;
        assert_eq!(
            first["index"],
            inspect(Path::new(next["gkm"].as_str().unwrap()))?["index"]
        );
        Ok(())
    })
}

#[test]
fn index_only_and_failed_validation() -> Result<()> {
    let project = format!(
        "{}{}",
        PROJECT.split_once("[content]").unwrap().0,
        r#"
[[content.schemas]]
id="example/lanterns/brightness"
directory="Rules"
fields=[{path=["power"],kind="integer"}]
"#
    );
    fixture(&project, |root| {
        fs::remove_file(root.join(format!(
            "Data/BG3/Public/{FOLDER}/Stats/Generated/Data/Status_Lanterns.txt"
        )))?;
        let config = root.join("gatekit.toml");
        let validated = inspect(&config)?;
        assert_eq!(validated["index"]["files"], json!([]));
        let report = package(root)?;
        let gkm = Path::new(report["gkm"].as_str().unwrap());
        let extracted = root.join("editable");
        unpack_project(gkm, &extracted)?;
        assert_eq!(report["sha256"], package(&extracted)?["sha256"]);
        fs::write(
            &config,
            project.replace("kind=\"integer\"", "kind=\"integer\",reset=false"),
        )?;
        assert!(inspect(&config).is_err());
        assert!(package(root).is_err());
        assert_eq!(game::digest(gkm)?, report["sha256"]);
        Ok(())
    })
}

#[test]
fn preserve_module_extensions_and_reject_uuid_replacement() -> Result<()> {
    let project = format!("{PROJECT}\ntemplate=\"module.lsx\"\n");
    fixture(&project, |root| {
        let template = format!(
            r#"<save><node id="ModuleInfo"><attribute id="UUID" value="4b88fbcd-f5ba-409d-b05e-c352a97e8e91"/><attribute id="Folder" value="{FOLDER}"/><attribute id="Version64" value="1"/><attribute id="Name" value="Old"/><attribute id="Extension" value="custom"/></node></save>"#
        );
        fs::write(root.join("module.lsx"), &template)?;
        let report = package(root)?;
        let mut archive = game::content::Archive::open(Path::new(report["pak"].as_str().unwrap()))?;
        let xml = String::from_utf8(archive.read(&format!("Mods/{FOLDER}/meta.lsx"))?)?;
        assert!(xml.contains("custom") && xml.contains("Lanterns") && !xml.contains("Old"));
        fs::write(root.join("module.lsx"), template.replace("e91", "e92"))?;
        assert!(package(root).is_err());
        Ok(())
    })
}
