use super::*;
use gatekit_game::content::Archive;
use std::collections::HashMap;

#[derive(clap::Args)]
pub(super) struct Filters {
    #[arg(required = true, value_name = "LOCA|XML|PAK")]
    files: Vec<PathBuf>,
    /// Optional English reference, e.g. English.pak.
    #[arg(long)]
    base: Option<PathBuf>,
    /// One or more Stats text files or PAKs with Stats/Generated/Data members.
    #[arg(long)]
    stats: Vec<PathBuf>,
    #[arg(long)]
    handle: Option<String>,
    #[arg(long)]
    text: Option<String>,
    #[arg(long, requires = "base")]
    english: Option<String>,
    #[arg(long, requires = "stats")]
    object: Option<String>,
    #[arg(long, requires = "stats")]
    kind: Option<String>,
    #[arg(long)]
    source: Option<String>,
    /// Require whole-field matches rather than substrings.
    #[arg(long)]
    exact: bool,
    #[arg(long,default_value_t=50,value_parser=clap::value_parser!(u32).range(1..=10000))]
    limit: u32,
}

#[derive(serde::Serialize)]
struct Reference {
    object: String,
    kind: String,
    field: String,
    source: String,
}

fn references(source: &str, text: &str, mut accept: impl FnMut(&str, Reference)) {
    let mut object = "";
    let mut kind = "";
    for line in text.lines() {
        let line = line.trim();
        if let Some(s) = line.strip_prefix("new entry ") {
            object = s.trim().trim_matches('"');
            kind = "";
        } else if let Some(s) = line.strip_prefix("type ") {
            kind = s.trim().trim_matches('"');
        } else if let Some(data) = line.strip_prefix("data ")
            && !object.is_empty()
        {
            let mut parts = data.split('"');
            let Some(field) = parts.nth(1) else { continue };
            let Some(value) = parts.nth(1) else { continue };
            let handle = value.split(';').next().unwrap_or_default();
            if !(handle.starts_with('h') && handle.len() == 37
                || matches!(
                    field,
                    "DisplayName" | "Description" | "ExtraDescription" | "TooltipDescription"
                ))
                || handle.is_empty()
            {
                continue;
            }
            accept(
                handle,
                Reference {
                    object: object.into(),
                    kind: kind.into(),
                    field: field.into(),
                    source: source.into(),
                },
            );
        }
    }
}

fn visit(
    path: &Path,
    stats: bool,
    mut visit: impl FnMut(&str, &str, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    const LIMIT: usize = 128 << 20;
    let ext = extension(path);
    if ext != "pak" {
        if stats && ext != "txt" {
            return Err("Expected a Stats .txt or .pak".into());
        }
        return visit(&path.display().to_string(), &ext, &read(path, LIMIT)?);
    }
    let mut archive = Archive::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let members = archive
        .names()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            if stats {
                lower.contains("stats/generated/data/") && lower.ends_with(".txt")
            } else {
                lower.contains("localization/")
                    && (lower.ends_with(".loca") || lower.ends_with(".xml"))
            }
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if members.is_empty() {
        return Err(format!("No matching resources in {}", path.display()));
    }
    for member in members {
        let source = format!("{}!{member}", path.display());
        let data = archive
            .read_bounded(&member, LIMIT)
            .map_err(|e| format!("{source}: {e}"))?;
        visit(&source, &extension(Path::new(&member)), &data)
            .map_err(|e| format!("{source}: {e}"))?;
    }
    Ok(())
}

pub(super) fn reference(path: &Path, mut accept: impl FnMut(Entry)) -> Result<(), String> {
    visit(path, false, |source, ext, data| {
        let source = source.to_ascii_lowercase().replace('\\', "/");
        if !source.contains("/gender/") && !source.contains("_to_f.") && !source.contains("_to_x.")
        {
            for entry in decode(ext, data)? {
                accept(entry)
            }
        }
        Ok(())
    })
}

impl Filters {
    fn matches(&self, field: &str, filter: &Option<String>) -> bool {
        filter.as_ref().is_none_or(|needle| {
            if self.exact {
                field.to_lowercase() == needle.to_lowercase()
            } else {
                field.to_lowercase().contains(&needle.to_lowercase())
            }
        })
    }

    pub(super) fn run(&self) -> Result<(), String> {
        let mut english = HashMap::new();
        if let Some(base) = &self.base {
            reference(base, |entry| {
                if self.matches(&entry.text, &self.english) {
                    english.insert(entry.handle, entry.text);
                }
            })?
        }
        let mut objects: HashMap<String, Vec<Reference>> = HashMap::new();
        for path in &self.stats {
            visit(path, true, |source, _, data| {
                references(
                    source,
                    std::str::from_utf8(data).map_err(|e| e.to_string())?,
                    |handle, reference| {
                        if self.matches(&reference.object, &self.object)
                            && self.matches(&reference.kind, &self.kind)
                        {
                            objects
                                .entry(handle.to_owned())
                                .or_default()
                                .push(reference)
                        }
                    },
                );
                Ok(())
            })?
        }
        let mut count = 0;
        for path in &self.files {
            visit(path, false, |source, ext, data| {
                if count == self.limit {
                    return Ok(());
                }
                let source_matched = self.matches(source, &self.source);
                for entry in decode(ext, data)? {
                    if !self.matches(&entry.handle, &self.handle)
                        || !self.matches(&entry.text, &self.text)
                    {
                        continue;
                    }
                    let base = english.get(&entry.handle);
                    if self.english.is_some() && base.is_none() {
                        continue;
                    }
                    let related = objects
                        .get(&entry.handle)
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    if (self.object.is_some() || self.kind.is_some()) && related.is_empty() {
                        continue;
                    }
                    if !source_matched
                        && !related
                            .iter()
                            .any(|r| self.matches(&r.source, &self.source))
                    {
                        continue;
                    }
                    println!(
                        "{}",
                        json!({"handle":entry.handle,"version":entry.version,"text":entry.text,"source":source,"english":base,"references":related})
                    );
                    count += 1;
                    if count == self.limit {
                        break;
                    }
                }
                Ok(())
            })?;
            if count == self.limit {
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_ambiguous_labels() {
        let stats = r#"new entry "Spell_Hide"
type "SpellData"
data "DisplayName" "hOne;1"
data "Level" "1"
new entry "Armor_Hide"
type "Armor"
data "DisplayName" "hTwo;7""#;
        let mut index = HashMap::new();
        references("test.txt", stats, |h, r| {
            index.insert(h.to_owned(), r);
        });
        assert_eq!(index.len(), 2);
        assert_eq!(index["hOne"].object, "Spell_Hide");
        assert_eq!(index["hTwo"].kind, "Armor");
    }
}
