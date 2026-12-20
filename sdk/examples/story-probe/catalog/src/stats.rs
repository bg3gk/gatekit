//! Resolve explicit and inherited fields of the stock rows used in the kit.
use super::{Archive, BANKS, Path, digest, io};
use std::collections::BTreeMap;

pub type Fields = BTreeMap<String, String>;

#[test]
fn inheritance_rejects_cycles_missing_rows_and_ambiguous_bindings() {
    let mut db = Stats::default();
    let base = "new entry \"base\"\ntype \"Object\"\ndata \"Weight\" \"0.1\"";
    db.index("A", base);
    db.index("B", base);
    db.index(
        "C",
        "new entry \"scroll\"\nusing \"base\"\ndata \"Weight\" \"0.02\"",
    );
    let (row, chain) = db.resolve("scroll").unwrap();
    assert_eq!(chain, ["scroll", "base"]);
    assert_eq!(row["Weight"], "0.02");
    assert_eq!(row["type"], "Object");
    db.index(
        "D",
        "new entry \"base\"\ntype \"Weapon\"\ndata \"Weight\" \"0.1\"",
    );
    assert!(db.resolve("scroll").is_err());
    db.index("E", "new entry \"x\"\nusing \"y\"");
    assert!(db.resolve("x").is_err());
    db.index("F", "new entry \"y\"\nusing \"x\"");
    assert!(db.resolve("x").is_err());
}
#[derive(Default)]
pub struct Stats {
    rows: BTreeMap<String, Vec<Fields>>,
    pub hashes: Fields,
}

fn supported(path: &str) -> bool {
    path.rsplit_once('/').is_some_and(|(_, f)| {
        matches!(f, "Object.txt" | "Armor.txt" | "Weapon.txt")
            || (f.starts_with("Spell_") && f.ends_with(".txt"))
    })
}

impl Stats {
    pub fn open(data: &Path) -> io::Result<Self> {
        let mut remaining = 64 << 20;
        let mut db = Self::default();
        for &(pak, module, _) in BANKS {
            let mut archive = Archive::open(&data.join(format!("{pak}.pak")))?;
            let prefix = format!("Public/{module}/Stats/Generated/Data/");
            let files: Vec<_> = archive
                .names()
                .filter(|p| p.starts_with(&prefix) && supported(p))
                .map(str::to_owned)
                .collect();
            for path in files {
                let bytes = archive.read_bounded(&path, remaining.min(16 << 20))?;
                remaining -= bytes.len();
                db.index(
                    &path,
                    std::str::from_utf8(&bytes).map_err(io::Error::other)?,
                );
                db.hashes.insert(path, digest(&bytes));
            }
        }
        Ok(db)
    }
    fn index(&mut self, path: &str, text: &str) {
        let mut active = None;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            let mut quoted = line.split('"').skip(1).step_by(2);
            let Some(first) = quoted.next() else { continue };
            if line.starts_with("new ") {
                active = None;
                if line.starts_with("new entry ") {
                    let rows = self.rows.entry(first.to_owned()).or_default();
                    rows.push(BTreeMap::from([("source".into(), path.to_owned())]));
                    active = Some(first.to_owned());
                }
                continue;
            }
            let Some(name) = active.as_ref() else {
                continue;
            };
            let fields = self.rows.get_mut(name).unwrap().last_mut().unwrap();
            if line.starts_with("data ") {
                if let Some(value) = quoted.next()
                    && matches!(
                        first,
                        "Weapon Properties"
                            | "Weapon Group"
                            | "RootTemplate"
                            | "Weight"
                            | "Slot"
                            | "ItemUseType"
                            | "SpellSchool"
                            | "Level"
                            | "Armor Type"
                            | "Weapon Type"
                            | "Properties"
                            | "Proficiency Group"
                            | "InventoryTab"
                            | "ContainerType"
                            | "ItemGroup"
                    )
                {
                    fields.insert(first.to_owned(), value.to_owned());
                }
            } else if let Some((key, _)) = line.split_once(' ')
                && matches!(key, "using" | "type")
            {
                fields.insert(key.to_owned(), first.to_owned());
            }
        }
    }
    pub fn resolve(&self, name: &str) -> io::Result<(Fields, Vec<String>)> {
        let mut current = name;
        let mut fields = Fields::new();
        let mut chain = vec![];
        loop {
            if chain.len() >= 32 || chain.iter().any(|n| n == current) {
                return Err(io::Error::other(format!(
                    "Cyclic or too deep stats at {current}"
                )));
            }
            let Some([row, duplicates @ ..]) = self.rows.get(current).map(Vec::as_slice) else {
                return Err(io::Error::other(format!("Missing stats {current}")));
            };
            // Shared and GustavDev both define _BaseItem. Only accept duplicate
            // definitions if all fields consumed by this audit agree.
            if duplicates.iter().any(|d| {
                d.len() != row.len()
                    || d.iter()
                        .any(|(k, v)| k != "source" && row.get(k) != Some(v))
            }) {
                return Err(io::Error::other(format!("Ambiguous stats {current}")));
            }
            chain.push(current.to_owned());
            for (k, v) in row {
                if k != "using" {
                    fields.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            let Some(parent) = row.get("using") else {
                break;
            };
            current = parent;
        }
        Ok((fields, chain))
    }
}
