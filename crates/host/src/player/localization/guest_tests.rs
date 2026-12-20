use super::*;
use serde_json::json;
use std::{env, fs, process::Command};

const OWNER: &str = "example/items";
const EN: &str = r#"{
    "label":{"$text":"{name}: {count}","params":{"count":"integer","name":"text"}},
    "title":"Items", "bad":"Default"
}"#;
const RU: &str = r#"{
    "overrides":{"example/items":{
        "title":{"$formatter":"title","params":{}},
        "bad":{"$formatter":"invalid","params":{}}
    }},
    "variants":{"female.neutral":{"overrides":{"example/items":{
        "label":{"$formatter":"items.summary","params":{"count":"integer","name":"text"}}
    }}}}
}"#;

fn manifest(id: &str) -> String {
    format!(
        r#"manifest_version = 1
id = "{id}"
title = "Items"
description = "Describe a collection"
author = "Example"
version = "1.0.0"
api = 2
side = "client"
schema = 1
[resources]
locales = "Locales"
"#
    )
}

fn package(root: &Path, manifest: &str, language: &str, catalog: &str) -> io::Result<()> {
    fs::create_dir(root)?;
    fs::create_dir(root.join("Locales"))?;
    fs::write(root.join("manifest.toml"), manifest)?;
    fs::write(
        root.join("Locales").join(format!("{language}.json")),
        catalog,
    )
}

fn remove_package(root: &Path, language: &str) -> io::Result<()> {
    fs::remove_file(root.join("manifest.toml"))?;
    fs::remove_file(root.join("Locales").join(format!("{language}.json")))?;
    fs::remove_dir(root.join("Locales"))?;
    fs::remove_dir(root)
}

#[test]
fn package_validation_rejects_unbound_or_ambiguous_grammar_without_guest_execution()
-> io::Result<()> {
    let root = env::current_exe()?.with_file_name(format!("unbound-{}", std::process::id()));
    let header = manifest("translator/terms");
    package(&root, &header, "ru", RU)?;
    let error = || packages::verify(&root).unwrap_err().to_string();
    assert!(error().contains("Missing locale formatter"));
    let duplicate = root.join("Locales/de.json");
    fs::write(
        &duplicate,
        r#"{"overrides":{"example/items":{"title":{"$formatter":"title","params":{"n":"integer"}}}}}"#,
    )?;
    assert!(error().contains("conflicting parameters for formatter title"));
    fs::remove_file(duplicate)?;
    let declared = format!("{header}locale_formatters = 'Grammar.wasm'\n");
    for invalid in [
        declared.replace("Grammar.wasm", "Grammar.dll"),
        declared.replace("locales = \"Locales\"", ""),
        declared.replace("[resources]", "entry = 'grammar.wasm'\n[resources]"),
    ] {
        assert!(packages::validate::manifest(invalid.as_bytes()).is_err());
    }
    fs::write(root.join("manifest.toml"), declared)?;
    fs::write(root.join("Grammar.wasm"), b"invalid")?;
    assert!(error().contains("Invalid Wasm"));
    fs::remove_file(root.join("Grammar.wasm"))?;
    remove_package(&root, "ru")
}

fn compile(command: &mut Command, output: &Path) -> io::Result<()> {
    let result = command
        .args([
            "--target=wasm32-unknown-unknown",
            "--edition=2024",
            "-Dwarnings",
            "-O",
            "-Cpanic=abort",
            "-o",
        ])
        .arg(output)
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&result.stderr).into_owned(),
        ));
    }
    Ok(())
}

