//! Provenance checks shared by the module and status readers.
use super::Result;
use gatekit_game::{profile, profiles};
use gatekit_live_provider::review::Reviews;
use roxmltree::{Document, Node};
use std::{collections::BTreeSet, fmt::Write as _};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

/// The decoder uses a temporary subdirectory in GateKit. Take a shared
/// lease on the existing workspace and rendered view without provisioning
/// a directory, restoring a transaction or taking over an active game.
pub(super) struct ReviewProfile {
    pub view: PathBuf,
    _workspace: File,
    _view: Option<File>,
}

impl ReviewProfile {
    pub fn open(requested: &Path) -> Result<Self> {
        fn lease(root: &Path) -> Result<File> {
            let file = profile::lease_file(&root.join("session.lock"), false, false)?;
            file.try_lock_shared()?;
            Ok(file)
        }
        let root = profile::resolve(requested)?;
        let workspace = lease(&root)?;
        let (view, lock) = if root.join("AC").try_exists()? {
            let view = profiles::view(&root)?;
            let lock = lease(&view)?;
            (view, Some(lock))
        } else {
            (root, None)
        };
        Ok(Self {
            view,
            _workspace: workspace,
            _view: lock,
        })
    }
}

const HEADER: &str = "UUID\tVersion64\tFolder\tName\n";

pub(super) fn one<'a, 'i>(node: Node<'a, 'i>, tag: &str, id: Option<&str>) -> Result<Node<'a, 'i>> {
    let mut children = node
        .children()
        .filter(|n| n.has_tag_name(tag) && id.is_none_or(|v| n.attribute("id") == Some(v)));
    let result = children
        .next()
        .ok_or_else(|| format!("Missing {tag} {id:?}"))?;
    if children.next().is_some() {
        return Err(format!("Ambiguous {tag} {id:?}").into());
    }
    Ok(result)
}

pub(super) fn table(xml: &str) -> Result<String> {
    let doc = Document::parse(xml)?;
    let region = one(doc.root_element(), "region", Some("MetaData"))?;
    let mut node = one(region, "node", Some("MetaData"))?;
    for id in ["MetaData", "ModuleSettings", "Mods"] {
        node = one(one(node, "children", None)?, "node", Some(id))?;
    }
    let mut seen = BTreeSet::new();
    let mut result = String::new();
    for module in one(node, "children", None)?
        .children()
        .filter(|n| n.is_element())
    {
        if !module.has_tag_name("node") || module.attribute("id") != Some("ModuleShortDesc") {
            return Err("Unknown module table member".into());
        }
        let value = |id, expected_type| -> Result<&str> {
            let attribute = one(module, "attribute", Some(id))?;
            if attribute.attribute("type") != Some(expected_type) {
                return Err(format!("Unexpected type for module attribute {id}").into());
            }
            attribute
                .attribute("value")
                .ok_or_else(|| "Missing module attribute value".into())
        };
        let uuid = value("UUID", "guid")?.to_ascii_lowercase();
        if uuid.len() != 36
            || !uuid.bytes().enumerate().all(|(i, b)| {
                if [8, 13, 18, 23].contains(&i) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
            || !seen.insert(uuid.clone())
        {
            return Err("Invalid or duplicate module UUID".into());
        }
        let version = value("Version64", "int64")?.parse::<i64>()?;
        let folder = receipt_field(value("Folder", "LSString")?);
        let name = receipt_field(value("Name", "LSString")?);
        writeln!(result, "{uuid}\t{version}\t{folder}\t{name}")?;
    }
    Ok(result)
}

// Keep the displayed module table unambiguous even when a package author
// embeds a tab or line break in its display name. Retain Unicode spelling.
fn receipt_field(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch == '\\' || ch.is_control() {
            result.extend(ch.escape_default());
        } else {
            result.push(ch);
        }
    }
    result
}

pub(super) struct SaveModules<'a> {
    pub renderer: &'a str,
    pub build: &'a str,
    pub archive: &'a str,
    pub lsf: &'a str,
    pub lsx: &'a str,
    pub rows: &'a str,
}

