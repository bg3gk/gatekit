//! Read-only LSLib experiments. Keep extracted data under one temporary root.
use super::*;
use gatekit_game::{checked, digest};
use roxmltree::{Document, Node};
use std::collections::{BTreeMap, BTreeSet};
#[path = "assembly.rs"]
mod assembly;
#[path = "story.rs"]
mod story;

struct Divine(PathBuf);
impl Divine {
    fn new(tools: &Path) -> Result<Self> {
        // The complete unpacked third-party distribution must be trusted.
        for (file, hash) in [
            (
                "Divine.exe",
                "65c47a5050e55f686b55484a901a01d0f1a1d5ba0e776f65fec71d3e1b2a16b7",
            ),
            (
                "Divine.dll",
                "13c631770e5fcee21915e4ccfa18f3a77e9223b767c9dab201a7f9dfbb48a004",
            ),
            (
                "LSLib.dll",
                "5dfe246b93cbc95531e011dbf18478c665a9de4f922f8b4a2b73da5a865c76d0",
            ),
        ] {
            if digest(&tools.join(file))? != hash {
                return Err(format!("Expected the pinned LSLib 1.20.4 {file}").into());
            }
        }
        Ok(Self(tools.join("Divine.exe")))
    }
    fn cmd(&self, action: &str, source: &Path) -> Command {
        let mut cmd = Command::new(&self.0);
        cmd.env("DOTNET_ROLL_FORWARD", "Major")
            .args(["-g", "bg3", "-a", action, "-s"])
            .arg(source);
        cmd
    }
    fn convert(&self, lsf: &Path, root: &Path) -> Result<String> {
        let xml = root.join("converted.lsx");
        output(self.cmd("convert-resource", lsf).arg("-d").arg(&xml))?;
        let data = fs::read_to_string(&xml)?;
        fs::remove_file(xml)?;
        Ok(data)
    }
    fn extract(&self, pak: &Path, name: &str, out: &Path) -> Result<()> {
        output(
            self.cmd("extract-single-file", pak)
                .args(["-f", name, "-d"])
                .arg(out),
        )?;
        if !checked(out)?.is_file() {
            return Err("Missing archive member".into());
        }
        Ok(())
    }
}

fn field<'a>(node: Node<'a, '_>, key: &str) -> Result<&'a str> {
    let mut attrs = node
        .children()
        .filter(|n| n.has_tag_name("attribute") && n.attribute("id") == Some(key));
    let value = attrs
        .next()
        .and_then(|n| n.attribute("value"))
        .ok_or("Missing resource attribute")?;
    if attrs.next().is_some() {
        return Err("Duplicate resource attribute".into());
    }
    Ok(value)
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && id != "00000000-0000-0000-0000-000000000000"
}

fn campaigns(input: &str) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for line in input.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if !uuid(line) {
            return Err("Expected one campaign UUID per line in campaigns.txt".into());
        }
        ids.insert(line.to_ascii_lowercase());
    }
    if ids.is_empty() {
        return Err("Missing campaign IDs".into());
    }
    Ok(ids)
}

fn identity(xml: &str) -> Result<(String, String, String)> {
    let doc = Document::parse(xml)?;
    let mut nodes = doc.descendants().filter(|n| {
        n.has_tag_name("node")
            && n.attribute("id") == Some("MetaData")
            && n.parent().is_some_and(|p| p.has_tag_name("children"))
            && n.ancestors()
                .nth(2)
                .is_some_and(|p| p.has_tag_name("node") && p.attribute("id") == Some("MetaData"))
            && n.ancestors()
                .nth(3)
                .is_some_and(|p| p.has_tag_name("region") && p.attribute("id") == Some("MetaData"))
    });
    let node = nodes.next().ok_or("Missing metadata root")?;
    let game = field(node, "GameID")?.to_ascii_lowercase();
    let session = field(node, "GameSessionID")?.to_ascii_lowercase();
    if nodes.next().is_some() || !uuid(&game) || !uuid(&session) {
        return Err("Ambiguous or invalid campaign metadata".into());
    }
    Ok((game, session, field(node, "SaveTime")?.to_owned()))
}

fn files(path: &Path, name: &str, found: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let path = entry?.path();
        if checked(&path)?.is_dir() {
            files(&path, name, found)?
        } else if path
            .file_name()
            .is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().ends_with(name))
        {
            found.push(path)
        }
    }
    Ok(())
}

