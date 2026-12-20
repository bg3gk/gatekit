//! Build native BG3 actions from the two Rust marker policies.
use gatekit_host::Host;
use gatekit_live_provider::decoder::Decoder;
use gatekit_live_provider::review::marker::MARKER_OBSERVATION;
use sha2::{Digest, Sha256};
use std::{env, error::Error, fmt::Write as _, fs, path::Path};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const META: &[u8] = include_bytes!("../../effect/package/Mods/GateKitEffect/meta.lsx");

#[path = "../../effect/mods/quiet-marker/lib.rs"]
mod quiet_marker;
#[path = "../../effect/mods/scout-marker/lib.rs"]
mod scout_marker;

struct Content {
    names: String,
    spells: String,
    statuses: String,
    spellset: String,
    report: String,
}

fn name_id(index: u8, field: u8) -> String {
    format!("hd9fbde65gf2f9g4125g8072g37b1{index:06x}{field:02x}")
}

fn add_action(
    content: &mut Content,
    index: u8,
    key: &str,
    label: &str,
    description: &str,
    icon: &str,
    properties: &str,
) -> Result<()> {
    let name = name_id(index, 1);
    let desc = name_id(index, 2);
    for (id, text) in [(&name, label), (&desc, description)] {
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        writeln!(
            content.names,
            "  <content contentuid=\"{id}\" version=\"1\">{escaped}</content>"
        )?;
    }
    writeln!(
        content.spells,
        r#"
new entry "Shout_{key}"
type "SpellData"
data "SpellType" "Shout"
using "Shout_GateKitMarker"
data "SpellProperties" "{properties}"
data "TooltipStatusApply" ""
data "Icon" "{icon}"
data "DisplayName" "{name};1"
data "Description" "{desc};1""#
    )?;
    writeln!(content.spellset, "add spell \"Shout_{key}\"")?;
    Ok(())
}

