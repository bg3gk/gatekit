use super::*;
use crate::content::modules::escape;
use gatekit_packages::changes::valid_uuid;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub folder: String,
    pub uuid: String,
    pub version64: Option<u64>,
    pub name: Option<String>,
    pub template: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    pub folder: String,
    pub uuid: String,
    pub name: String,
    pub version64: u64,
}

fn version64(version: &str) -> io::Result<u64> {
    let v = semver::Version::parse(version).map_err(io::Error::other)?;
    if v.major > 511 || v.minor > 255 || v.patch > 65535 {
        return Err(fail("Specify a BG3 Version64 for this package version"));
    }
    Ok((v.major << 55) | (v.minor << 47) | (v.patch << 31))
}
fn escaped(value: &str) -> String {
    escape(value)
        .replace('\'', "&apos;")
        .replace('\n', "&#10;")
        .replace('\r', "&#13;")
        .replace('\t', "&#9;")
}

impl Module {
    pub(super) fn validate(&self) -> io::Result<()> {
        let mut ids = BTreeSet::new();
        for (folder, uuid) in std::iter::once((&self.folder, &self.uuid))
            .chain(self.dependencies.iter().map(|d| (&d.folder, &d.uuid)))
        {
            gatekit_packages::path::component(folder)?;
            if !valid_uuid(uuid) || !ids.insert(uuid.to_lowercase()) {
                return Err(fail("Invalid or duplicate module UUID"));
            }
        }
        if let Some(path) = &self.template {
            gatekit_packages::path::relative(path)?;
            if !self.dependencies.is_empty() {
                return Err(fail(
                    "Keep imported module dependencies in the metadata template",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn render(&self, root: &Path, manifest: &Manifest) -> io::Result<String> {
        let version = match self.version64 {
            Some(n) => n,
            None => version64(&manifest.version)?,
        }
        .to_string();
        let name = self.name.as_deref().unwrap_or(&manifest.title);
        let values = [
            ("Name", "LSString", name),
            ("Author", "LSString", &manifest.author),
            ("Description", "LSString", &manifest.description),
            ("Version64", "int64", &version),
        ];
        let xml = if let Some(template) = &self.template {
            let path = crate::profile::resolve(&root.join(template))?;
            if !path.starts_with(root) || checked(&path)?.len() > 16 << 20 {
                return Err(fail("Invalid module metadata template"));
            }
            let mut text = fs::read_to_string(path)?;
            let original = modules::parse(&text)?;
            if original.folder != self.folder || !original.uuid.eq_ignore_ascii_case(&self.uuid) {
                return Err(fail("Imported module identity changed"));
            }
            let doc = roxmltree::Document::parse(&text).map_err(io::Error::other)?;
            let node = doc
                .descendants()
                .find(|n| n.has_tag_name("node") && n.attribute("id") == Some("ModuleInfo"))
                .unwrap();
            let mut edits = vec![];
            for (key, _, value) in values {
                let mut matching = node
                    .children()
                    .filter(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(key));
                if let Some(attribute) = matching.next() {
                    let attr = attribute
                        .attribute_node("value")
                        .ok_or_else(|| fail("Missing module attribute value"))?;
                    if matching.next().is_some() {
                        return Err(fail("Duplicate module attribute"));
                    }
                    if attr.value() != value {
                        edits.push((attr.range_value(), escaped(value)));
                    }
                } else if key == "Version64" && original.version64 != value {
                    // Keep the imported Version field intact. The game
                    // uses zero until a direct Version64 is present.
                    let end = node
                        .children()
                        .find(|n| {
                            n.has_tag_name("attribute") && n.attribute("id") == Some("Version")
                        })
                        .ok_or_else(|| fail("Missing imported module version"))?
                        .range()
                        .end;
                    edits.push((
                        end..end,
                        format!(r#"<attribute id="Version64" type="int64" value="{value}"/>"#),
                    ));
                }
            }
            edits.sort_by_key(|(r, _)| r.start);
            for (range, value) in edits.into_iter().rev() {
                text.replace_range(range, &value);
            }
            text
        } else {
            let mut text = String::from(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<save><version major="4" minor="7" revision="1" build="3"/>
<region id="Config"><node id="root"><children>
<node id="Conflicts"/>
"#,
            );
            if self.dependencies.is_empty() {
                text.push_str("<node id=\"Dependencies\"/>\n");
            } else {
                text.push_str("<node id=\"Dependencies\"><children>");
                for dep in &self.dependencies {
                    text.push_str(&format!(r#"<node id="ModuleShortDesc"><attribute id="Folder" type="LSString" value="{}"/><attribute id="Name" type="LSString" value="{}"/><attribute id="UUID" type="guid" value="{}"/><attribute id="Version64" type="int64" value="{}"/></node>"#,escaped(&dep.folder),escaped(&dep.name),dep.uuid,dep.version64));
                }
                text.push_str("</children></node>\n");
            }
            text.push_str("<node id=\"ModuleInfo\">\n");
            let [name, author, description, version] = values;
            for (key, kind, value) in [
                author,
                ("CharacterCreationLevelName", "FixedString", ""),
                description,
                ("FileSize", "uint64", "0"),
                ("Folder", "LSString", self.folder.as_str()),
                ("LobbyLevelName", "FixedString", ""),
                ("MD5", "LSString", ""),
                ("MenuLevelName", "FixedString", ""),
                name,
                ("NumPlayers", "uint8", "4"),
                ("PhotoBooth", "FixedString", ""),
                ("PublishHandle", "uint64", "0"),
                ("StartupLevelName", "FixedString", ""),
                ("Type", "FixedString", "Add-on"),
                ("UUID", "FixedString", self.uuid.as_str()),
                version,
            ] {
                text.push_str(&format!(
                    r#"<attribute id="{key}" type="{kind}" value="{}"/>
"#,
                    escaped(value)
                ));
            }
            // PublishVersion is a separate BG3 field. Keep the reference
            // Story module's 4.1.1.5854927 independent of the author's version.
            text.push_str(r#"<children>
<node id="PublishVersion"><attribute id="Version64" type="int64" value="144255927717549775"/></node>
<node id="Scripts"/>
<node id="TargetModes"><children><node id="Target"><attribute id="Object" type="FixedString" value="Story"/></node></children></node>
</children></node></children></node></region></save>
"#);
            text
        };
        let parsed = modules::parse(&xml)?;
        if parsed.version64 != version
            || parsed.uuid != self.uuid.to_lowercase()
            || parsed.folder != self.folder
        {
            return Err(fail("Generated module metadata failed verification"));
        }
        Ok(xml)
    }
}

#[test]
fn imported_version_is_preserved_until_the_runtime_version_changes() -> io::Result<()> {
    let xml = include_str!("../../../fixtures/ModDev/Mods/GateKitModDev/meta.lsx")
        .replace("Version64", "Version");
    let parsed = modules::parse(&xml)?;
    let manifest = imported_manifest("example/marker", &json!({"modules":[parsed]}))?;
    let mut module = Module {
        folder: parsed.folder,
        uuid: parsed.uuid,
        version64: Some(0),
        template: Some("meta.lsx".into()),
        name: None,
        dependencies: vec![],
    };
    let root = std::env::temp_dir()
        .canonicalize()?
        .join(format!("gatekit-meta-{}", crate::profile::unique()?));
    fs::create_dir(&root)?;
    let file = root.join("meta.lsx");
    fs::write(&file, &xml)?;
    assert_eq!(module.render(&root, &manifest)?, xml);
    module.version64 = Some(17);
    let edited = module.render(&root, &manifest)?;
    assert_eq!(modules::parse(&edited)?.version64, "17");
    assert_eq!(
        edited.replace(r#"<attribute id="Version64" type="int64" value="17"/>"#, ""),
        xml
    );
    assert_eq!(fs::read_to_string(&file)?, xml);
    fs::remove_file(file)?;
    fs::remove_dir(root)
}
