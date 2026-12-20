//! Native PAK contributions. The archive may contain many modules, including
//! disabled ones. A shared file must never inherit an arbitrary module's rank.
use super::{Archive, archive, fail, modules};
use gatekit_i18n::{Entry, Gender, Variant, locale_for_game};
use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::Path,
};

const MAX_BYTES: usize = 64 << 20;
const MAX_ROWS: usize = 262_144;
const MAX_MEMBERS: usize = 256;

/// Keep loose translations on the same archive-relative path convention as
/// PAK members. The caller has already validated the private destination.
pub(super) fn loose_path(target: &str) -> Option<&str> {
    let path = target.strip_prefix("Data/")?;
    let mut parts = path.split('/');
    let root = parts.next()?;
    let section = if root.eq_ignore_ascii_case("Mods") {
        parts.next()?;
        parts.next()?
    } else {
        root
    };
    let (_, ext) = path.rsplit_once('.')?;
    (section.eq_ignore_ascii_case("Localization")
        && (ext.eq_ignore_ascii_case("xml") || ext.eq_ignore_ascii_case("loca")))
    .then_some(path)
}

pub(super) fn loose_bytes(path: &Path, expected: &str) -> io::Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let mut file = crate::profile_shot::pin(path, false)?;
    if file.metadata()?.len() > MAX_BYTES as u64 {
        return Err(fail("Loose localization exceeds 64 MiB"));
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    if format!("{:x}", Sha256::digest(&data)) != expected {
        return Err(fail("Loose localization changed since import"));
    }
    Ok(data)
}

pub(super) fn loose_entries(
    path: &Path,
    digest: &str,
    name: &str,
    info: Member<'_>,
    source: &str,
    interest: Option<&BTreeSet<String>>,
) -> io::Result<Vec<Native>> {
    let bytes = loose_bytes(path, digest)?;
    let rows =
        gatekit_i18n::native_entries(&bytes, info.binary, MAX_ROWS).map_err(io::Error::other)?;
    Ok(rows
        .iter()
        .filter(|row| interest.is_none_or(|keys| keys.contains(&row.handle)))
        .map(|entry| Native {
            entry: entry.clone(),
            source: source.to_owned(),
            path: name.into(),
            variant: info.variant,
        })
        .collect())
}

#[derive(Debug)]
pub(crate) struct Native {
    pub entry: Entry,
    pub variant: Variant,
    pub source: String,
    pub path: String,
}

pub(super) struct Member<'a> {
    pub folder: Option<&'a str>,
    pub variant: Variant,
    pub binary: bool,
}

pub(super) fn member<'a>(path: &'a str, language: &str) -> io::Result<Option<Member<'a>>> {
    let mut parts = path.split('/');
    let Some(root) = parts.next() else {
        return Ok(None);
    };
    let (folder, section) = if root.eq_ignore_ascii_case("Mods") {
        (parts.next(), parts.next().unwrap_or_default())
    } else {
        (None, root)
    };
    if !section.eq_ignore_ascii_case("Localization")
        || !parts
            .next()
            .is_some_and(|lang| lang.eq_ignore_ascii_case(language))
    {
        return Ok(None);
    }
    let mut speaker = Gender::Male;
    let mut file = parts.next().unwrap_or_default();
    if file.eq_ignore_ascii_case("Gender") {
        speaker = match parts.next() {
            Some(v) if v.eq_ignore_ascii_case("Female") => Gender::Female,
            Some(v) if v.eq_ignore_ascii_case("Neutral") => Gender::Neutral,
            Some(v) if v.eq_ignore_ascii_case("Male") => Gender::Male,
            _ => return Err(fail(&format!("Unknown grammatical variant in {path}"))),
        };
        file = parts.next().unwrap_or_default();
    }
    if parts.next().is_some() {
        return Ok(None);
    }
    let Some((stem, ext)) = file.rsplit_once('.') else {
        return Ok(None);
    };
    let binary = ext.eq_ignore_ascii_case("loca");
    if !binary && !ext.eq_ignore_ascii_case("xml") {
        return Ok(None);
    }
    let lower = stem.to_ascii_lowercase();
    let listener = if lower.ends_with("_to_f") {
        Gender::Female
    } else if lower.ends_with("_to_x") {
        Gender::Neutral
    } else {
        Gender::Male
    };
    Ok(Some(Member {
        folder,
        variant: Variant { speaker, listener },
        binary,
    }))
}

fn owner<'a>(
    name: &str,
    folder: Option<&str>,
    folders: &[(&str, &'a str)],
    module_count: usize,
) -> io::Result<Option<&'a str>> {
    if folders.is_empty() {
        return Ok(Some(""));
    }
    if let Some(folder) = folder {
        let mut matches = folders
            .iter()
            .filter(|(f, _)| f.eq_ignore_ascii_case(folder));
        let first = matches.next().map(|pair| pair.1);
        if matches.next().is_none() {
            return Ok(first);
        }
    } else if module_count <= 1 && folders.len() == 1 {
        return Ok(Some(folders[0].1));
    }
    Err(fail(&format!(
        "Ambiguous module for native localization {name}"
    )))
}

