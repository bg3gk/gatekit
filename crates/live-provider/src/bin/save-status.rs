//! Read one character's saved status instances from an externally decoded Globals.lsx.
use gatekit_host::Host;
use gatekit_live_provider::decoder::{Decoder, Member, digest, locked};
use gatekit_live_provider::review::{Reviews, marker::MARKER_OBSERVATION};
use roxmltree::{Document, Node};
use sha2::{Digest, Sha256};
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[path = "status/campaign.rs"]
mod campaign;
#[path = "status/modules.rs"]
mod modules;
#[path = "status/policy.rs"]
mod policy;
#[path = "save_modules/session.rs"]
mod session;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn named<'a>(
    parent: Node<'a, 'a>,
    tag: &'static str,
    id: &'static str,
) -> impl Iterator<Item = Node<'a, 'a>> {
    parent
        .children()
        .filter(move |n| n.has_tag_name(tag) && n.attribute("id") == Some(id))
}

fn members<'a>(parent: Node<'a, 'a>, id: &'static str) -> impl Iterator<Item = Node<'a, 'a>> {
    parent
        .children()
        .filter(|n| n.has_tag_name("children"))
        .flat_map(move |n| named(n, "node", id))
}

fn one<'a>(mut nodes: impl Iterator<Item = Node<'a, 'a>>, what: &str) -> Result<Node<'a, 'a>> {
    let node = nodes.next().ok_or_else(|| format!("Missing {what}"))?;
    if nodes.next().is_some() {
        return Err(format!("Ambiguous {what}").into());
    }
    Ok(node)
}

fn value<'a>(node: Node<'a, 'a>, id: &'static str) -> Option<&'a str> {
    named(node, "attribute", id).next()?.attribute("value")
}

struct Observation {
    entity: String,
    level: String,
    handle: Option<String>,
    source_spell: Option<String>,
    status_source: Option<String>,
    lifetime: Option<String>,
    remaining: Option<String>,
    started: Option<String>,
}

fn read(path: &Path, template: &str, status: &str, compare: bool) -> Result<Option<Observation>> {
    let xml = fs::read_to_string(path)?;
    read_xml(path, &xml, template, status, compare)
}

fn read_xml(
    path: &Path,
    xml: &str,
    template: &str,
    status: &str,
    compare: bool,
) -> Result<Option<Observation>> {
    read_subject(path, xml, Some(template), status, compare)
}

fn unique_owned_player<'a>(table: Node<'a, 'a>) -> Result<&'a str> {
    let candidate = one(
        members(table, "Character").filter(|character| {
            members(*character, "PlayerData")
                .flat_map(|player| members(player, "PlayerCustomData"))
                .any(|data| {
                    value(data, "Initialized") == Some("True")
                        && value(data, "OwnerProfileID").is_some_and(valid_guid)
                })
        }),
        "initialized profile-owned character",
    )?;
    value(candidate, "CurrentTemplate")
        .filter(|t| valid_guid(t))
        .ok_or_else(|| "Invalid profile-owned character template".into())
}

