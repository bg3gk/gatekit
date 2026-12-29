use super::*;
use lsf::Node;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Kind {
    Module,
    Choice,
    Equipment,
    Template,
    Resource,
}

pub(super) fn kind(path: &str, custom: bool) -> Option<Kind> {
    if !(path.ends_with(".lsf") || path.ends_with(".lsx")) {
        return None;
    }
    Some(
        if path.starts_with("mods/") && path.ends_with("/meta.lsx") {
            Kind::Module
        } else if path.contains("/charactercreation/")
            || path.contains("/charactercreationpresets/")
            || path.ends_with("/origins/origins.lsx")
            || path.contains("/scriptmaterialoverrides/")
            || path.ends_with("/lists/colordefinitions.lsx")
        {
            Kind::Choice
        } else if path.ends_with("/equipmentsettings/equipmentraces.lsx") {
            Kind::Equipment
        } else if path.contains("/roottemplates/")
            || path.ends_with("/globals/sys_hirelings/characters/_merged.lsf")
            || path.ends_with("/globals/wld_main_a/characters/_merged.lsf")
        {
            Kind::Template
        } else if path.contains("/content/")
            && (custom
                || [
                    "/engine/content/",
                    "/assets/characters/",
                    "/assets/_helpers/",
                    "/assets/loot/[pak]_nature/",
                    "/assets/textures/",
                    "/assets/effects/materials/[pak]_model/",
                    "/assets/effects/materials/[pak]_cinematic/",
                    "charactervisuals",
                    "animal",
                    "_cat",
                    "preset",
                    "dye_colors",
                    "_body/",
                    "armor/",
                    "clothing/",
                ]
                .iter()
                .any(|s| path.contains(s)))
        {
            Kind::Resource
        } else {
            return None;
        },
    )
}

pub(super) fn decode(pak: &Pack, i: usize, n: u64, path: &str) -> io::Result<Vec<Node>> {
    if n > 32 << 20 {
        return Err(io::Error::other("Portrait bank exceeds decode limit"));
    }
    let b = pak.dir.range(i, 0, n as usize)?;
    if path.ends_with(".lsx") {
        xml(&b)
    } else if pak.hash.is_none() {
        lsf::decode_stock_bank(&b)
    } else {
        lsf::decode(&b)
    }
}

fn xml(b: &[u8]) -> io::Result<Vec<Node>> {
    let text = std::str::from_utf8(b)
        .map_err(io::Error::other)?
        .trim_start_matches('\u{feff}')
        .trim_end_matches('\0');
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            nodes_limit: 1_000_000,
            ..Default::default()
        },
    )
    .map_err(io::Error::other)?;
    let mut nodes = Vec::new();
    let mut ids = HashMap::new();
    for n in doc.descendants().filter(|n| n.has_tag_name("node")) {
        let parent = n
            .ancestors()
            .skip(1)
            .find_map(|p| ids.get(&p.id()).copied());
        let name = n.attribute("id").unwrap_or_default().to_owned();
        let mut attrs = A::new();
        for a in n.children().filter(|a| a.has_tag_name("attribute")) {
            if let (Some(k), Some(v)) = (a.attribute("id"), a.attribute("value")) {
                attrs.insert(k.to_owned(), v.to_owned());
            }
        }
        if name == "ScriptMaterialOverridePreset" {
            let params = n
                .descendants()
                .filter(|a| a.has_tag_name("attribute") && a.attribute("id") == Some("Object"))
                .filter_map(|a| a.attribute("value"))
                .collect::<Vec<_>>();
            attrs.insert("_params".into(), params.join(" "));
        }
        ids.insert(n.id(), nodes.len());
        nodes.push(Node {
            name,
            parent,
            attrs,
        });
    }
    Ok(nodes)
}

fn field<'a>(a: &'a A, k: &str) -> &'a str {
    a.get(k).map(String::as_str).unwrap_or_default()
}