#[test]
#[ignore = "compiles a Rust grammar module with the wasm32-unknown-unknown target"]
fn translated_guest_preserves_fallback_isolation_and_generation() -> io::Result<()> {
    let root = env::current_exe()?.with_file_name(format!("grammar-{}", std::process::id()));
    fs::create_dir(&root)?;
    let original = root.join("Example_Items");
    let translation = root.join("Translator_Terms");
    let updated = root.join("Replacement");
    package(&original, &manifest(OWNER), "en", EN)?;
    let header = format!(
        "{}locale_formatters = 'Grammar.wasm'\n",
        manifest("translator/terms")
    );
    let sdk = root.join("libgatekit_sdk.rlib");
    let project = Path::new(env!("CARGO_MANIFEST_DIR"));
    let rustc = || Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    compile(
        rustc()
            .arg(project.join("../../sdk/rust/lib.rs"))
            .args(["--crate-name=gatekit_sdk", "--crate-type=rlib"]),
        &sdk,
    )?;
    for path in [&translation, &updated] {
        package(path, &header, "ru", RU)?;
        let mut command = rustc();
        command
            .arg(project.join("src/player/localization/guest.rs"))
            .args(["--crate-type=cdylib", "--extern"])
            .arg(format!("gatekit_sdk={}", sdk.display()));
        if *path == updated {
            command.arg("--cfg=revision");
        }
        compile(&mut command, &path.join("Grammar.wasm"))?;
    }
    let zip = root.join("Translator_Terms-1.0.0.zip");
    let package = packages::verify(&translation)?;
    assert!(package.manifest.contracts.is_empty());
    assert_eq!(packages::pack(&translation, &zip)?.sha256, package.sha256);
    let owner = packages::verify(&original)?;
    let input = [&owner, &package];
    let messages = Messages::load("ru-RU", input.into_iter())?;
    assert!(messages.catalog.diagnostics().is_empty());
    assert!(Messages::load("ru", [&owner, &package, &package].into_iter()).is_err());
    let inactive = Messages::load("en", input.into_iter())?;
    assert!(inactive.inputs.iter().all(|p| p.formatters.is_none()));
    let service = Service::default();
    service.publish(messages)?;
    let first = service.active.read().unwrap().as_ref().unwrap().clone();
    let label = |count: i64| {
        service
            .query(
                OWNER,
                sdk::MESSAGE | (1 << sdk::SPEAKER_SHIFT) | (2 << sdk::LISTENER_SHIFT),
                "label",
                &json!({"count":count,"name":"<Тав>","extra":"unused"}),
            )
            .unwrap()
    };
    let title = || {
        service
            .query(OWNER, sdk::MESSAGE, "title", &Value::Null)
            .unwrap()
    };
    assert_eq!(title(), "Один");
    assert_eq!(label(0), "");
    assert_eq!(label(-1), "<Тав>: -1");
    assert_eq!(label((1 << 53) + 1), "<Тав> 9007199254740993");
    assert_eq!(
        first
            .catalog
            .try_format_markup(
                OWNER,
                "label",
                &json!({"count":2,"name":"<Тав>"}),
                Variant {
                    speaker: Gender::Female,
                    listener: Gender::Neutral
                }
            )
            .as_deref(),
        Some("&lt;Тав&gt; 2")
    );
    assert_eq!(first.catalog.text(OWNER, "bad"), "Default");
    assert_eq!(label(i64::MIN), "<Тав> -9223372036854775808");
    assert_eq!(label(-2), "<Тав>: -2");
    assert_eq!(label(3), "<Тав>: 3");
    assert_eq!(title(), "Один");
    let next = packages::verify(&updated)?;
    let prepared = service.replacement(&package.manifest, &next)?;
    assert_eq!(title(), "Один");
    service.publish(prepared)?;
    assert_eq!(title(), "Два");
    assert_eq!(first.catalog.text(OWNER, "title"), "Один");
    assert_eq!(label(3), "<Тав> 3");
    fs::write(updated.join("Grammar.wasm"), b"invalid")?;
    assert!(service.replacement(&package.manifest, &next).is_err());
    assert_eq!(label(-3), "<Тав>: -3");
    assert_eq!(label(4), "<Тав>: 4");
    assert_eq!(title(), "Два");
    let diagnostics = service
        .active
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .catalog
        .warnings();
    assert!(
        diagnostics.iter().any(|e| e.contains("fuel")),
        "{diagnostics:?}"
    );
    fs::remove_file(zip)?;
    fs::remove_file(sdk)?;
    for folder in [translation, updated] {
        fs::remove_file(folder.join("Grammar.wasm"))?;
        remove_package(&folder, "ru")?;
    }
    remove_package(&original, "en")?;
    fs::remove_dir(root)
}