fn read_subject(
    path: &Path,
    xml: &str,
    template: Option<&str>,
    status: &str,
    compare: bool,
) -> Result<Option<Observation>> {
    let doc = Document::parse(xml)?;
    let region = one(
        named(doc.root_element(), "region", "Characters"),
        "Characters region",
    )?;
    let root = one(named(region, "node", "Characters"), "Characters root")?;
    let factory = one(members(root, "CharacterFactory"), "character factory")?;
    let creators = one(members(factory, "Creators"), "creator table")?;
    let chars = one(members(factory, "Characters"), "character table")?;
    let template = match template {
        Some(template) => template,
        None => unique_owned_player(chars)?,
    };
    // A template can be shared. Require a unique match on both sides of the join.
    let creator = one(
        members(creators, "Creator").filter(|n| value(*n, "TemplateID") == Some(template)),
        "creator for template",
    )?;
    let character = one(
        members(chars, "Character").filter(|n| value(*n, "CurrentTemplate") == Some(template)),
        "character for template",
    )?;
    let entity = value(creator, "Entity").ok_or("Missing creator entity")?;
    let manager = one(members(character, "StatusManager"), "status manager")?;
    let records: Vec<_> = members(manager, "STATUS")
        .filter(|n| value(*n, "ID") == Some(status))
        .collect();
    let handles: Vec<_> = members(manager, "StatusMeta")
        .filter(|n| value(*n, "ID") == Some(status))
        .map(|n| value(n, "Handle").ok_or("Missing StatusMeta handle"))
        .collect::<std::result::Result<_, _>>()?;
    println!(
        "Decoded file: {}\nDecoded SHA-256: {:x}",
        path.display(),
        Sha256::digest(xml.as_bytes())
    );
    println!(
        "Template: {template}\nCreator.Entity: {entity}\nLevel: {}",
        value(character, "Level").unwrap_or("(absent)")
    );
    println!(
        "Status ID: {status}\nSTATUS records: {}\nStatusMeta handles: {handles:?}",
        records.len()
    );
    for (index, row) in records.iter().enumerate() {
        println!("STATUS record {}", index + 1);
        for field in [
            "LifeTime",
            "CurrentLifeTime",
            "Started",
            "StatusSource",
            "CauseGUID",
            "StackId",
            "StackCount",
        ] {
            println!("  {field}: {}", value(*row, field).unwrap_or("(absent)"));
        }
        for source in members(*row, "SourceSpell") {
            println!(
                "  SourceSpell.Prototype: {}",
                value(source, "Prototype").unwrap_or("(absent)")
            );
            println!(
                "  SourceSpell.OriginatorPrototype: {}",
                value(source, "OriginatorPrototype").unwrap_or("(absent)")
            );
        }
    }
    if !compare {
        return Ok(None);
    }
    if members(manager, "STATUS")
        .chain(members(manager, "StatusMeta"))
        .any(|row| value(row, "ID").is_none_or(str::is_empty))
    {
        return Err("Status table has an unidentified row".into());
    }
    let level = value(character, "Level")
        .filter(|v| !v.is_empty())
        .ok_or("Missing level")?;
    let handle = match (records.len(), handles.as_slice()) {
        (0, []) => None,
        (1, [handle]) if valid_guid(handle) => Some(handle.to_string()),
        _ => return Err("Missing, ambiguous or invalid status-instance metadata".into()),
    };
    if !valid_guid(entity) {
        return Err("Missing or invalid entity identity".into());
    }
    let row = records.first().copied();
    let source_spell = if let Some(row) = row {
        let mut sources = members(row, "SourceSpell");
        let prototype = sources.next().and_then(|node| value(node, "Prototype"));
        if sources.next().is_some() {
            return Err("Ambiguous source spell".into());
        }
        prototype.map(str::to_owned)
    } else {
        None
    };
    let saved = |field| row.and_then(|node| value(node, field)).map(str::to_owned);
    Ok(Some(Observation {
        entity: entity.into(),
        level: level.into(),
        handle,
        source_spell,
        status_source: saved("StatusSource"),
        lifetime: saved("LifeTime"),
        remaining: saved("CurrentLifeTime"),
        started: saved("Started"),
    }))
}

fn valid_guid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, &b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        && value != "00000000-0000-0000-0000-000000000000"
}

#[derive(PartialEq, Debug)]
struct SaveScope {
    session: String,
    game: String,
    version: String,
}

fn transition(before: Option<&str>, after: Option<&str>) -> &'static str {
    match (before, after) {
        (None, None) => "no serialized instance at either checkpoint",
        (None, Some(_)) => "instance appears in the later checkpoint",
        (Some(_), None) => "instance absent from the later checkpoint",
        (Some(a), Some(b)) if a == b => "same recorded handle at both checkpoints",
        (Some(_), Some(_)) => "different recorded handles",
    }
}