#[test]
fn body_mask_channels_follow_the_selected_visual_slots() {
    let xml=br#"<save><node id="NakedBodySystem"><children>
        <node id="Object"><attribute id="MapKey" value="Torso"/><attribute id="MapValue" value="42"/></node>
        </children></node><node id="Other"><children><node id="Object">
        <attribute id="MapKey" value="Torso"/><attribute id="MapValue" value="50"/>
        </node></children></node></save>"#;
    assert_eq!(
        Catalog::mask_channels(xml).unwrap(),
        BTreeMap::from([("Torso".into(), 42)])
    );
    assert!(Catalog::mask_channels(b"<save/>").is_err());
}

impl Catalog {
    pub(in crate::portraits) fn mask_channels(bytes: &[u8]) -> io::Result<BTreeMap<String, u8>> {
        let nodes = xml(bytes)?;
        let mut channels = BTreeMap::new();
        for row in nodes.iter().filter(|n| {
            n.name == "Object" && n.parent.is_some_and(|i| nodes[i].name == "NakedBodySystem")
        }) {
            let name = field(&row.attrs, "MapKey");
            let channel = field(&row.attrs, "MapValue")
                .parse::<u8>()
                .map_err(io::Error::other)?;
            if name.is_empty() || channels.insert(name.to_owned(), channel).is_some() {
                return Err(io::Error::other("Invalid body mask channel"));
            }
        }
        if channels.is_empty() {
            return Err(io::Error::other("Missing body mask channels"));
        }
        Ok(channels)
    }

    pub(super) fn index(&mut self, k: Kind, p: usize, path: &str, nodes: Vec<Node>) {
        let pak = &self.packs[p];
        match k {
            Kind::Module => {
                let dependencies = nodes
                    .iter()
                    .filter(|n| {
                        n.name == "ModuleShortDesc"
                            && n.parent.is_some_and(|i| nodes[i].name == "Dependencies")
                    })
                    .map(|n| &n.attrs)
                    .collect::<Vec<_>>();
                for n in nodes.iter().filter(|n| n.name == "ModuleInfo") {
                    let a = &n.attrs;
                    self.modules.push(json!({"pak":pak.name,"sha256":pak.hash,"id":a.get("UUID"),"version":a.get("Version64"),"folder":a.get("Folder"),"dependencies":dependencies}));
                }
            }
            Kind::Choice => {
                let module = self
                    .modules
                    .iter()
                    .find(|m| {
                        m["pak"] == pak.name
                            && pak.hash.is_some()
                            && m["folder"].as_str().is_some_and(|folder| {
                                path.split('/')
                                    .nth(1)
                                    .is_some_and(|s| s.eq_ignore_ascii_case(folder))
                            })
                    })
                    .map(|m| &m["id"]);
                for n in nodes {
                    let mut a = n.attrs;
                    let Some(id) = a
                        .get("UUID")
                        .or_else(|| a.get("ID"))
                        .filter(|s| valid_uuid(s))
                        .map(|s| s.to_ascii_lowercase())
                    else {
                        continue;
                    };
                    a.insert("_source".into(), path.to_owned());
                    if let Some(s) = module.and_then(Value::as_str) {
                        a.insert("_module".into(), s.to_ascii_lowercase());
                    }
                    self.appearances.insert(id.clone(), json!(&a));
                    self.choices.insert(id, a);
                }
            }
            Kind::Equipment => {
                for n in nodes.iter().filter(|n| n.name == "EquipmentRace") {
                    let a = &n.attrs;
                    if let Some(id) = a.get("Guid") {
                        self.settings.insert(
                            id.to_ascii_lowercase(),
                            (
                                field(a, "CharacterVisual").to_owned(),
                                field(a, "DefaultParent").to_owned(),
                                field(a, "Name").to_owned(),
                            ),
                        );
                    }
                }
            }
            Kind::Template => self.templates_from(nodes),
            Kind::Resource => self.resources_from(p, path, nodes),
        }
    }

