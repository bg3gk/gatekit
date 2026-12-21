//! Offline localization tools. Inspection and export never run package code.
use clap::{Parser, Subcommand, ValueEnum};
use gatekit_game::checked;
use gatekit_i18n::{
    BG3_LANGUAGES, Catalog, Entry, Source, Variant, bg3_language, loca, locale_files,
    stable_handle, xml,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[path = "gatekit-i18n/search.rs"]
mod search;

#[derive(Parser)]
#[command(
    version,
    about = "Inspect, validate and export GateKit and BG3 localization"
)]
struct Tool {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check every locale statically. Supply packages in content order.
    Check {
        #[command(flatten)]
        coverage: Coverage,
        #[arg(required=true,value_name="OWNER=LOCALES",value_parser=package)]
        packages: Vec<Package>,
    },
    /// Generate Rust SDK accessors from the owning English catalog.
    Bindings {
        #[arg(value_name="OWNER=LOCALES",value_parser=package)]
        package: Package,
        /// Write a new file. By default write the module to standard output.
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Prepare native BG3 localization resources under a new directory.
    Export {
        #[arg(long, short)]
        output: PathBuf,
        #[arg(long, short, value_enum, default_value = "loca")]
        format: Format,
        /// BCP 47 language. By default export all supported languages present.
        #[arg(long, short)]
        language: Option<String>,
        #[arg(long, default_value = "GateKit")]
        stem: String,
        /// Preserve versions of existing handles from a native reference.
        #[arg(long)]
        base: Option<PathBuf>,
        #[arg(required=true,value_name="OWNER=LOCALES",value_parser=package)]
        packages: Vec<Package>,
    },
    /// Print an auto-generated handle or look up a declared export.
    Handle {
        owner: String,
        key: String,
        #[arg(long)]
        locales: Option<PathBuf>,
    },
    /// Convert between native .loca and .xml. Never overwrite the destination.
    Convert { input: PathBuf, output: PathBuf },
    /// Find handles, text and related Stats records in files or PAK archives.
    Search(search::Filters),
}

#[derive(Default, clap::Args)]
struct Coverage {
    /// Require the owner's English key set in each supplied language.
    #[arg(long)]
    complete: bool,
    /// Require complete translations for all 15 BG3 languages in each owning package.
    #[arg(long)]
    all_bg3: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Loca,
    Xml,
    Both,
}

#[derive(Clone)]
struct Package {
    owner: String,
    dir: PathBuf,
}

fn package(arg: &str) -> Result<Package, String> {
    let (owner, dir) = arg
        .split_once('=')
        .ok_or("Expected publisher/package=path/to/Locales")?;
    if !gatekit_sdk::valid_package_id(owner) || dir.is_empty() {
        return Err("Expected publisher/package=path/to/Locales".into());
    }
    Ok(Package {
        owner: owner.into(),
        dir: dir.into(),
    })
}

fn read_source(tag: &str, path: &Path) -> Result<Source, String> {
    let bytes = read(path, gatekit_i18n::SOURCE_LIMIT)?;
    std::str::from_utf8(&bytes)
        .map_err(|e| e.to_string())
        .and_then(|text| Source::parse_for_language(tag, text))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn languages(packages: &[Package], coverage: Coverage) -> Result<BTreeSet<String>, String> {
    let mut languages = BTreeSet::new();
    let mut owners = BTreeSet::new();
    for p in packages {
        if !owners.insert(&p.owner) {
            return Err(format!("Duplicate package {}", p.owner));
        }
        let files = locale_files(&p.dir)?;
        if files.is_empty() {
            return Err(format!("No locales in {}", p.dir.display()));
        }
        languages.extend(files.keys().cloned());
        if (coverage.complete || coverage.all_bg3)
            && let Some(path) = files.get("en")
        {
            let master = read_source("en", path)?;
            let required = master
                .keys()
                .filter(|key| !key.starts_with("overrides."))
                .collect::<Vec<_>>();
            if coverage.all_bg3 && !required.is_empty() {
                let missing = BG3_LANGUAGES
                    .iter()
                    .filter_map(|(_, tag)| (!files.contains_key(*tag)).then_some(*tag))
                    .collect::<Vec<_>>();
                if !missing.is_empty() {
                    return Err(format!(
                        "{}: missing BG3 languages {}",
                        p.owner,
                        missing.join(", ")
                    ));
                }
            }
            for (tag, path) in &files {
                if tag == "en" || (!coverage.complete && bg3_language(tag).is_none()) {
                    continue;
                }
                let actual = read_source(tag, path)?;
                if let Some(missing) = required.iter().find(|key| actual.parameters(key).is_none())
                {
                    return Err(format!("{} {}: missing {missing}", p.owner, path.display()));
                }
            }
        }
    }
    Ok(languages)
}

fn inspect(packages: &[Package], tag: &str) -> Result<Catalog, String> {
    let catalog = Catalog::inspect(
        tag,
        packages.iter().map(|p| (p.owner.as_str(), p.dir.as_path())),
    )?;
    let errors = catalog.diagnostics();
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(catalog)
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let meta = checked(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(format!("Invalid or oversized input {}", path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err(format!("Input grew too large: {}", path.display()));
    }
    Ok(bytes)
}

fn create(path: &Path, data: &[u8]) -> Result<(), String> {
    fs::File::create_new(path)
        .and_then(|mut file| {
            file.write_all(data)?;
            file.sync_all()
        })
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn decode(ext: &str, bytes: &[u8]) -> Result<Vec<Entry>, String> {
    match ext {
        "loca" => loca::read(bytes),
        "xml" => xml::read(bytes),
        _ => Err("Expected .xml or .loca".into()),
    }
}

fn encode(ext: &str, entries: &[Entry]) -> Result<Vec<u8>, String> {
    let bytes = match ext {
        "loca" => loca::write(entries)?,
        "xml" => xml::write(entries)?,
        _ => return Err("Expected .xml or .loca".into()),
    };
    if decode(ext, &bytes)? != entries {
        return Err(format!("Failed to verify {ext} output"));
    }
    Ok(bytes)
}

fn export(
    packages: &[Package],
    format: Format,
    language: Option<String>,
    out: &Path,
    stem: &str,
    base: Option<&Path>,
) -> Result<(), String> {
    gatekit_game::project::component(stem).map_err(|e| e.to_string())?;
    if stem.is_empty()
        || stem.len() > 100
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(
            "Use an ASCII filename stem containing letters, digits, hyphens or underscores".into(),
        );
    }
    let present = languages(packages, Coverage::default())?;
    let tags = match language {
        Some(tag) => {
            if bg3_language(&tag).is_none() {
                return Err(format!("No equivalent BG3 language for {tag}"));
            }
            BTreeSet::from([tag])
        }
        None => present
            .into_iter()
            .filter(|t| bg3_language(t).is_some())
            .collect(),
    };
    let mut files = BTreeMap::new();
    let mut versions = std::collections::HashMap::new();
    if let Some(path) = base {
        search::reference(path, |row| {
            let (low, high) = versions
                .entry(row.handle)
                .or_insert((row.version, row.version));
            *low = (*low).min(row.version);
            *high = (*high).max(row.version);
        })?;
    }
    for tag in tags {
        let lang = bg3_language(&tag).ok_or("Unknown BG3 language")?;
        let catalog = inspect(packages, &tag)?;
        let mut groups: BTreeMap<Variant, Vec<Entry>> = BTreeMap::new();
        for record in catalog.exports_with_base(|handle| match versions.get(handle) {
            Some((low, high)) if low != high => Err(format!(
                "Conflicting reference versions for {handle} ({low}, {high}). Select a single reference file or declare the version in en.json."
            )),
            range => Ok(range.map(|(number, _)| *number)),
        })? {
            groups.entry(record.variant).or_default().push(record.entry);
        }
        let formats: &[&str] = match format {
            Format::Loca => &["loca"],
            Format::Xml => &["xml"],
            Format::Both => &["loca", "xml"],
        };
        for (variant, entries) in groups {
            for ext in formats {
                let relative = variant.relative_path(lang, stem, ext);
                files.insert(relative, encode(ext, &entries)?);
            }
        }
    }
    if files.is_empty() {
        return Err("No native messages to export".into());
    }
    fs::create_dir(out).map_err(|e| format!("{}: {e}", out.display()))?;
    for (relative, bytes) in &files {
        let path = out.join("Localization").join(relative);
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        create(&path, bytes)?;
        println!("{}", json!({"file":path,"bytes":bytes.len()}));
    }
    Ok(())
}

fn run(tool: Tool) -> Result<(), String> {
    match tool.command {
        Command::Bindings { package, output } => {
            let files = locale_files(&package.dir)?;
            let path = files.get("en").ok_or("Bindings require en.json")?;
            let master = read_source("en", path)?;
            let source = master.rust_bindings(&package.owner)?;
            for (tag, path) in &files {
                if tag != "en" {
                    read_source(tag, path)?
                        .validate_translation(&master)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                }
            }
            match output {
                Some(path) => create(&path, source.as_bytes()),
                None => std::io::stdout()
                    .lock()
                    .write_all(source.as_bytes())
                    .map_err(|e| e.to_string()),
            }
        }
        Command::Check { packages, coverage } => {
            for tag in languages(&packages, coverage)? {
                let catalog = inspect(&packages, &tag)?;
                println!(
                    "{}",
                    json!({"locale":tag,"exports":catalog.exports()?.len()})
                )
            }
            Ok(())
        }
        Command::Export {
            output,
            format,
            language,
            packages,
            stem,
            base,
        } => export(&packages, format, language, &output, &stem, base.as_deref()),
        Command::Handle {
            owner,
            key,
            locales,
        } => {
            if !gatekit_sdk::valid_package_id(&owner)
                || key.is_empty()
                || key.contains('/')
                || key.split('.').any(str::is_empty)
            {
                return Err("Expected a package ID and dotted key".into());
            }
            if let Some(dir) = locales {
                let catalog = Catalog::inspect("en", [(owner.as_str(), dir.as_path())])?;
                println!(
                    "{}",
                    catalog
                        .handle(&owner, &key)
                        .ok_or("Key has no export declaration")?
                )
            } else {
                println!("{}", stable_handle(&owner, &key))
            }
            Ok(())
        }
        Command::Convert { input, output } => {
            let entries = decode(&extension(&input), &read(&input, 128 << 20)?)?;
            create(&output, &encode(&extension(&output), &entries)?)?;
            println!("{}", json!({"entries":entries.len(),"file":output}));
            Ok(())
        }
        Command::Search(filters) => filters.run(),
    }
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run(Tool::parse()) {
        eprintln!("{error}");
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_distinguishes_partial_translations_from_missing_languages()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::current_exe()?.with_file_name(format!("languages-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let package = format!("test/catalog={}", dir.display());
        let check = |flags: &[&str]| {
            run(Tool::try_parse_from(
                ["gatekit-i18n", "check", &package]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
            .unwrap())
        };
        for (_, tag) in BG3_LANGUAGES {
            if tag != "zh-Hant" {
                fs::write(dir.join(format!("{tag}.json")), r#"{"title":"Hello"}"#)?;
            }
        }
        check(&["--complete"])?;
        let error = check(&["--all-bg3"]).unwrap_err();
        assert!(
            error.contains("test/catalog") && error.contains("zh-Hant"),
            "{error}"
        );
        fs::write(dir.join("zh-Hant.json"), "{}")?;
        check(&[])?;
        let error = check(&["--all-bg3"]).unwrap_err();
        assert!(
            error.contains("zh-Hant.json") && error.contains("title"),
            "{error}"
        );
        fs::write(dir.join("zh-Hant.json"), r#"{"title":""}"#)?;
        check(&["--all-bg3"])?;
        for (_, tag) in BG3_LANGUAGES {
            fs::remove_file(dir.join(format!("{tag}.json")))?;
        }
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn bindings_check_translations_before_creating_output() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir =
            std::env::current_exe()?.with_file_name(format!("translation-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let output = dir.join("messages.rs");
        let package = format!("test/catalog={}", dir.display());
        let generate = || {
            run(Tool::try_parse_from([
                "gatekit-i18n",
                "bindings",
                &package,
                "-o",
                output.to_str().unwrap(),
            ])
            .unwrap())
        };
        fs::write(dir.join("en.json"), r#"{"label":"{name}","title":"Ready"}"#)?;
        fs::write(
            dir.join("ru.json"),
            r#"{"variants":{"female":{"label":"{typo}"}}}"#,
        )?;
        let error = generate().unwrap_err();
        assert!(
            error.contains("ru.json") && error.contains("label (Female/Male)"),
            "{error}"
        );
        assert!(!output.try_exists()?);
        fs::write(
            dir.join("ru.json"),
            r#"{"label":"{name}","overrides":{"test/other":{"title":"Да"}}}"#,
        )?;
        generate()?;
        fs::remove_file(output)?;
        fs::remove_file(dir.join("ru.json"))?;
        fs::remove_file(dir.join("en.json"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn native_export_needs_an_unambiguous_version_only_for_referenced_handles()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::current_exe()?.with_file_name(format!("versions-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let packages = [Package {
            owner: "test/catalog".into(),
            dir: dir.clone(),
        }];
        let base = dir.join("base.loca");
        let out = dir.join("out");
        let entry = |name: &str, version| Entry {
            handle: name.into(),
            version,
            text: String::new(),
        };
        fs::write(
            &base,
            loca::write(&[
                entry("a", 7),
                entry("b", 3),
                entry("b", 3),
                entry("a", 2),
                entry("a", 7),
            ])?,
        )?;
        fs::write(dir.join("en.json"), r#"{"overrides":{"bg3":{"a":"A"}}}"#)?;
        let publish = || export(&packages, Format::Both, None, &out, "Test", Some(&base));
        let error = publish().unwrap_err();
        assert!(error.contains("for a (2, 7)"), "{error}");
        assert!(!out.try_exists()?);
        fs::write(
            dir.join("en.json"),
            r#"{"label":"A","exports":{"label":{"handle":"a","version":65535}},"overrides":{"bg3":{"b":"B"}}}"#,
        )?;
        publish()?;
        let language = out.join("Localization/English");
        for ext in ["loca", "xml"] {
            let file = language.join(format!("Test.{ext}"));
            let bytes = fs::read(&file)?;
            let entries = decode(ext, &bytes)?;
            assert_eq!((entries[0].version, entries[1].version), (65535, 3));
            fs::remove_file(file)?;
        }
        fs::remove_dir(language)?;
        fs::remove_dir(out.join("Localization"))?;
        fs::remove_dir(out)?;
        fs::remove_file(base)?;
        fs::remove_file(dir.join("en.json"))?;
        fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn bindings_use_the_sdk_catalog_and_never_overwrite_an_existing_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../sdk/examples/resources/package/Locales");
        let owner = format!("gatekit/arcana={}", dir.display());
        let file =
            std::env::current_exe()?.with_file_name(format!("arcana-{}.rs", std::process::id()));
        let generate = || {
            let args = [
                "gatekit-i18n",
                "bindings",
                &owner,
                "--output",
                file.to_str().unwrap(),
            ];
            run(Tool::try_parse_from(args).unwrap())
        };
        generate()?;
        let generated = fs::read_to_string(&file)?;
        assert!(generated.contains("fn text_spells_learned"));
        assert!(generated.contains("gatekit/arcana/spells.learned"));
        assert!(!generated.contains("Arcane spells"));
        assert!(generate().is_err());
        assert_eq!(generated, fs::read_to_string(&file)?);
        fs::remove_file(file)?;
        Ok(())
    }
}