fn scope(xml: &str) -> Result<(SaveScope, u64)> {
    let doc = Document::parse(xml)?;
    let region = one(
        named(doc.root_element(), "region", "MetaData"),
        "metadata region",
    )?;
    let root = one(named(region, "node", "MetaData"), "metadata root")?;
    let meta = one(members(root, "MetaData"), "save metadata")?;
    let versions = one(members(meta, "GameVersions"), "version table")?;
    let version = one(
        members(versions, "GameVersion"),
        "single recorded game version",
    )?;
    let session = value(meta, "GameSessionID")
        .filter(|s| valid_guid(s))
        .ok_or("Missing session identity")?;
    let game = value(meta, "GameID")
        .filter(|s| valid_guid(s))
        .ok_or("Missing game identity")?;
    let version = value(version, "Object")
        .filter(|s| !s.is_empty())
        .ok_or("Missing build version")?;
    let time = value(meta, "SaveTime")
        .ok_or("Missing save time")?
        .parse()?;
    Ok((
        SaveScope {
            session: session.into(),
            game: game.into(),
            version: version.into(),
        },
        time,
    ))
}

fn compare(
    dirs: &[String],
    template: &str,
    status: &str,
) -> Result<Vec<(SaveScope, u64, Observation)>> {
    compare_checked(dirs, template, status, None)
}

fn compare_checked(
    dirs: &[String],
    template: &str,
    status: &str,
    proofs: Option<&[CheckpointProof]>,
) -> Result<Vec<(SaveScope, u64, Observation)>> {
    let mut observations = Vec::new();
    for (index, dir) in dirs.iter().enumerate() {
        let dir = Path::new(dir);
        let xml = fs::read_to_string(dir.join("meta.lsx"))?;
        let globals_path = dir.join("Globals.lsx");
        let globals = fs::read_to_string(&globals_path)?;
        if let Some(proofs) = proofs {
            let proof = proofs.get(index).ok_or("Missing checkpoint proof")?;
            proof.verify_xml(&xml, &globals)?;
        }
        let (scope, time) = scope(&xml)?;
        println!(
            "Metadata SHA-256: {:x}; scope: {scope:?}; SaveTime: {time}",
            Sha256::digest(xml.as_bytes())
        );
        let observation = read_xml(&globals_path, &globals, template, status, true)?
            .ok_or("Missing observation")?;
        observations.push((scope, time, observation));
    }
    for pair in observations.windows(2) {
        let (old_scope, old_time, old) = &pair[0];
        let (new_scope, new_time, new) = &pair[1];
        if old_scope != new_scope
            || old_time >= new_time
            || old.entity != new.entity
            || old.level != new.level
        {
            return Err(
                "Incompatible build version, session, game, chronology, level or entity".into(),
            );
        }
    }
    if observations.len() == 3 {
        for (phase, (_, _, observation)) in
            ["baseline", "after", "release"].iter().zip(&observations)
        {
            println!(
                "{phase}: {}",
                observation
                    .handle
                    .as_deref()
                    .unwrap_or("zero serialized instances")
            );
        }
        for (phase, pair) in ["baseline to after", "after to release"]
            .iter()
            .zip(observations.windows(2))
        {
            println!(
                "{phase}: {}",
                transition(pair[0].2.handle.as_deref(), pair[1].2.handle.as_deref())
            );
        }
    }
    println!(
        "Comparison describes saved instances only. Write ownership and cause of release: unknown."
    );
    Ok(observations)
}

const ASTARION: &str = "c7c13742-bacd-460a-8f65-f864fe41f255";

#[path = "../../effect/mods/quiet-marker/lib.rs"]
mod quiet_marker;
#[path = "../../effect/mods/scout-marker/lib.rs"]
mod scout_marker;

struct Trial<'a> {
    profile: &'a Path,
    session: &'a str,
    renderer: &'a str,
    build: &'a str,
    pid: u32,
    db: Reviews,
}

