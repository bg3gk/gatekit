use super::*;
use gatekit_i18n::Variant;
#[cfg(test)]
use gatekit_i18n::loca;
pub(crate) use gatekit_session::localization::relative;
#[cfg(test)]
use gatekit_session::localization::stock as game_strings;
pub(crate) fn publish(
    files: &mut crate::project::Collect<'_>,
    lang: &str,
    variant: Variant,
    rows: &[gatekit_i18n::Entry],
) -> io::Result<()> {
    let bytes = gatekit_i18n::xml::write(rows).map_err(io::Error::other)?;
    if bytes.len() > 64 << 20 {
        return Err(fail("Generated localization exceeds 64 MiB"));
    }
    let target = format!(
        "Data/{}",
        relative(lang, variant).to_string_lossy().replace('\\', "/")
    );
    files.generated(&target, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_i18n::{Entry, xml};
    use std::io::Write;

    /// Keep controls outside the set of GateKit handles. Seeing their text in
    /// the renderer proves the corresponding native file was actually read.
    #[test]
    #[ignore = "Generate a managed loose import for the Arcana and Frost examples"]
    fn managed_loose_probe() -> io::Result<()> {
        use gatekit_i18n::{Catalog, stable_handle};
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let examples = workspace.join("sdk/examples");
        let arcana = examples.join("resources/package/Locales");
        let frost = examples.join("overrides/package/Locales");
        let title = stable_handle("gatekit/arcana", "spells.title");
        let learned = stable_handle("gatekit/arcana", "spells.learned");
        let fireball = "h297f1716g8822g481fgb2bcg6c7a0f6f757c";
        let row = |handle: &str, version, text: &str| Entry {
            handle: handle.into(),
            version,
            text: text.into(),
        };
        let markup = [
            row(&title, 4, "GateKitLoose-RU-XML-Title"),
            row(
                "hf1780090g5d03g4f06ga676gbff6e9017d01",
                1,
                "GateKitLoose-RU-XML-Control-Only",
            ),
        ];
        let russian = [
            row(fireball, 2, "GateKitLoose-RU-LOCA-Spell"),
            row(
                "hf1780090g5d03g4f06ga676gbff6e9017d02",
                1,
                "GateKitLoose-RU-LOCA-Control-Only",
            ),
        ];
        let english = [
            row(&learned, 7, "GateKitLoose-EN-Learned-[1]-[2]"),
            row(
                "hf1780090g5d03g4f06ga676gbff6e9017d03",
                1,
                "GateKitLoose-EN-Control-Only",
            ),
        ];
        let mut lengths = BTreeSet::new();
        let mut texts = BTreeSet::new();
        let mut check = |source: &str, entry: &Entry| {
            assert!(
                lengths.insert(entry.text.len()),
                "Repeated probe byte length: {}",
                entry.text
            );
            assert!(texts.insert(entry.text.clone()));
            println!(
                "{source} {} v{} {} bytes {}",
                entry.handle,
                entry.version,
                entry.text.len(),
                entry.text
            );
        };
        for lang in ["ru", "en"] {
            let catalog = Catalog::inspect(
                lang,
                [
                    ("gatekit/arcana", arcana.as_path()),
                    ("gatekit/frost", frost.as_path()),
                ],
            )
            .map_err(io::Error::other)?;
            for export in catalog.exports().map_err(io::Error::other)? {
                if export.entry.handle == title
                    || export.entry.handle == learned
                    || export.entry.handle == fireball
                {
                    check(lang, &export.entry);
                }
            }
        }
        for entry in markup.iter().chain(&russian).chain(&english) {
            check("loose", entry)
        }
        assert_eq!(lengths.len(), 11);
        let target = profile::resolve(&workspace.join("target"))?;
        let home = target.join(format!("loose-probe-{}", crate::profile::unique()?));
        fs::create_dir(&home)?;
        let root = home.join("Imports/GateKitLooseProbe");
        for (path, bytes, expected) in [
            (
                "Data/Mods/GustavX/Localization/Russian/LooseProbe.xml",
                xml::write(&markup),
                markup,
            ),
            (
                "Data/Localization/Russian/LooseProbe.loca",
                loca::write(&russian),
                russian,
            ),
            (
                "Data/Localization/English/LooseProbe.loca",
                loca::write(&english),
                english,
            ),
        ] {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap())?;
            let mut out = fs::File::create_new(&file)?;
            out.write_all(&bytes.map_err(io::Error::other)?)?;
            out.sync_all()?;
            drop(out);
            let rows = gatekit_i18n::native_entries(&fs::read(&file)?, path.ends_with(".loca"), 2)
                .map_err(io::Error::other)?;
            assert_eq!(&*rows, &expected);
            println!("{} {path}", crate::digest(&file)?);
        }
        println!("Import {}", root.display());
        Ok(())
    }
    #[test]
    #[ignore = "Generate explicit collision fixtures for the two retail renderers"]
    fn localization_matrix() -> io::Result<()> {
        use crate::project::{Mapping, Project};
        let root = profile::resolve(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
        let dir = root.join(format!("localization-matrix-{}", crate::profile::unique()?));
        fs::create_dir(&dir)?;
        let mut project = Project::default();
        let mut add = |name: &str, target: String, bytes: &[u8]| -> io::Result<()> {
            fs::File::create_new(dir.join(name))?.write_all(bytes)?;
            project.files.push(Mapping {
                source: name.into(),
                target: Some(target),
            });
            Ok(())
        };
        let entry = |layer: &str, id: u8, version: u16| Entry {
            handle: match id {
                10 => "h297f1716g8822g481fgb2bcg6c7a0f6f757c".into(),
                11 => "h6d2c0287g9bf5g447dgace4g112975feaa66".into(),
                _ => format!("hf1780090g5d03g4f06ga676gbff6e9017b{id:02}"),
            },
            version,
            text: format!("GateKitProbe{layer}-{id:02}"),
        };
        for (layer, priority) in [("PA", 0), ("PB", 10)] {
            let own = if layer == "PA" { 1 } else { 2 };
            let rows = [
                entry(layer, own, 1),
                entry(layer, 3, 1),
                entry(layer, 4, 1),
                entry(layer, 5, if layer == "PA" { 3 } else { 1 }),
                entry(layer, 13, 1),
            ];
            let bytes = loca::write(&rows).map_err(io::Error::other)?;
            let xml = xml::write(&[entry(layer, 14, 1), entry(layer, own + 14, 1)])
                .map_err(io::Error::other)?;
            let mut pak = super::super::tests::pack(&[
                (&format!("Localization/Russian/{layer}.loca"), &bytes),
                (
                    &format!("Mods/GustavX/Localization/Russian/{layer}.xml"),
                    &xml,
                ),
            ]);
            pak[21] = priority;
            add(
                &format!("{layer}.pak"),
                format!("Mods/GateKit{layer}.pak"),
                &pak,
            )?;
        }
        let loose = loca::write(&[
            entry("LL", 4, 1),
            entry("LL", 5, 2),
            entry("LL", 6, 1),
            entry("LL", 7, 3),
            entry("LL", 8, 1),
            entry("LL", 9, 1),
            entry("LL", 10, 2),
            entry("LL", 11, 2),
        ])
        .map_err(io::Error::other)?;
        add(
            "Loose.loca",
            "Data/Localization/Russian/GateKitMatrix.loca".into(),
            &loose,
        )?;
        let xml = xml::write(&[
            entry("XM", 6, 1),
            entry("XM", 7, 1),
            entry("XM", 8, 3),
            entry("XM", 10, 2),
            entry("XM", 11, 1),
            entry("XM", 12, 1),
            entry("XM", 13, 1),
            entry("XM", 14, 1),
        ])
        .map_err(io::Error::other)?;
        add(
            "Loose.xml",
            "Data/Mods/GustavX/Localization/Russian/GateKitMatrix.xml".into(),
            &xml,
        )?;
        let xml =
            xml::write(&[entry("ZZ", 14, 1), entry("ZZ", 12, 1)]).map_err(io::Error::other)?;
        add(
            "Final.xml",
            "Data/Mods/GustavX/Localization/Russian/ZZ.xml".into(),
            &xml,
        )?;
        let file = dir.join("gatekit.toml");
        fs::File::create_new(&file)?.write_all(
            toml::to_string(&project)
                .map_err(io::Error::other)?
                .as_bytes(),
        )?;
        println!("Project {}", file.display());
        Ok(())
    }

    /// Unique handles distinguish a file being opened from a string being
    /// registered. Check both the handle pool and the string in the renderer.
    #[test]
    #[ignore = "Generate a local private launch project for renderer observations"]
    fn localization_probe() -> io::Result<()> {
        let parent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target");
        let dir = profile::resolve(&parent)?.join("localization-probe");
        fs::create_dir(&dir)?;
        let mut project = crate::project::Project::default();
        for (n, scope) in [
            "",
            "Mods/GustavX/",
            "Mods/Gustav/",
            "Mods/Shared/",
            "Mods/SharedDev/",
            "Mods/ModMenu/",
        ]
        .into_iter()
        .enumerate()
        {
            for (index, ext) in ["loca", "xml"].into_iter().enumerate() {
                let id = 2 * n + index;
                let entries = [Entry {
                    handle: format!("hf1780090g5d03g4f06ga676gbff6e9017a{id:02}"),
                    version: 1,
                    text: format!("GateKitProbeRU-{id:02}"),
                }];
                let data = if ext == "loca" {
                    loca::write(&entries)
                } else {
                    xml::write(&entries)
                }
                .map_err(io::Error::other)?;
                let file = format!("Probe{id:02}.{ext}");
                fs::File::create_new(dir.join(&file))?.write_all(&data)?;
                project.files.push(crate::project::Mapping {
                    source: file.clone().into(),
                    target: Some(format!("Data/{scope}Localization/Russian/{file}")),
                });
            }
        }
        fs::File::create_new(dir.join("gatekit.toml"))?.write_all(
            toml::to_string(&project)
                .map_err(io::Error::other)?
                .as_bytes(),
        )?;
        Ok(())
    }
    #[test]
    #[ignore = "Requires the English and Russian retail archives in BG3_INSTALL"]
    fn retail_locales() -> io::Result<()> {
        let data = PathBuf::from(std::env::var_os("BG3_INSTALL").unwrap()).join("Data");
        for (locale, fireball) in [("en", "Fireball"), ("ru", "Огненный шар")] {
            let strings = game_strings(&data, locale)?;
            assert_eq!(strings["h297f1716g8822g481fgb2bcg6c7a0f6f757c"], fireball);
            let description = &strings["h2c2809afg17f9g4dc1g9424g75bc6cf60c69"];
            assert!(description.contains("[1]") && description.contains("[2]"));
            eprintln!("{locale} has {} handles", strings.len());
        }
        Ok(())
    }
}
