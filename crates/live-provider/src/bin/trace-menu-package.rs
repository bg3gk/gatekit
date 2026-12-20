//! Build the GateKit pause controls against the qualified stock menu asset.

use gatekit_live_provider::decoder::{Decoder, digest, locked};
use std::{env, error::Error, fs, path::Path};

const BASE_HASH: &str = "1722163df630e7064b4398a240c70104c27a59f277f832e1a97210354b0a5238";
const MENU_HASH: &str = "15de5125273d44a0014efa3b9af4d89b07b05d8c87b1b3463cf5a89a316eac0c";
const MENU: &str = "Mods/MainUI/GUI/Pages/GameMenu.xaml";
const PANEL: &str = include_str!("../../ui-trace-control/Panel.xaml");
const ANCHOR: &str = "                <StackPanel x:Name=\"PanelButtons\"";
const CAMPAIGN_MEMBERS: [&str; 6] = [
    "Localization/English/GateKitEffect.loca",
    "Localization/Russian/GateKitEffect.loca",
    "Mods/GateKitEffect/meta.lsx",
    "Public/GateKitEffect/Stats/Generated/Data/Spell_Shout.txt",
    "Public/GateKitEffect/Stats/Generated/Data/Status_EFFECT.txt",
    "Public/GateKitEffect/Stats/Generated/SpellSet.txt",
];

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [game, base, tools, output] = args.as_slice() else {
        return Err("Expected GAME_PAK CAMPAIGN_EFFECT_PAK LSLIB_TOOLS_DIR NEW_OUTPUT_DIR".into());
    };
    let game = Path::new(game).canonicalize()?;
    let base = Path::new(base).canonicalize()?;
    let _game = locked(&game)?;
    let held_base = locked(&base)?;
    if digest(&held_base)? != BASE_HASH {
        return Err("Campaign effect package differs from the qualified base".into());
    }
    let decoder = Decoder::open(Path::new(tools))?;
    fs::create_dir(output)?;
    let output = Path::new(output).canonicalize()?;
    let original = output.join("GameMenu.xaml");
    decoder.extract(&game, MENU, &original)?;
    let held_original = locked(&original)?;
    if digest(&held_original)? != MENU_HASH {
        return Err("Pause menu differs from the qualified stock asset".into());
    }
    let mut menu = fs::read_to_string(&original)?;
    let mut anchors = menu.match_indices(ANCHOR);
    let (position, _) = anchors.next().ok_or("Pause menu panel anchor is missing")?;
    if anchors.next().is_some() {
        return Err("Pause menu panel anchor is ambiguous".into());
    }
    menu.insert_str(position, PANEL);
    roxmltree::Document::parse(&menu)?;

    let tree = output.join("package");
    for member in CAMPAIGN_MEMBERS {
        let path = tree.join(member);
        fs::create_dir_all(path.parent().expect("package member has a parent"))?;
        decoder.extract(&base, member, &path)?;
    }
    let replacement = tree.join(MENU);
    fs::create_dir_all(replacement.parent().expect("pause menu has a parent"))?;
    fs::write(replacement, menu)?;
    let package = output.join("GateKitEffect.pak");
    decoder.build_package(&tree, &package)?;
    println!(
        "{} SHA-256 {}",
        package.display(),
        digest(locked(&package)?)?
    );
    Ok(())
}