pub(super) fn saves(tools: &Path, revision: &Path, root: &Path) -> Result<Value> {
    let divine = Divine::new(tools)?;
    let campaigns = campaigns(&fs::read_to_string(revision.join("campaigns.txt"))?)?;
    let mut archives = vec![revision.join("honour.lsv")];
    files(&revision.join("reloads"), ".lsv", &mut archives)?;
    let (mut games, mut sessions, mut stamps, mut hashes) = (
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
        BTreeSet::new(),
    );
    let (mut dx, mut vk, mut game_matches, mut session_matches) = (0, 0, 0, 0);
    for file in &archives {
        let folder = file
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        dx += usize::from(folder.starts_with("dx11-"));
        vk += usize::from(folder.starts_with("vulkan-"));
        let index = output(&mut divine.cmd("list-package", file))?;
        let mut entries = index.lines().filter(|s| {
            s.split('\t')
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case("meta.lsf"))
        });
        let size: usize = entries
            .next()
            .and_then(|s| s.split('\t').nth(1))
            .ok_or("Missing meta.lsf")?
            .parse()?;
        if entries.next().is_some() || size > 16 << 20 {
            return Err("Ambiguous or oversized metadata".into());
        }
        let lsf = root.join("meta.lsf");
        divine.extract(file, "meta.lsf", &lsf)?;
        let (game, session, stamp) = identity(&divine.convert(&lsf, root)?)?;
        fs::remove_file(lsf)?;
        game_matches += usize::from(campaigns.contains(&game));
        session_matches += usize::from(campaigns.contains(&session));
        games.insert(game);
        sessions.insert(session);
        stamps.insert(stamp);
        hashes.insert(digest(file)?);
    }
    Ok(
        json!({"input":"honour.lsv plus reloads","archives":archives.len(),"dx11Folder":dx,
        "vulkanFolder":vk,"distinctSHA256":hashes.len(),"distinctSaveTime":stamps.len(),
        "distinctGameID":games.len(),"distinctGameSessionID":sessions.len(),"distinctCampaignKeys":campaigns.len(),
        "gameIDMatchesCampaign":game_matches,"gameSessionIDMatchesCampaign":session_matches}),
    )
}

const BANK: &str = "Public/Shared/Content/Assets/Scripts/[PAK]_GameScripts/_merged.lsf";
fn manifest(xml: &str) -> Result<Vec<String>> {
    let doc = Document::parse(xml)?;
    doc.descendants()
        .filter(|n| {
            n.has_tag_name("node")
                && n.attribute("id") == Some("Script")
                && n.parent().is_some_and(|p| {
                    p.has_tag_name("children")
                        && p.parent()
                            .is_some_and(|t| t.attribute("id") == Some("Scripts"))
                })
        })
        .map(|node| field(node, "UUID").map(str::to_owned))
        .collect()
}

fn script(path: &str) -> bool {
    let mut parts = path.splitn(4, '/');
    matches!(parts.next(), Some("mods" | "public"))
        && parts.next().is_some()
        && parts.next() == Some("scripts")
        && parts
            .next()
            .and_then(|s| s.rsplit_once('.'))
            .is_some_and(|(_, ext)| {
                matches!(
                    ext,
                    "ann" | "anm" | "clm" | "cln" | "khn" | "gamescript" | "itemscript"
                )
            })
}
fn mentions_loader(text: &str) -> bool {
    let s = text.to_ascii_lowercase();
    ["callextension", "loadmodule", "loadplugin", "loadaddon"]
        .iter()
        .any(|n| s.contains(n))
        || s.match_indices(".dll").any(|(i, _)| {
            s.as_bytes()
                .get(i + 4)
                .is_none_or(|c| !c.is_ascii_alphanumeric() && *c != b'_')
        })
}