impl<'a> Trial<'a> {
    fn open(profile: &'a Path, session: &'a str, record: &'a str) -> Result<Self> {
        let renderer = session::field(record, "renderer")?;
        let build = session::field(record, "executable_sha256")?;
        let pid = session::field(record, "game_pid")?.parse::<u32>()?;
        let (exe, index) = match renderer {
            "dx11" => ("bg3_dx11.exe", 2),
            "vulkan" => ("bg3.exe", 3),
            _ => return Err("Unknown renderer".into()),
        };
        let pin = fs::read_to_string(profile.join("shared-install.txt"))?;
        if pid == 0
            || pin.lines().next() != Some(gatekit_game::profile::INSTALL_MARKER)
            || pin.lines().nth(index) != Some(build)
            || digest(locked(&profile.join("Game/bin").join(exe))?)? != build
        {
            return Err("Profile build pin and session disagree".into());
        }
        let root = profile.join("GateKit");
        gatekit_game::validate_tree(&root, true)?;
        let db = Reviews::open(profile)?;
        Ok(Self {
            profile,
            session,
            renderer,
            build,
            pid,
            db,
        })
    }

    fn checkpoint(&self, proof: &CheckpointProof, dir: &Path) -> Result<session::Join> {
        let xml = fs::read_to_string(dir.join("meta.lsx"))?;
        if digest(xml.as_bytes())? != proof.meta_xml {
            return Err("Save metadata differs from the fresh decode".into());
        }
        let rows = modules::table(&xml)?;
        if !rows
            .lines()
            .any(|row| row.starts_with("8b264254-c193-47d5-ae34-c92cb18817e1\t"))
        {
            return Err("Missing marker module in save".into());
        }
        let reading = modules::SaveModules {
            renderer: self.renderer,
            build: self.build,
            archive: &proof.archive,
            lsf: &proof.meta_lsf,
            lsx: &proof.meta_xml,
            rows: &rows,
        };
        reading.verify(&self.db)?;
        let joined = session::join(self.profile, self.session, self.renderer, self.build, &xml)?;
        if joined.pid != self.pid {
            return Err("Game process changed during the trial".into());
        }
        joined.report(
            Some(&self.db),
            self.renderer,
            self.build,
            &reading.key(),
            &proof.archive,
        )?;
        Ok(joined)
    }
}

fn marker_decisions(record: &str) -> Result<String> {
    let mut host = Host::new(MARKER_OBSERVATION.into());
    let quiet = host.load("quiet-marker", quiet_marker::request_marker())?;
    host.load("scout-marker", scout_marker::request_marker(false))?;
    let equal = host.decision(None);
    let scout = host.load("scout-marker", scout_marker::request_marker(true))?;
    let disagreement = host.decision(None);
    let preferred = host.decision(Some("scout-marker"));
    let contributors = format!("{:?}", host.participants());
    host.unload("quiet-marker", quiet);
    host.unload("scout-marker", scout);
    let release = host.decision(None);
    Ok(format!(
        "Operator-mediated marker trial\n{record}Subject {MARKER_OBSERVATION}\nQuiet Marker Rust source SHA-256 {:x}\nScout Marker Rust source SHA-256 {:x}\nEqual proposals, agreement: {equal:?}\nOpposing proposals: {contributors}\nAgreement rule: {disagreement:?}\nPrefer scout-marker: {preferred:?}\nRelease all: {release:?}\nWhen preferred and absent, operator selects GateKit Marker once. On release submit no clear. Observe the engine's status lifetime independently.\n",
        Sha256::digest(quiet_marker::SOURCE),
        Sha256::digest(scout_marker::SOURCE)
    ))
}

struct CheckpointProof {
    archive: String,
    meta_lsf: String,
    meta_xml: String,
    globals_lsf: String,
    globals_xml: String,
}

impl CheckpointProof {
    fn verify_xml(&self, meta: &str, globals: &str) -> Result<()> {
        for (name, xml, expected) in [
            ("meta.lsx", meta, &self.meta_xml),
            ("Globals.lsx", globals, &self.globals_xml),
        ] {
            if digest(xml.as_bytes())? != *expected {
                return Err(format!("Retained {name} differs from fresh archive decode").into());
            }
        }
        Ok(())
    }
}