pub(crate) fn scan(
    path: &Path,
    folders: &[(&str, &str)],
    language: &str,
    interest: Option<&BTreeSet<String>>,
) -> io::Result<Vec<Native>> {
    inspect(path, folders, language, interest, |_, _| {})
}

// Physical Mods/<folder> and ModuleInfo.Folder can differ. Match the active
// UUID in this PAK rather than borrowing the rank of another PAK in the import.
pub(super) fn owners(archive: &mut Archive) -> io::Result<Vec<(String, modules::Module)>> {
    let paths = archive
        .names()
        .filter_map(|name| {
            let mut parts = name.split('/');
            let (root, folder, file) = (parts.next()?, parts.next()?, parts.next()?);
            (root.eq_ignore_ascii_case("Mods")
                && file.eq_ignore_ascii_case("meta.lsx")
                && parts.next().is_none())
            .then(|| (folder.to_owned(), name.to_owned()))
        })
        .take(MAX_MEMBERS + 1)
        .collect::<Vec<_>>();
    if paths.len() > MAX_MEMBERS {
        return Err(fail("Excessive module count in PAK"));
    }
    let mut budget = archive::MAX;
    let mut result = Vec::new();
    for (folder, path) in paths {
        let bytes = archive.read_bounded(&path, budget)?;
        budget -= bytes.len();
        let info = modules::parse(std::str::from_utf8(&bytes).map_err(io::Error::other)?)?;
        result.push((folder, info));
    }
    Ok(result)
}

pub(crate) fn inspect(
    path: &Path,
    folders: &[(&str, &str)],
    language: &str,
    interest: Option<&BTreeSet<String>>,
    mut visit: impl FnMut(&str, Option<&str>),
) -> io::Result<Vec<Native>> {
    if locale_for_game(language).is_none() {
        return Err(fail("Unknown BG3 language"));
    }
    if interest.is_some_and(BTreeSet::is_empty) {
        return Ok(Vec::new());
    }
    let mut archive = Archive::open(path)?;
    let modules = if folders.is_empty() {
        Vec::new()
    } else {
        owners(&mut archive)?
    };
    let enabled = folders
        .iter()
        .copied()
        .filter(|(_, id)| {
            let uuid = id.strip_prefix("bg3:").unwrap_or(id);
            modules.is_empty()
                || modules
                    .iter()
                    .any(|(_, m)| m.uuid.eq_ignore_ascii_case(uuid))
        })
        .collect::<Vec<_>>();
    if !folders.is_empty() && enabled.is_empty() {
        return Ok(Vec::new());
    }
    let sole = if modules.len() == 1 && enabled.len() == 1 {
        Some(enabled[0].0)
    } else {
        None
    };
    let mut names = Vec::new();
    for name in archive.names() {
        let mut parts = name.split('/');
        let root = parts.next().unwrap_or_default();
        let mut folder = None;
        if root.eq_ignore_ascii_case("Mods") || root.eq_ignore_ascii_case("Public") {
            folder = parts.next();
        }
        let folder = folder.map(|f| declared_folder(f, &modules));
        visit(name, folder.or(sole));
        if member(name, language)?.is_some() {
            if names.len() == MAX_MEMBERS {
                return Err(fail("Too many native localization files in PAK"));
            }
            names.push(name.to_owned());
        }
    }
    let mut budget = MAX_BYTES;
    let mut rows = MAX_ROWS;
    let mut found = Vec::new();
    for name in names {
        let Some(info) = member(&name, language)? else {
            continue;
        };
        let folder = info.folder.map(|f| declared_folder(f, &modules));
        let source = owner(&name, folder, &enabled, modules.len());
        if matches!(source, Ok(None)) {
            continue;
        }
        let data = archive.read_bounded(&name, budget)?;
        budget -= data.len();
        let entries = gatekit_i18n::native_entries(&data, info.binary, rows)
            .map_err(|e| fail(&format!("{}!{name}: {e}", path.display())))?;
        rows -= entries.len();
        if interest.is_some_and(|handles| !entries.iter().any(|row| handles.contains(&row.handle)))
        {
            continue;
        }
        let Some(source) = source? else { continue };
        for entry in entries.iter() {
            if interest.is_none_or(|set| set.contains(&entry.handle)) {
                found.push(Native {
                    entry: entry.clone(),
                    variant: info.variant,
                    source: source.into(),
                    path: name.clone(),
                })
            }
        }
    }
    Ok(found)
}

