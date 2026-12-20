//! Read installed translations for the selected renderer.
use crate::{Plan, checked, fail, media::Base, resolve, validate_writable_file};
use gatekit_i18n::{Gender, Variant, bg3_language, loca};
use gatekit_packages::archive;
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
};

pub fn relative(language: &str, variant: Variant) -> PathBuf {
    Path::new("Mods/GustavX/Localization").join(variant.relative_path(language, "GateKit", "xml"))
}

pub fn published(
    data: &Path,
    locale: &str,
) -> io::Result<BTreeMap<Variant, HashMap<String, String>>> {
    let lang = bg3_language(locale).ok_or_else(|| fail("Unknown game language"))?;
    let mut result = BTreeMap::new();
    let genders = [Gender::Male, Gender::Female, Gender::Neutral];
    for speaker in genders {
        for listener in genders {
            let variant = Variant { speaker, listener };
            let file = data.join(relative(lang, variant));
            if file.try_exists()? {
                let file = resolve(&file)?;
                validate_writable_file(&file)?;
                if checked(&file)?.len() > 64 << 20 {
                    return Err(fail("Generated localization exceeds 64 MiB"));
                }
                let records =
                    gatekit_i18n::xml::read(&fs::read(&file)?).map_err(io::Error::other)?;
                result.insert(
                    variant,
                    records.into_iter().map(|e| (e.handle, e.text)).collect(),
                );
            }
        }
    }
    Ok(result)
}

/// Only load the default speaker/listener pair for direct SDK handle lookup.
/// Variant selection belongs to the game and explicit variant requests.
pub fn stock(data: &Path, locale: &str) -> io::Result<HashMap<String, String>> {
    let mut strings = HashMap::new();
    let lang = bg3_language(locale).ok_or_else(|| fail("Unknown game language"))?;
    for language in std::iter::once(lang).chain((lang != "English").then_some("English")) {
        let pak = if language == "English" {
            "Localization/English.pak".into()
        } else {
            format!("Localization/{language}/{language}.pak")
        };
        let path = resolve(&data.join(&pak))?;
        let mut reader = archive::Archive::open(&path)?;
        let name = format!("Localization/{language}/{language}.loca");
        let bytes = reader
            .read_bounded(&name, 128 << 20)
            .map_err(|e| io::Error::other(format!("{pak}: {e}")))?;
        for entry in loca::read(&bytes).map_err(io::Error::other)? {
            strings.entry(entry.handle).or_insert(entry.text);
        }
    }
    Ok(strings)
}

pub fn published_strings(
    plan: &Plan,
) -> io::Result<
    std::collections::BTreeMap<gatekit_i18n::Variant, std::collections::HashMap<String, String>>,
> {
    if plan.container_sid.is_none() {
        return Ok(Default::default());
    }
    let game = plan
        .exe
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing game directory"))?;
    published(&game.join("Data"), &plan.locale)
}
pub fn game_strings(plan: &Plan) -> io::Result<std::collections::HashMap<String, String>> {
    if plan.container_sid.is_none() {
        return Ok(Default::default());
    }
    let game = plan
        .exe
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| fail("Missing game directory"))?;
    let base = Base::read(game)?;
    stock(&base.source.join("Data"), &plan.locale)
}
