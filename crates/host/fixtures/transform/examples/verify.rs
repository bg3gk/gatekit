//! Run with cargo run --locked --offline --example verify in this fixture.
use std::{env, fs, io, path::Path, process::Command};

fn run(command: &mut Command) -> io::Result<()> {
    if command.status()?.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("Failed: {command:?}")))
    }
}

fn main() -> io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = root.ancestors().nth(4).unwrap();
    let visibility = workspace.join("examples/dialogue-bow");
    let out = root
        .join("target")
        .join(format!("fixtures-{}", std::process::id()));
    fs::create_dir_all(out.parent().unwrap())?;
    fs::create_dir(&out)?;
    let wasm = out.join("wasm32-unknown-unknown/release");
    let build = |dir: &Path| {
        let mut cargo = Command::new(env!("CARGO"));
        cargo
            .current_dir(dir)
            .args([
                "build",
                "--locked",
                "--offline",
                "--release",
                "--target-dir",
            ])
            .arg(&out);
        cargo
    };
    let target = ["--target", "wasm32-unknown-unknown"];
    run(build(root).arg("--lib"))?;
    let provider = out.join("Fixture_TestProvider");
    fs::create_dir(&provider)?;
    fs::copy(
        root.join("provider/manifest.toml"),
        provider.join("manifest.toml"),
    )?;
    fs::copy(
        out.join("release/transform.dll"),
        provider.join("Fixture_TestProvider.dll"),
    )?;
    for variant in [
        "base",
        "control",
        "short-reply",
        "fault",
        "exhaust",
        "changed-import",
    ] {
        let mut cargo = build(root);
        cargo.arg("--lib").args(target);
        if variant != "base" {
            cargo.args(["--features", variant]);
        }
        run(&mut cargo)?;
        let package = out.join(variant).join("Reload/example/transform");
        fs::create_dir_all(&package)?;
        fs::copy(
            root.join("guest/manifest.toml"),
            package.join("manifest.toml"),
        )?;
        fs::copy(
            wasm.join("transform.wasm"),
            package.join("Example_Transform.wasm"),
        )?;
    }
    run(build(&visibility)
        .args(target)
        .args(["--lib", "--examples"]))?;
    let rule = out.join("Example_DialogueBow");
    fs::create_dir_all(rule.join("Locales"))?;
    for file in ["manifest.toml", "Locales/en.json", "Locales/ru.json"] {
        fs::copy(visibility.join(file), rule.join(file))?;
    }
    fs::copy(
        wasm.join("dialogue_bow.wasm"),
        rule.join("Example_DialogueBow.wasm"),
    )?;
    let counter = out.join("Example_Counter");
    fs::create_dir(&counter)?;
    fs::copy(
        root.join("counter/manifest.toml"),
        counter.join("manifest.toml"),
    )?;
    fs::copy(
        wasm.join("examples/isolation.wasm"),
        counter.join("Example_Counter.wasm"),
    )?;
    run(Command::new(env!("CARGO"))
        .current_dir(workspace)
        .args([
            "test",
            "--locked",
            "--offline",
            "-p",
            "gatekit-host",
            "--lib",
            "--",
            "--ignored",
            "installed_visibility_and_fit",
            "installed_transform_recovery",
            "wasm_transform_batch_through_host",
            "two_guests_publish_together",
            "transform_cost",
            "verified_snapshot_commits_on_event_thread",
            "wasm_trap_preserves_the_independent_counter",
            "dialogue_bow_proposes_only",
        ])
        .env("GATEKIT_PROVIDER_PACKAGE", provider)
        .env(
            "GATEKIT_WASM_PACKAGE",
            out.join("base/Reload/example/transform"),
        )
        .env("GATEKIT_TRANSFORM_VARIANTS", &out)
        .env("GATEKIT_VISIBILITY_PACKAGE", rule)
        .env(
            "GATEKIT_INVALID_RECEIPT",
            wasm.join("examples/invalid_receipt.wasm"),
        )
        .env("GATEKIT_ISOLATION_PACKAGE", counter))?;
    fs::remove_dir_all(out)
}
