use super::*;
use gatekit_packages::lsf;

/// Display names and links to backing assets are evidence, never identity.
#[derive(Debug)]
pub(super) struct Record {
    pub scope: String,
    pub key: String,
    pub label: Option<String>,
    pub link: Option<String>,
}
impl Record {
    fn new(scope: &str, key: &str) -> Self {
        Self {
            scope: scope.into(),
            key: key.into(),
            label: None,
            link: None,
        }
    }
    fn named(mut self, name: Option<&str>) -> Self {
        self.label = name.filter(|s| !s.is_empty()).map(String::from);
        self
    }
    fn linked(mut self, link: Option<&str>) -> Self {
        self.link = link.filter(|s| !s.is_empty()).map(String::from);
        self
    }
}

pub(super) fn kind(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|p| p.1).unwrap_or_default();
    match ext {
        "dds" => "texture",
        "gts" | "gtp" => "virtual-texture",
        "gr2" => "model",
        "bshd" => "material-shader",
        "lsfx" => "effect",
        "wem" | "bnk" => "sound",
        "bk2" | "bik" | "webm" => "video",
        "xaml" | "xamlbin" => "ui",
        "loca" => "localization",
        "xml" if name.contains("localization/") => "localization",
        "lsf" | "lsx" if name.contains("/dialogsbinary/") => "dialog",
        "lsf" | "lsx" if name.contains("/timeline/") => "timeline",
        "lsf" | "lsx" if name.contains("/roottemplates/") => "template",
        "lsf" | "lsx" if name.contains("/content/") => "bank",
        "lsf" | "lsx" if name.contains("/classdescriptions/") => "class",
        "lsf" | "lsx" if name.contains("/progressions/") => "progression",
        "lsf" | "lsx" if name.ends_with("/spelllists.lsx") || name.ends_with("/spelllists.lsf") => {
            "spell-list"
        }
        "txt" if name.ends_with("/treasuretable.txt") => "loot",
        "txt" if name.contains("/stats/generated/data/") => "stats",
        "lsf" | "lsx" => "structured",
        _ => "file",
    }
}

/// Both LSF nodes and LSX nodes carry the same named attributes.
fn record<'a>(
    result: &mut Vec<Record>,
    kind: &str,
    name: &str,
    parent: Option<&str>,
    attr: impl Fn(&str) -> Option<&'a str>,
) {
    match (kind, name) {
        ("bank", "Resource") => {
            if let Some(bank) = parent.filter(|b| b.ends_with("Bank"))
                && let Some(key) = attr("ID")
            {
                result.push(
                    Record::new(bank, key).named(attr("Name")).linked(
                        attr("SourceFile")
                            .filter(|s| !s.is_empty())
                            .or_else(|| attr("GTexFileName")),
                    ),
                );
                if bank == "SoundBank"
                    && let Some(event) = attr("SoundEventUUID")
                {
                    result.push(
                        Record::new("SoundEventUUID", event)
                            .named(attr("SoundEvent"))
                            .linked(Some(key)),
                    );
                }
            }
        }
        ("dialog", "dialog") if parent.is_none() => {
            if let Some(id) = attr("UUID") {
                result.push(Record::new("Dialog", id).linked(attr("TimelineId")));
            }
        }
        ("timeline", "EffectComponent") => {
            if let (Some(id), Some(node)) = (attr("ID"), attr("DialogNodeId")) {
                result.push(
                    Record::new(&format!("TimelineComponent/{node}"), id)
                        .linked(attr("ReferenceId")),
                );
            }
        }
        ("template", "GameObjects") => {
            if let Some(id) = attr("MapKey") {
                result.push(
                    Record::new("RootTemplate", id)
                        .named(attr("Name"))
                        .linked(attr("Stats")),
                );
            }
        }
        ("class", "ClassDescription")
        | ("progression", "Progression")
        | ("spell-list", "SpellList") => {
            if let Some(id) = attr("UUID") {
                let link = match kind {
                    "class" => attr("ProgressionTableUUID"),
                    "progression" => attr("TableUUID"),
                    _ => None,
                };
                result.push(Record::new(name, id).named(attr("Name")).linked(link));
            }
        }
        _ => {}
    }
}