// A fresh directory owned by this trial. Remove only our decoder's known outputs.
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        for member in [Member::Meta, Member::Globals] {
            for name in [member.lsf(), member.lsx()] {
                let _ = fs::remove_file(self.0.join(name));
            }
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn decode_checkpoint(decoder: &Decoder, retained: &Path, parent: &Path) -> Result<CheckpointProof> {
    let archive = retained.join("save.lsv").canonicalize()?;
    let source = locked(&archive)?;
    let archive_hash = digest(&source)?;
    let stage = parent.join(format!(
        ".marker-decode-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&stage)?;
    let stage = Scratch(stage);
    let decode = |member: Member| -> Result<(String, String)> {
        decoder.decode(&archive, member, &stage.0)?;
        let binary_hash = digest(fs::File::open(stage.0.join(member.lsf()))?)?;
        let retained_binary = retained.join(member.lsf());
        if retained_binary.try_exists()? && digest(locked(&retained_binary)?)? != binary_hash {
            return Err(format!(
                "Retained {} differs from fresh archive extraction",
                member.lsf()
            )
            .into());
        }
        Ok((
            binary_hash,
            digest(fs::File::open(stage.0.join(member.lsx()))?)?,
        ))
    };
    let (meta_lsf, meta_xml) = decode(Member::Meta)?;
    let (globals_lsf, globals_xml) = decode(Member::Globals)?;
    Ok(CheckpointProof {
        archive: archive_hash,
        meta_lsf,
        meta_xml,
        globals_lsf,
        globals_xml,
    })
}

fn review_trial(
    profile: &Path,
    session: &str,
    dirs: &[String],
    tools: &Path,
    policy_pak: Option<&Path>,
) -> Result<()> {
    use std::fmt::Write;
    let review = modules::ReviewProfile::open(profile)?;
    let profile = &review.view;
    let record = session::session_file(profile, session, "game")?;
    let trial = Trial::open(profile, session, &record)?;
    let mut body = marker_decisions(&record)?;
    let renderer = trial.renderer;
    let build = trial.build;
    let decoder = Decoder::open(tools)?;
    let evidence_root = profile.join("GateKit");
    let proofs = dirs
        .iter()
        .map(|dir| decode_checkpoint(&decoder, Path::new(dir), &evidence_root))
        .collect::<Result<Vec<_>>>()?;
    let observed = compare_checked(dirs, ASTARION, "GATEKIT_MARKER", Some(&proofs))?;
    let controls = compare_checked(dirs, ASTARION, "GATEKIT_CONTROL", Some(&proofs))?;
    writeln!(
        body,
        "Independent fresh archive extraction and conversion: {}",
        decoder.identity
    )?;
    let phases = if let Some(pak) = policy_pak {
        policy::verify(pak, dirs, &proofs, &observed, &mut body)?
    } else {
        vec!["before", "after", "later"]
    };
    for ((((proof, (scope, time, obs)), (_, _, control)), phase), dir) in proofs
        .iter()
        .zip(&observed)
        .zip(&controls)
        .zip(phases)
        .zip(dirs)
    {
        let joined = trial.checkpoint(proof, Path::new(dir))?;
        if joined.time != *time || obs.level != "Basic_Level_A" {
            return Err("Unexpected checkpoint time or level".into());
        }
        let digest = &proof.archive;
        let save_trace = format!("save-modules-v1-{renderer}-{build}-{digest}");
        writeln!(
            body,
            "{phase}: archive {digest}, meta {}, globals {}, save time {time}, session {}, game {}, entity {}, level {}, handle {:?}, module receipt {save_trace}",
            proof.meta_xml,
            proof.globals_xml,
            scope.session,
            scope.game,
            obs.entity,
            obs.level,
            obs.handle
        )?;
        writeln!(
            body,
            "Fresh extracted LSF SHA-256: meta {}, globals {}",
            proof.meta_lsf, proof.globals_lsf
        )?;
        writeln!(
            body,
            "Recorded marker source {:?}, spell {:?}, remaining {:?} of {:?}; independent control handle {:?}, remaining {:?} of {:?}.",
            obs.status_source,
            obs.source_spell,
            obs.remaining,
            obs.lifetime,
            control.handle,
            control.remaining,
            control.lifetime
        )?;
    }
    println!("{body}\nSaved observations. No runtime dispatch is established.");
    if policy_pak.is_some() {
        let archives = proofs
            .iter()
            .map(|proof| proof.archive.as_str())
            .collect::<Vec<_>>();
        match trial
            .db
            .reviewed_player_marker(renderer, build, session, &archives)?
        {
            Some(action) => println!(
                "Recorded player action {} revision {} by {}",
                action.key, action.revision, action.reviewer
            ),
            None => println!("No matching current player-action review"),
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, profile, session, tools, pak, tooltip, cast, clear, writer, release, dirs @ ..] if cmd == "review-campaign" && dirs.len() == 5 =>
            campaign::review(Path::new(profile), session, Path::new(tools), Path::new(pak), [tooltip, cast, clear, writer, release], dirs),
        [cmd, profile, session] if cmd == "plan-marker" => {
            let review=modules::ReviewProfile::open(Path::new(profile))?;
            let record=session::session_file(&review.view,session,"game")?;
            print!("{}",marker_decisions(&record)?);
            Ok(())
        }
        [cmd, file, status] if cmd == "player-status" => {
            let xml = fs::read_to_string(file)?;
            read_subject(Path::new(file), &xml, None, status, true).map(|_| ())
        }
        [file, template, status] => read(Path::new(file), template, status, false).map(|_| ()),
        [op, template, status, dirs @ ..] if op == "compare" && dirs.len() == 3 => {
            compare(dirs, template, status).map(|_| ()).map_err(|e| format!("Unknown comparison: {e}").into())
        }
        [cmd, profile, session, tools, dirs @ ..] if cmd == "review-marker" && dirs.len() == 3 =>
            review_trial(Path::new(profile), session, dirs, Path::new(tools), None),
        [cmd, profile, session, tools, pak, dirs @ ..] if cmd == "review-policy" && (6..=8).contains(&dirs.len()) =>
            review_trial(Path::new(profile), session, dirs, Path::new(tools), Some(Path::new(pak))),
        _ => Err("Expected Globals.lsx TEMPLATE STATUS, player-status Globals.lsx STATUS, compare TEMPLATE STATUS BEFORE AFTER RELEASE, plan-marker PROFILE SESSION, review-marker PROFILE SESSION TOOLS BEFORE AFTER LATER, review-policy PROFILE SESSION TOOLS PAK BASE EQUAL OPPOSED SCOUT [QUIET] [CLEAR] WRITER RELEASE, or review-campaign PROFILE SESSION TOOLS PAK FRAME_KEY[5] CHECKPOINT_DIR[5]".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_plan_distinguishes_agreement_conflict_preference_and_release() -> Result<()> {
        let plan = marker_decisions("session=fixture\n")?;
        for line in [
            "session=fixture",
            "Equal proposals, agreement: Some(false)",
            "Agreement rule: None",
            "Prefer scout-marker: Some(true)",
            "Release all: None",
        ] {
            assert!(plan.lines().any(|actual| actual == line), "{line}");
        }
        for (name, source) in [
            ("Quiet", quiet_marker::SOURCE),
            ("Scout", scout_marker::SOURCE),
        ] {
            let digest = format!(
                "{name} Marker Rust source SHA-256 {:x}",
                Sha256::digest(source)
            );
            assert!(plan.lines().any(|line| line == digest));
        }
        Ok(())
    }
    #[test]
    fn player_lookup_requires_one_initialized_owner_and_one_template() -> Result<()> {
        let guid = "12345678-1234-1234-1234-123456789abc";
        let player = format!(
            r#"<node id="Character"><attribute id="CurrentTemplate" value="{guid}"/><children><node id="PlayerData"><children><node id="PlayerCustomData"><attribute id="Initialized" value="True"/><attribute id="OwnerProfileID" value="{guid}"/></node></children></node></children></node>"#
        );
        for (children, expected) in [
            (player.clone(), Some(guid)),
            (player.repeat(2), None),
            (player.replace("True", "False"), None),
        ] {
            let xml = format!("<node><children>{children}</children></node>");
            let doc = Document::parse(&xml)?;
            assert_eq!(unique_owned_player(doc.root_element()).ok(), expected);
        }
        Ok(())
    }
    #[test]
    fn paired_metadata_and_an_instance_can_show_handle_changes_only() {
        assert_eq!(
            transition(None, Some("A")),
            "instance appears in the later checkpoint"
        );
        assert_eq!(
            transition(Some("A"), Some("B")),
            "different recorded handles"
        );
        assert_eq!(
            transition(Some("B"), None),
            "instance absent from the later checkpoint"
        );
        assert_eq!(
            transition(Some("B"), Some("B")),
            "same recorded handle at both checkpoints"
        );
    }

    #[test]
    fn missing_session_or_version_metadata_is_unknown() {
        assert!(scope("<save/>").is_err());
        assert!(!valid_guid("00000000-0000-0000-0000-000000000000"));
    }

    #[test]
    fn rejects_changed_metadata_or_globals_before_using_observations() -> Result<()> {
        let proof = CheckpointProof {
            archive: String::new(),
            meta_lsf: String::new(),
            globals_lsf: String::new(),
            meta_xml: digest("original meta".as_bytes())?,
            globals_xml: digest("original globals".as_bytes())?,
        };
        proof.verify_xml("original meta", "original globals")?;
        assert!(
            proof
                .verify_xml("original meta", "altered globals")
                .is_err()
        );
        assert!(
            proof
                .verify_xml("altered meta", "original globals")
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn compare_three_decoded_checkpoints_and_reject_unpaired_metadata() -> Result<()> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let scratch = env::current_exe()?.with_file_name(format!("status-fixture-{unique}"));
        fs::create_dir(&scratch)?;
        let guid = "12345678-1234-1234-1234-123456789abc";
        let mut dirs = Vec::new();
        for i in 0..3 {
            let dir = scratch.join(i.to_string());
            fs::create_dir(&dir)?;
            fs::write(
                dir.join("meta.lsx"),
                format!(
                    r#"<save><region id="MetaData"><node id="MetaData"><children><node id="MetaData"><attribute id="GameID" value="{guid}"/><attribute id="GameSessionID" value="{guid}"/><attribute id="SaveTime" value="{i}"/><children><node id="GameVersions"><children><node id="GameVersion"><attribute id="Object" value="fixture"/></node></children></node></children></node></children></node></region></save>"#
                ),
            )?;
            let rows = if i == 1 {
                format!(
                    r#"<node id="STATUS"><attribute id="ID" value="TEST"/></node><node id="StatusMeta"><attribute id="ID" value="TEST"/><attribute id="Handle" value="{guid}"/></node>"#
                )
            } else {
                String::new()
            };
            fs::write(
                dir.join("Globals.lsx"),
                format!(
                    r#"<save><region id="Characters"><node id="Characters"><children><node id="CharacterFactory"><children>
                <node id="Creators"><children><node id="Creator"><attribute id="TemplateID" value="fixture"/><attribute id="Entity" value="{guid}"/></node></children></node>
                <node id="Characters"><children><node id="Character"><attribute id="CurrentTemplate" value="fixture"/><attribute id="Level" value="L"/><children><node id="StatusManager"><children>{rows}</children></node></children></node></children></node>
                </children></node></children></node></region></save>"#
                ),
            )?;
            dirs.push(dir.to_str().unwrap().to_owned());
        }
        compare(&dirs, "fixture", "TEST")?;
        let after = scratch.join("1/Globals.lsx");
        let xml = fs::read_to_string(&after)?;
        fs::write(&after, xml.replace(r#"id="StatusMeta""#, r#"id="Other""#))?;
        assert!(compare(&dirs, "fixture", "TEST").is_err());
        for dir in dirs {
            let dir = Path::new(&dir);
            fs::remove_file(dir.join("Globals.lsx"))?;
            fs::remove_file(dir.join("meta.lsx"))?;
            fs::remove_dir(dir)?;
        }
        fs::remove_dir(scratch)?;
        Ok(())
    }
}