fn declared_folder<'a>(folder: &'a str, modules: &'a [(String, modules::Module)]) -> &'a str {
    modules
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(folder))
        .map(|(_, m)| m.folder.as_str())
        .unwrap_or(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::tests::pack;
    use gatekit_i18n::{loca, xml};
    use std::{fs, io::Write};

    #[test]
    fn member_scopes_and_grammar() -> io::Result<()> {
        let path = "Mods/First/Localization/RUSSIAN/Gender/Neutral/Dialogue_to_F.XML";
        let info = member(path, "Russian")?.unwrap();
        assert_eq!(
            info.variant,
            Variant {
                speaker: Gender::Neutral,
                listener: Gender::Female
            }
        );
        assert!(!info.binary);
        let enabled = [("first", "bg3:first"), ("second", "bg3:second")];
        assert_eq!(owner(path, info.folder, &enabled, 2)?, Some("bg3:first"));
        assert_eq!(owner(path, info.folder, &enabled[1..], 2)?, None);
        assert!(owner(path, None, &enabled[1..], 2).is_err());
        assert_eq!(owner(path, None, &[], 0)?, Some(""));
        assert!(member(path, "German")?.is_none());
        assert!(member("Backup/Localization/Russian/a.loca", "Russian")?.is_none());
        assert!(member("Localization/Russian/Gender/Unknown/a.xml", "Russian").is_err());
        Ok(())
    }

    #[test]
    fn archive_filters_disabled_modules_other_languages_and_unrelated_rows() -> io::Result<()> {
        let dir = crate::content::ensure_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"),
        )?;
        let path = dir.join(format!("locales-{}.pak", crate::profile::unique()?));
        let entries = [
            Entry {
                handle: "one".into(),
                version: 1,
                text: "First".into(),
            },
            Entry {
                handle: "two".into(),
                version: 2,
                text: "Second".into(),
            },
        ];
        let binary = loca::write(&entries).map_err(io::Error::other)?;
        let markup = xml::write(&entries).map_err(io::Error::other)?;
        let bytes = pack(&[
            ("Mods/A/Localization/English/English.loca", &binary),
            (
                "Mods/A/Localization/English/Gender/Female/Test_to_X.xml",
                &markup,
            ),
            ("Mods/B/Localization/English/B.loca", b"broken"),
            ("Mods/A/Localization/Russian/Russian.xml", b"broken"),
        ]);
        fs::File::create_new(&path)?.write_all(&bytes)?;
        let result = scan(
            &path,
            &[("A", "bg3:a")],
            "English",
            Some(&BTreeSet::from(["two".into()])),
        );
        let error = scan(&path, &[("B", "bg3:b")], "English", None);
        crate::validate_writable_file(&path)?;
        fs::remove_file(&path)?;
        let rows = result?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].source, "bg3:a");
        assert!(rows[1].path.ends_with("_to_X.xml"));
        assert_eq!(rows[1].variant.listener, Gender::Neutral);
        assert!(rows.iter().all(|r| r.entry == entries[1]));
        assert!(error.is_err());
        Ok(())
    }

    #[test]
    fn shared_root_belongs_to_its_own_archive() -> io::Result<()> {
        let dir = crate::content::ensure_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp"),
        )?;
        let path = dir.join(format!("root-locales-{}.pak", crate::profile::unique()?));
        let entry = Entry {
            handle: "root".into(),
            version: 4,
            text: "Example".into(),
        };
        let binary = loca::write(&[entry]).map_err(io::Error::other)?;
        let bytes = pack(&[
            (
                "Mods/A/meta.lsx",
                include_bytes!("../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx"),
            ),
            ("Localization/English/root.loca", &binary),
            ("Mods/A/Localization/English/local.loca", &binary),
        ]);
        fs::File::create_new(&path)?.write_all(&bytes)?;
        let source = "bg3:49f3fa90-6f58-4091-9a1b-80df6ecbad01";
        let other = ("A", "bg3:49f3fa90-6f58-4091-9a1b-80df6ecbad02");
        let all = scan(&path, &[other, ("GateKitModDev", source)], "English", None);
        let disabled = scan(&path, &[other], "English", None);
        crate::validate_writable_file(&path)?;
        fs::remove_file(&path)?;
        let entries = all?;
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|row| row.source == source));
        assert!(disabled?.is_empty());
        Ok(())
    }

    #[test]
    #[ignore = "Provide one or more native mod archives in GATEKIT_NATIVE_PAK"]
    fn native_packages() -> io::Result<()> {
        for path in std::env::split_paths(&std::env::var_os("GATEKIT_NATIVE_PAK").unwrap()) {
            let mut issues = Vec::new();
            let modules = crate::content::modules::inspect(&path, &mut issues)?;
            let folders = modules
                .iter()
                .map(|m| (m.folder.as_str(), m.uuid.as_str()))
                .collect::<Vec<_>>();
            let entries = scan(&path, &folders, "English", None)?;
            eprintln!(
                "{}: {folders:?}, {} entries, first member {:?}, {issues:?}",
                path.display(),
                entries.len(),
                entries.first().map(|e| &e.path)
            );
            assert!(!entries.is_empty());
        }
        Ok(())
    }
}