fn binary(kind: &str, bytes: &[u8], stock: bool) -> io::Result<Vec<Record>> {
    let nodes = if stock || matches!(kind, "bank" | "timeline" | "template") {
        lsf::decode_catalog(bytes)?
    } else {
        lsf::decode(bytes)?
    };
    let mut result = Vec::new();
    for n in &nodes {
        let parent = n.parent.and_then(|p| nodes.get(p)).map(|p| p.name.as_str());
        record(&mut result, kind, &n.name, parent, |name| {
            n.attrs.get(name).map(String::as_str)
        });
    }
    Ok(result)
}

fn xml(kind: &str, path: &str, text: &str) -> io::Result<Vec<Record>> {
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            nodes_limit: 500_000,
            ..Default::default()
        },
    )
    .map_err(io::Error::other)?;
    let mut records = Vec::new();
    if kind == "ui" {
        let mode = path.rsplit('/').next().unwrap_or_default();
        if !matches!(mode, "keyboard.xaml" | "controller.xaml") {
            return Ok(records);
        }
        for n in doc
            .descendants()
            .filter(|n| n.has_tag_name(("clr-namespace:ls;assembly=Code", "State")))
        {
            if let (Some(id), Some(layout), Some(owner)) = (
                n.attribute("Name"),
                n.attribute("Layout"),
                n.attribute("Owner"),
            ) {
                let scope = serde_json::to_string(&(mode, layout, owner))?;
                records.push(
                    Record::new(&format!("UIState/{scope}"), id).linked(
                        n.descendants()
                            .find_map(|child| child.attribute("Filename")),
                    ),
                );
            }
        }
        return Ok(records);
    }
    for n in doc.descendants().filter(|n| n.has_tag_name("node")) {
        let attr = |name: &str| {
            n.children()
                .find(|a| a.has_tag_name("attribute") && a.attribute("id") == Some(name))
                .and_then(|a| a.attribute("value"))
        };
        if let Some(name) = n.attribute("id") {
            let parent = if kind == "bank" && name == "Resource" {
                n.ancestors()
                    .skip(1)
                    .filter_map(|node| node.attribute("id"))
                    .find(|id| id.ends_with("Bank"))
            } else {
                n.ancestors()
                    .skip(1)
                    .find(|node| node.has_tag_name("node"))
                    .and_then(|node| node.attribute("id"))
            };
            record(&mut records, kind, name, parent, attr);
        }
    }
    Ok(records)
}

pub(super) fn decode(path: &str, kind: &str, bytes: &[u8], stock: bool) -> io::Result<Vec<Record>> {
    if bytes.starts_with(b"LSOF") {
        return binary(kind, bytes, stock);
    }
    if kind == "localization" {
        let (_, suffix) = path
            .split_once("localization/")
            .ok_or_else(|| fail("Unknown locale scope"))?;
        let (locale, _) = suffix
            .split_once('/')
            .ok_or_else(|| fail("Missing language directory"))?;
        let source = crate::content::native::member(path, locale)?
            .ok_or_else(|| fail("Unknown locale member layout"))?;
        let variant = source.variant;
        let scope = format!(
            "Localization/{locale}/{:?}/{:?}",
            variant.speaker, variant.listener
        );
        let entries = if source.binary {
            gatekit_i18n::loca::read_bounded(bytes, 1_000_000)
        } else {
            gatekit_i18n::xml::read_bounded(bytes, 1_000_000)
        }
        .map_err(io::Error::other)?;
        return Ok(entries
            .into_iter()
            .map(|e| Record::new(&format!("{scope}/{}", e.version), &e.handle))
            .collect());
    }
    let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
    match kind {
        "stats" => Ok(gatekit_packages::stats::definitions(text)?
            .map(|(ty, id)| Record::new(&ty, &id))
            .collect()),
        "loot" => Ok(text
            .lines()
            .filter_map(|line| {
                line.trim()
                    .strip_prefix("new treasuretable ")?
                    .trim()
                    .strip_prefix('"')?
                    .split_once('"')
                    .map(|(id, _)| Record::new("TreasureTable", id))
            })
            .collect()),
        _ => xml(kind, path, text),
    }
}