fn compile() -> Result<Content> {
    let mut content = Content {
        names: include_str!("../../effect/names.xml")
            .trim_end()
            .strip_suffix("</contentList>")
            .ok_or("Invalid base localization")?
            .into(),
        spells: include_str!(
            "../../effect/package/Public/GateKitEffect/Stats/Generated/Data/Spell_Shout.txt"
        )
        .into(),
        statuses: include_str!(
            "../../effect/package/Public/GateKitEffect/Stats/Generated/Data/Status_EFFECT.txt"
        )
        .into(),
        spellset: include_str!(
            "../../effect/package/Public/GateKitEffect/Stats/Generated/SpellSet.txt"
        )
        .into(),
        report: format!(
            "Subject {MARKER_OBSERVATION}\nQuiet Marker Rust source SHA-256 {:x}\nScout Marker Rust source SHA-256 {:x}\n",
            Sha256::digest(quiet_marker::SOURCE),
            Sha256::digest(scout_marker::SOURCE)
        ),
    };
    let rules = [
        ("Equal", "Agreement, both quiet", false, None, "Action_Hide"),
        (
            "Opposed",
            "Agreement, packages disagree",
            true,
            None,
            "Action_Help",
        ),
        (
            "Scout",
            "Prefer Scout Marker",
            true,
            Some("scout-marker"),
            "Spell_Evocation_Light",
        ),
        (
            "Quiet",
            "Prefer Quiet Marker",
            true,
            Some("quiet-marker"),
            "Spell_Abjuration_BladeWard",
        ),
    ];
    let policy = |key: &str| format!("GATEKIT_POLICY_{}", key.to_ascii_uppercase());
    let clear_policy = rules
        .iter()
        .map(|(key, ..)| format!("RemoveStatus({})", policy(key)))
        .collect::<Vec<_>>()
        .join(";");
    let mut host = Host::new(MARKER_OBSERVATION.into());
    let quiet = host.load("quiet-marker", quiet_marker::request_marker())?;
    let mut scout = 0;
    for (ordinal, (key, label, wants_marker, rule, icon)) in rules.into_iter().enumerate() {
        let index = ordinal as u8;
        scout = host.load("scout-marker", scout_marker::request_marker(wants_marker))?;
        // BG3 can complete a removal after the functors in this cast have
        // run. Never request removal of an indicator we are about to apply.
        let mut functors = rules
            .iter()
            .filter(|(other, ..)| *other != key)
            .map(|(old, ..)| format!("RemoveStatus({})", policy(old)))
            .collect::<Vec<_>>()
            .join(";");
        write!(functors, ";ApplyStatus({},100,-1)", policy(key))?;
        let decision = host.decision(rule);
        let outcome = if decision == Some(true) {
            functors
                .push_str(";IF(not HasStatus('GATEKIT_MARKER')):ApplyStatus(GATEKIT_MARKER,100,2)");
            "Apply a two-turn marker only when absent."
        } else {
            "Leave the current marker to its existing owner and lifetime."
        };
        let scout_request = if host.participants()["scout-marker"].visible {
            "visible"
        } else {
            "no new marker"
        };
        let quiet_request = if host.participants()["quiet-marker"].visible {
            "visible"
        } else {
            "no new marker"
        };
        let description = format!(
            "Quiet Marker requests {quiet_request}. Scout Marker requests {scout_request}. Rule: {label}. {outcome}"
        );
        let id = policy(key);
        let name = name_id(index, 1);
        let desc = name_id(index, 2);
        writeln!(
            content.statuses,
            r#"
new entry "{id}"
type "StatusData"
data "StatusType" "EFFECT"
data "DisplayName" "{name};1"
data "Description" "{desc};1"
data "Icon" "{icon}"
data "StackId" "{id}"
data "TickType" "StartTurn""#
        )?;
        add_action(
            &mut content,
            index,
            &format!("GateKitPolicy{key}"),
            label,
            &description,
            icon,
            &functors,
        )?;
        writeln!(
            content.report,
            "{key}: {description} SpellProperties={functors}"
        )?;
    }
    if !host.unload("scout-marker", scout)
        || !host.unload("quiet-marker", quiet)
        || host.decision(None).is_some()
    {
        return Err("Unexpected decision after unloading both packages".into());
    }
    add_action(
        &mut content,
        4,
        "GateKitPolicyRelease",
        "Release marker policy",
        "Withdraw both policy indicators. The game retains any active marker and its current lifetime.",
        "Action_Disengage",
        &clear_policy,
    )?;
    add_action(
        &mut content,
        5,
        "GateKitOtherWriter",
        "Independent marker writer",
        "Qualification action. Apply an independently owned ten-turn marker to an unmarked actor.",
        "Spell_Transmutation_Longstrider",
        "IF(not HasStatus('GATEKIT_MARKER')):ApplyStatus(GATEKIT_MARKER,100,10)",
    )?;
    add_action(
        &mut content,
        6,
        "GateKitOtherClear",
        "Independent marker removal",
        "Qualification action. A second writer removes the marker. When it has disappeared, use Independent marker writer.",
        "Action_Hide",
        "RemoveStatus(GATEKIT_MARKER)",
    )?;
    content.names.push_str("</contentList>\n");
    writeln!(
        content.report,
        "Release: unloaded both packages; engine operation: {clear_policy}"
    )?;
    Ok(content)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [destination, decoder] = args.as_slice() else {
        return Err("Expected NEW_OUTPUT_DIRECTORY LSLIB_TOOLS_DIRECTORY".into());
    };
    let decoder = Decoder::open(Path::new(decoder))?;
    let content = compile()?;
    fs::create_dir(destination)?;
    let out = fs::canonicalize(destination)?;
    let package = out.join("package");
    let metadata = package.join("Mods/GateKitEffect");
    let generated = package.join("Public/GateKitEffect/Stats/Generated");
    fs::create_dir_all(&metadata)?;
    fs::create_dir_all(generated.join("Data"))?;
    fs::write(metadata.join("meta.lsx"), META)?;
    fs::write(generated.join("Data/Spell_Shout.txt"), content.spells)?;
    fs::write(generated.join("Data/Status_EFFECT.txt"), content.statuses)?;
    fs::write(generated.join("SpellSet.txt"), content.spellset)?;
    let names = out.join("names.xml");
    fs::write(&names, content.names)?;
    for language in ["English", "Russian"] {
        let path = package.join("Localization").join(language);
        fs::create_dir_all(&path)?;
        decoder.compile_localization(&names, &path.join("GateKitEffect.loca"))?;
    }
    let pak = out.join("GateKitEffect.pak");
    decoder.build_package(&package, &pak)?;
    let digest = Sha256::digest(fs::read(pak)?);
    fs::write(
        out.join("policy.txt"),
        format!("{}{digest:x}  GateKitEffect.pak\n", content.report),
    )?;
    println!("Built marker policy package {digest:x}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_scout_preference_applies_a_marker_and_release_does_not_clear_it() -> Result<()> {
        let content = compile()?;
        let entries = content.spells.split("new entry ");
        for key in ["Equal", "Opposed", "Quiet", "Scout", "Release"] {
            let name = format!(r#""Shout_GateKitPolicy{key}""#);
            let mut actions = entries.clone().filter(|entry| entry.starts_with(&name));
            let action = actions.next().ok_or("Missing marker policy action")?;
            assert!(actions.next().is_none(), "{key}");
            let properties = action
                .lines()
                .find(|s| s.starts_with("data \"SpellProperties\""))
                .ok_or("Missing marker policy properties")?;
            assert_eq!(
                properties.contains("GATEKIT_MARKER"),
                key == "Scout",
                "{key}"
            );
            if key == "Scout" {
                assert!(properties.contains("HasStatus('GATEKIT_MARKER')"));
                assert!(properties.contains("ApplyStatus(GATEKIT_MARKER,100,2)"));
            }
            for indicator in ["Equal", "Opposed", "Quiet", "Scout"] {
                let id = format!("GATEKIT_POLICY_{}", indicator.to_ascii_uppercase());
                assert_eq!(
                    properties.contains(&format!("RemoveStatus({id})")),
                    indicator != key
                );
                assert_eq!(
                    properties.contains(&format!("ApplyStatus({id},")),
                    indicator == key
                );
            }
        }
        Ok(())
    }
}
