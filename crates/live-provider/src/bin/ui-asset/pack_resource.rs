//! Rebuild the controlled native UI archive using pinned BG3 tools and source.
use super::Result;
use gatekit_live_provider::decoder::{Decoder, digest, locked};
use std::{env, ffi::OsString, fs, path::Path, process::Command};

const BASE_DIGEST: &str = "ad70ee30fd4fb7563848a2b350842352387afd824aef2986f9c17ece50957a88";
const MEMBERS: [&str; 6] = [
    "Localization/English/GateKitEffect.loca",
    "Localization/Russian/GateKitEffect.loca",
    "Mods/GateKitEffect/meta.lsx",
    "Public/GateKitEffect/Stats/Generated/Data/Spell_Shout.txt",
    "Public/GateKitEffect/Stats/Generated/Data/Status_EFFECT.txt",
    "Public/GateKitEffect/Stats/Generated/SpellSet.txt",
];
const RESOURCE: &str = "Mods/GateKitEffect/GUI/Resources/Resources.xaml";

pub(super) fn run(args: Vec<OsString>) -> Result<()> {
    let [game, base, request, tools, destination] = args.as_slice() else {
        return Err("Expected pack-resource GAME_PAK VERIFIED_BASE_PAK REQUEST_JSON LSLIB_TOOLS_DIR NEW_OUTPUT_DIRECTORY".into());
    };
    let game = Path::new(game).canonicalize()?;
    let base = Path::new(base).canonicalize()?;
    let request = Path::new(request).canonicalize()?;
    let _game_pin = locked(&game)?;
    let base_pin = locked(&base)?;
    if digest(&base_pin)? != BASE_DIGEST {
        return Err("Expected the verified v5 control PAK".into());
    }
    let _request_pin = locked(&request)?;
    let decoder = Decoder::open(Path::new(tools))?;
    fs::create_dir(destination)?;
    let destination = Path::new(destination).canonicalize()?;
    let tree = destination.join("package");
    let asset = destination.join("MainMenu.xaml");
    decoder.extract(&game, "Mods/MainUI/GUI/Pages/MainMenu.xaml", &asset)?;
    for member in MEMBERS {
        let output = tree.join(member);
        fs::create_dir_all(output.parent().expect("member has a parent"))?;
        decoder.extract(&base, member, &output)?;
    }
    let resource = tree.join(RESOURCE);
    fs::create_dir_all(resource.parent().expect("resource has a parent"))?;
    let run = Command::new(env::current_exe()?)
        .arg(&asset)
        .arg("--request")
        .arg(&request)
        .arg("--emit-style-action")
        .arg(&resource)
        .output()?;
    if !run.status.success() {
        return Err(format!(
            "Native UI staging failed: {}",
            String::from_utf8_lossy(&run.stderr)
        )
        .into());
    }
    fs::write(destination.join("request.txt"), run.stdout)?;
    let archive = destination.join("GateKitEffect.pak");
    decoder.build_package(&tree, &archive)?;
    println!(
        "{} SHA-256 {}",
        archive.display(),
        digest(locked(&archive)?)?
    );
    Ok(())
}
