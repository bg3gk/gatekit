use gatekit_i18n::Source;
use std::{env, fs, io, path::Path, process::Command};

const MASTER: &str = r#"{
    "hello": "Welcome!",
    "belt": {
        "itemName": {
            "$text": "{count} {name} {type}",
            "params": { "count": "integer", "name": "text", "type": "boolean" }
        },
        "count": { "$plural": "count", "other": "{count}" },
        "status": "{state}"
    },
    "overrides": { "bg3": { "hForeign": "[1]" } },
    "ключ\"\\": "Foreign key"
}"#;

#[test]
fn generated_methods_use_owned_keys_and_are_independent_of_text_and_order() {
    let generate = |body| {
        Source::parse_for_language("en", body)
            .unwrap()
            .rust_bindings("example/belt")
    };
    let source = generate(MASTER).unwrap();
    let changed = MASTER
        .replace("Welcome!", "Hello")
        .replace("{count} {name}", "{name} {count}");
    assert_eq!(source, generate(&changed).unwrap());
    assert!(source.contains("text_belt_item_name"));
    assert!(!source.contains("hForeign"));
    assert!(!source.contains("Welcome!"));
    assert!(
        Source::parse(MASTER)
            .unwrap()
            .rust_bindings("bad owner")
            .is_err()
    );
    for collision in [
        r#"{"beltName":"a","belt_name":"b"}"#,
        r#"{"belt":{"name":"a"},"belt_name":"b"}"#,
        r#"{"belt":"{argId} {arg_id}"}"#,
    ] {
        assert!(
            generate(collision)
                .unwrap_err()
                .contains("identifier collision")
        );
    }
    assert!(generate(r#"{"overrides":{"bg3":{"hA":"A"}}}"#).is_err());
}

#[test]
#[ignore = "compiles and runs an isolated native consumer against the standalone SDK with rustc"]
fn standalone_consumer_preserves_types_and_rejects_mistyped_calls() -> io::Result<()> {
    let root = env::current_exe()?.with_file_name(format!("bindings-{}", std::process::id()));
    fs::create_dir(&root)?;
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bindings = root.join("messages.rs");
    let sdk = root.join("libgatekit_sdk.rlib");
    let client = root.join(format!("client{}", env::consts::EXE_SUFFIX));
    fs::write(
        &bindings,
        Source::parse(MASTER)
            .unwrap()
            .rust_bindings("example/belt")
            .unwrap(),
    )?;
    let rustc = || {
        let mut cmd = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        cmd.args(["--edition=2024", "-Dwarnings", "-Cdebuginfo=0"]);
        cmd
    };
    let library = rustc()
        .args(["--crate-type=rlib", "--crate-name=gatekit_sdk"])
        .arg(crate_dir.join("../../sdk/rust/lib.rs"))
        .arg("-o")
        .arg(&sdk)
        .output()?;
    assert!(library.status.success(), "{library:?}");
    let build = || {
        let mut cmd = rustc();
        cmd.arg(crate_dir.join("tests/fixtures/bindings.rs"))
            .env("GATEKIT_TEST_BINDINGS", &bindings)
            .arg("--extern")
            .arg(format!("gatekit_sdk={}", sdk.display()))
            .arg("-o")
            .arg(&client);
        cmd
    };
    let invalid = build().arg("--cfg=fail_types").output()?;
    assert!(!invalid.status.success());
    let diagnostics = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        diagnostics.contains("E0308") && diagnostics.contains("E0277"),
        "{diagnostics}"
    );
    let compiled = build().output()?;
    assert!(compiled.status.success(), "{compiled:?}");
    let run = Command::new(&client).output()?;
    assert!(run.status.success(), "{run:?}");
    let symbols = client.with_extension("pdb");
    if symbols.try_exists()? {
        fs::remove_file(symbols)?;
    }
    for file in [bindings, sdk, client] {
        fs::remove_file(file)?;
    }
    fs::remove_dir(root)
}