    fn templates_from(&mut self, nodes: Vec<Node>) {
        let mut owners = vec![None; nodes.len()];
        for (i, n) in nodes.iter().enumerate() {
            if n.name == "GameObjects" {
                if let Some(id) = n.attrs.get("MapKey") {
                    let id = id.to_ascii_lowercase();
                    owners[i] = Some(i);
                    if n.attrs.contains_key("CharacterVisualResourceID")
                        || n.attrs.contains_key("TemplateName")
                        || field(&n.attrs, "Type") == "character"
                    {
                        self.templates.insert(id.clone(), json!(n.attrs));
                    } else {
                        self.templates.remove(&id);
                    }
                    self.roots.insert(id, (n.attrs.clone(), BTreeMap::new()));
                }
            } else if let Some(parent) = n.parent {
                owners[i] = owners[parent];
                if let Some(root) = owners[parent]
                    && field(&nodes[root].attrs, "Type") == "item"
                {
                    let key = match n.name.as_str() {
                        "Object"
                            if nodes[parent].name == "MaterialPresets"
                                && field(&n.attrs, "GroupName") == "02 Colour"
                                && nodes[parent]
                                    .parent
                                    .is_some_and(|j| nodes[j].name == "MaterialOverrides") =>
                        {
                            Some((
                                if field(&n.attrs, "ForcePresetValues") == "1" {
                                    "forced_colour"
                                } else {
                                    "default_colour"
                                }
                                .to_owned(),
                                "MaterialPresetResource",
                            ))
                        }
                        "Vector3Parameters"
                            if nodes[parent].name == "MaterialOverrides"
                                && matches!(field(&n.attrs, "Enabled"), "1" | "true") =>
                        {
                            Some((format!("colour.{}", field(&n.attrs, "Parameter")), "Value"))
                        }
                        _ => None,
                    };
                    if let Some((k, attr)) = key
                        && let Some(v) = n.attrs.get(attr)
                        && let Some((a, _)) = self
                            .roots
                            .get_mut(&nodes[root].attrs["MapKey"].to_ascii_lowercase())
                    {
                        a.insert(k, v.clone());
                    }
                }
                if n.name == "MapValue"
                    && let Some(root) = owners[parent]
                    && nodes[parent]
                        .parent
                        .is_some_and(|j| nodes[j].name == "Visuals")
                    && let Some(key) = nodes[parent].attrs.get("MapKey")
                    && let Some(obj) = n.attrs.get("Object")
                {
                    let id = nodes[root].attrs["MapKey"].to_ascii_lowercase();
                    if let Some((_, map)) = self.roots.get_mut(&id) {
                        map.entry(key.to_ascii_lowercase())
                            .or_default()
                            .push(obj.to_ascii_lowercase());
                    }
                }
            }
        }
    }

    fn resources_from(&mut self, p: usize, path: &str, nodes: Vec<Node>) {
        let mut owners = vec![None; nodes.len()];
        let mut items = Vec::new();
        for (i, n) in nodes.into_iter().enumerate() {
            if n.name == "Resource" {
                let id = field(&n.attrs, "ID");
                if !valid_uuid(id)
                    || (self.packs[p].hash.is_none()
                        && n.attrs.contains_key("TimeStep")
                        && !field(&n.attrs, "SourceFile")
                            .to_ascii_lowercase()
                            .contains("portrait_still"))
                {
                    continue;
                }
                owners[i] = Some(items.len());
                items.push((
                    id.to_ascii_lowercase(),
                    Item {
                        a: n.attrs,
                        rows: Vec::new(),
                        pack: p,
                        bank: path.to_owned(),
                    },
                ));
            } else if let Some(j) = n.parent.and_then(|k| owners[k]) {
                owners[i] = Some(j);
                if (n.name.ends_with("Parameters")
                    || n.attrs.contains_key("Parameter")
                    || matches!(
                        n.name.as_str(),
                        "Object"
                            | "Objects"
                            | "Slots"
                            | "Sockets"
                            | "VertexColorMaskSlots"
                            | "AnimationWaterfall"
                    ))
                    && !matches!(field(&n.attrs, "Enabled"), "0" | "false")
                {
                    items[j].1.rows.push((n.name, n.attrs));
                }
            }
        }
        for (id, item) in items {
            if item.a.contains_key("BaseVisual") {
                self.visuals
                    .insert(id.clone(), json!({"root":item.a,"children":item.rows}));
            } else {
                self.visuals.remove(&id);
            }
            self.items.insert(id, item);
        }
    }
}