pub(super) fn toolkit(tools: &Path, game: &Path, toolkit: &Path, root: &Path) -> Result<Value> {
    let divine = Divine::new(tools)?;
    let mut report = assembly::read(toolkit)?;
    let data = game.join("Data");
    let sha = |p: PathBuf| digest(&p).map(|s| s.to_ascii_uppercase());
    report["gameVulkan"] = json!(sha(game.join("bin/bg3.exe"))?);
    report["gameDX11"] = json!(sha(game.join("bin/bg3_dx11.exe"))?);
    report["toolkitOsiris"] = json!(sha(toolkit.join("Osiris.dll"))?);
    report["sameGameOsiris"] = json!(report["toolkitOsiris"] == sha(game.join("bin/Osiris.dll"))?);
    let mut headers = Vec::new();
    files(&data.join("Mods"), "story_header.div", &mut headers)?;
    headers.sort();
    let mut summaries = Vec::new();
    let mut reference = None;
    for path in headers {
        let module = path
            .ancestors()
            .nth(3)
            .and_then(Path::file_name)
            .ok_or("Unexpected story header location")?;
        let names = story::header(&fs::read_to_string(&path)?);
        let count = |prefix: &str| names.iter().filter(|n| n.starts_with(prefix)).count();
        summaries.push(json!({"module":module.to_string_lossy(),"sha256":sha(path.clone())?,
            "calls":count("call:"),"queries":count("query:"),"events":count("event:"),"system":count("sys")}));
        if module == "GustavX" {
            reference = Some(names)
        }
    }
    let reference = reference.ok_or("Missing GustavX header")?;
    let mut bank = BTreeMap::new();
    let mut scripts = 0;
    let mut hits = 0;
    let (mut manifests, mut stories, mut archives) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    for archive in [
        "Engine",
        "Game",
        "GamePlatform",
        "Gustav",
        "GustavX",
        "Shared",
        "Patch8_HotFix9",
        "Patch8_HotFix10",
        "Patch8_HotFix11",
    ] {
        let pak = data.join(format!("{archive}.pak"));
        let index = output(&mut divine.cmd("list-package", &pak))?;
        let mut dlls = 0;
        let mut content = Vec::new();
        let mut size = 0u64;
        let mut unique = BTreeSet::new();
        for line in index.lines() {
            let mut entry = line.split('\t');
            let name = entry.next().ok_or("Missing package entry")?;
            let bytes = entry
                .next()
                .ok_or("Invalid package listing")?
                .parse::<u64>()?;
            let lower = name.to_ascii_lowercase();
            dlls += usize::from(lower.ends_with(".dll"));
            let module = name.strip_prefix("Mods/").and_then(|s| s.split_once('/'));
            if name != BANK
                && !script(&lower)
                && !module.is_some_and(|(_, s)| {
                    s == "meta.lsx" || (archive == "Patch8_HotFix11" && s == "Story/story.div.osi")
                })
            {
                continue;
            }
            for part in name.split('/') {
                gatekit_game::project::component(part)?;
            }
            if !unique.insert(lower) {
                return Err("Duplicate extracted member".into());
            }
            size = size.checked_add(bytes).ok_or("Invalid resource size")?;
            if size > 256 << 20 {
                return Err("Resource study exceeds the extraction budget".into());
            }
            content.push((name, module, bytes));
        }
        archives.insert(
            archive,
            json!({"entries":index.lines().count(),"dlls":dlls}),
        );
        if content.is_empty() {
            continue;
        }
        // Pass an exact allow list after validating every path. Never extract a full PAK.
        let expression = format!(
            r"\A(?:{})\z",
            content
                .iter()
                .map(|(n, _, _)| n
                    .chars()
                    .flat_map(|c| {
                        let quote = r"\.*?+[](){}^$|".contains(c);
                        quote.then_some('\\').into_iter().chain([c])
                    })
                    .collect::<String>())
                .collect::<Vec<_>>()
                .join("|")
        );
        let destination = root.join(archive);
        fs::create_dir(&destination)?;
        output(
            divine
                .cmd("extract-package", &pak)
                .arg("-d")
                .arg(&destination)
                .args(["--use-regex", "-x", &expression]),
        )?;
        gatekit_game::validate_tree(&destination, true)?;
        for (name, module, bytes) in content {
            let member = destination.join(name);
            if checked(&member)?.len() != bytes {
                return Err("Extracted size mismatch".into());
            }
            if name == BANK {
                let xml = divine.convert(&member, root)?;
                let doc = Document::parse(&xml)?;
                for node in doc.descendants().filter(|n| {
                    n.has_tag_name("node")
                        && n.attribute("id") == Some("Resource")
                        && n.ancestors().any(|p| {
                            p.has_tag_name("region") && p.attribute("id") == Some("ScriptBank")
                        })
                }) {
                    bank.insert(
                        field(node, "ID")?.to_owned(),
                        field(node, "SourceFile")?.to_owned(),
                    );
                }
            } else if let Some((module, "meta.lsx")) = module {
                manifests.insert(
                    format!("{archive}/{module}"),
                    manifest(&fs::read_to_string(member)?)?,
                );
            } else if let Some((module, "Story/story.div.osi")) = module {
                let functions = story::functions(&fs::read(member)?)?;
                stories.insert(
                    module.to_owned(),
                    json!({"names":functions.len(),"matchesGustavXHeader":functions==reference}),
                );
            } else {
                scripts += 1;
                hits += usize::from(mentions_loader(&String::from_utf8_lossy(&fs::read(
                    member,
                )?)));
            }
        }
        fs::remove_dir_all(destination)?;
    }
    report["headers"] = json!(summaries);
    report["compiledStories"] = json!(stories);
    report["archives"] = json!(archives);
    report["moduleScriptIds"] = json!(manifests);
    report["scriptBank"] = json!(bank);
    report["scriptEntries"] = json!(scripts);
    report["scriptNameMatches"] = json!(hits);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_ambiguous_or_missing_campaign_keys() {
        let key = "12345678-1234-1234-1234-123456789012";
        assert_eq!(campaigns(&format!("{key}\n{key}")).unwrap().len(), 1);
        assert!(campaigns("").is_err());
        assert!(campaigns(&format!("{key}/invalid")).is_err());
        assert!(!uuid("00000000-0000-0000-0000-000000000000"));
        assert!(identity("<save/>").is_err());
        assert!(identity("<save><region id='MetaData'><node id='MetaData'/><node id='MetaData'/></region></save>").is_err());
    }
    #[test]
    fn select_only_module_scripts() -> Result<()> {
        let xml = "<save><node id='Scripts'><children><node id='Script'><attribute id='UUID' value='foo'/></node></children></node><node id='Script'/></save>";
        assert_eq!(manifest(xml)?, ["foo"]);
        assert!(script("mods/main/scripts/game/a.gamescript"));
        assert!(!script("mods/main/content/scripts/b.ann"));
        assert!(mentions_loader("print('addon.DLL')"));
        assert!(!mentions_loader("foo.dllName"));
        Ok(())
    }
}