impl SaveModules<'_> {
    pub fn key(&self) -> String {
        format!(
            "save-modules-v1-{}-{}-{}",
            self.renderer, self.build, self.archive
        )
    }

    /// A withdrawal invalidates every earlier sample on the same binding.
    /// A newer verified sample does not erase an earlier checkpoint.
    pub fn verify(&self, db: &Reviews) -> Result<()> {
        let body = db
            .verified_save_modules(self.renderer, self.build, self.archive)?
            .ok_or("Missing or withdrawn module observation for this image and archive")?;
        let (fields, rows) = body
            .split_once(HEADER)
            .ok_or("Missing recorded module list")?;
        if rows != self.rows {
            return Err("Recorded module list differs from fresh decode".into());
        }
        for (label, value) in [
            ("Meta LSF SHA-256 ", self.lsf),
            ("Meta LSX SHA-256 ", self.lsx),
        ] {
            let mut values = fields.lines().filter_map(|line| line.strip_prefix(label));
            if values.next() != Some(value) || values.next().is_some() {
                return Err(
                    format!("Missing or inconsistent {} in module receipt", label.trim()).into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_candlekeep::{
        Image, Store,
        research::{Fact, Finding, Observation, Operation, Origin, Receipt, Status, Target},
    };
    use gatekit_live_provider::review::MODULES;

    #[test]
    fn private_review_never_creates_a_lease_or_takes_over_an_active_game() -> Result<()> {
        let root = std::env::current_exe()?.with_file_name(format!(
            "save-lease-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let root = root.canonicalize()?;
        let lock = root.join("session.lock");
        assert!(ReviewProfile::open(&root).is_err());
        assert!(!lock.try_exists()?);
        let owner = File::create_new(&lock)?;
        owner.try_lock()?;
        assert!(ReviewProfile::open(&root).is_err());
        drop(owner);
        let held = ReviewProfile::open(&root)?;
        assert_eq!(held.view, root);
        let contender = profile::lease_file(&lock, true, false)?;
        assert!(contender.try_lock().is_err());
        drop(held);
        contender.try_lock()?;
        drop(contender);
        std::fs::remove_file(lock)?;
        std::fs::remove_dir(root)?;
        Ok(())
    }

    #[test]
    fn modules_preserve_signed_versions_and_reject_repeated_identifiers() -> Result<()> {
        let uuid = "8b264254-c193-47d5-ae34-c92cb18817e1";
        let row = format!(
            r#"<node id="ModuleShortDesc"><attribute id="UUID" type="guid" value="{uuid}"/><attribute id="Version64" type="int64" value="9223372036854775807"/><attribute id="Folder" type="LSString" value="Test"/><attribute id="Name" type="LSString" value="Ω"/></node>"#
        );
        let xml = |rows: &str| {
            format!(
                r#"<save><region id="MetaData"><node id="MetaData"><children><node id="MetaData"><children><node id="ModuleSettings"><children><node id="Mods"><children>{rows}</children></node></children></node></children></node></children></node></region></save>"#
            )
        };
        assert_eq!(
            table(&xml(&row))?,
            format!("{uuid}\t9223372036854775807\tTest\tΩ\n")
        );
        assert!(table(&xml(&row.repeat(2))).is_err());
        assert!(
            table(&xml(
                &row.replace("9223372036854775807", "9223372036854775808")
            ))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn display_names_cannot_insert_a_second_receipt_row() {
        assert_eq!(receipt_field("Ω\nrow\t\\x"), "Ω\\nrow\\t\\\\x");
    }

    #[test]
    fn save_modules_require_fresh_digests_and_a_current_read() -> Result<()> {
        let build = "8".repeat(64);
        let archive = "9".repeat(64);
        let lsf = "a".repeat(64);
        let lsx = "b".repeat(64);
        let sample = SaveModules {
            renderer: "dx11",
            build: &build,
            archive: &archive,
            lsf: &lsf,
            lsx: &lsx,
            rows: "fixture\t9223372036854775807\tExample\tΩ\n",
        };
        let key = sample.key();
        let receipt = format!(
            "Trace {key}\nLSV SHA-256 {archive}\nImage SHA-256 {build}\nMeta LSF SHA-256 {lsf}\nMeta LSX SHA-256 {lsx}\n{HEADER}{}",
            sample.rows
        );
        let root = std::env::current_exe()?
            .with_file_name(format!("save-module-review-{}", std::process::id()));
        std::fs::create_dir(&root)?;
        let folder = root.join("GateKit");
        std::fs::create_dir(&folder)?;
        let path = folder.join("research.sqlite");
        let mut writer = Store::open(&path).unwrap();
        writer
            .put_image(&Image {
                sha256: build.clone(),
                name: "sample.exe".into(),
                product: "test".into(),
                variant: sample.renderer.into(),
                build: "fixture".into(),
                image_size: 1024,
            })
            .unwrap();
        let finding = |fact| Finding {
            subject: MODULES.into(),
            author: "fixture".into(),
            provenance: None,
            fact,
        };
        let review = |status, expected| {
            finding(Fact::Review {
                observation: key.clone(),
                operation: Operation::Read,
                status,
                expected,
                reason: "checked archive".into(),
                source_revision: None,
            })
        };
        let entries = writer
            .record_findings(&[
                finding(Fact::Subject {
                    name: "Save modules".into(),
                    kind: "field".into(),
                    scope: "test".into(),
                    symbols: vec![],
                }),
                finding(Fact::Observation(Box::new(Observation {
                    key: key.clone(),
                    origin: Origin::Observation,
                    source: "fixture".into(),
                    source_sha256: archive.clone(),
                    source_key: "meta.lsf/MetaData/MetaData/ModuleSettings/Mods/ModuleShortDesc"
                        .into(),
                    method: "decoder".into(),
                    scope: "fixture".into(),
                    summary: sample.rows.into(),
                    target: Some(Target {
                        renderer: sample.renderer.into(),
                        executable: build.clone(),
                        module: build.clone(),
                        package: false,
                    }),
                    trace: Some(key.clone()),
                    receipt: Some(Receipt {
                        key: key.clone(),
                        body: Some(receipt.clone()),
                        body_sha256: None,
                    }),
                }))),
                review(Status::Verified, None),
            ])
            .unwrap();
        let db = Reviews::open(&root)?;
        sample.verify(&db)?;
        assert!(
            SaveModules {
                renderer: "vulkan",
                ..sample
            }
            .verify(&db)
            .is_err()
        );
        assert!(
            SaveModules {
                archive: &lsx,
                ..sample
            }
            .verify(&db)
            .is_err()
        );
        assert!(
            SaveModules {
                lsx: &lsf,
                ..sample
            }
            .verify(&db)
            .is_err()
        );
        assert!(
            SaveModules {
                rows: "other",
                ..sample
            }
            .verify(&db)
            .is_err()
        );
        writer
            .record_findings(&[review(Status::Stale, Some(entries[2].digest.clone()))])
            .unwrap();
        assert!(sample.verify(&db).is_err());
        drop(db);
        let fresh = Reviews::open(&root)?;
        assert!(sample.verify(&fresh).is_err());
        drop(fresh);
        let observed = writer.receipt(MODULES, &key).unwrap();
        let Fact::Observation(obs) = observed.observation.finding.fact else {
            unreachable!()
        };
        assert_eq!(obs.receipt.unwrap().body.as_deref(), Some(receipt.as_str()));
        drop(writer);
        std::fs::remove_file(path)?;
        std::fs::remove_dir(folder)?;
        std::fs::remove_dir(root)?;
        Ok(())
    }
}
