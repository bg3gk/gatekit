//! Qualify a live dialogue view model against a current story observation.
use super::*;
use gatekit_session::client::dialogue::Layout;

const FIXTURE: &str =
    include_str!("../../../../../sdk/examples/story-probe/fixtures/basic-level.json");

// Use both the instance resource and the current pair. A GUID alone can
// identify a different call after a reload in the same process.
pub(crate) struct Scene<'a> {
    replay: &'a Value,
    dir: PathBuf,
    log: String,
    config: Value,
    instance: Option<i32>,
}

impl<'a> Scene<'a> {
    pub(crate) fn open(root: &Path, replay: &'a Value) -> Result<Self> {
        let dir = profiles::package_settings(root, "example/story-probe")?
            .ok_or("Missing Story Probe journal")?;
        let log = journal::read(&dir, &replay["armed"])?;
        let instance = qualify(replay, &log)?;
        Ok(Self {
            replay,
            dir,
            log,
            config: serde_json::from_str(FIXTURE)?,
            instance,
        })
    }
    pub(crate) fn observe(self, m: &impl Source, base: u64, roots: &Roots) -> Result<Value> {
        let armed = &self.replay["armed"];
        let layout = Layout::for_image(text(armed, "image")?)?;
        let ids = [uuid(text(&self.config, "host")?)?, uuid(actors::VOLO)?];
        let sample = || -> Result<_> {
            let w = World::open(m, base, roots)?;
            check(
                m.label(word(&m.at(w.anchor[0], 0xd4, 4)?, 0)).as_deref()
                    == Some(text(&self.config, "campaign")?),
                "Client campaign mismatch",
            )?;
            let [Some(hero), Some(speaker)] = w.find(w.types[UUID], &ids)? else {
                return Err(error("Missing a current conversation participant"));
            };
            let view = layout.sample(&w)?;
            check(
                view.actor == hero.handle
                    && view.model.as_ref().map(|model| model.instance) == self.instance,
                "Wrong selected actor or conversation instance",
            )?;
            check(
                w.anchor == client::World::anchor(m, base, roots.client, roots.running)?,
                "Client changed during observation",
            )?;
            Ok((view, speaker.identity(), w.anchor))
        };
        let first = sample()?;
        check(
            first == sample()?,
            "Dialogue view or client changed across reads",
        )?;
        let (view, speaker, _) = first;
        let mut observation = view.evidence;
        observation["selected_hero"] = json!(true);
        observation["speaker"] = speaker;
        if let Some(model) = view.model {
            observation["model"] = json!(model);
        }
        check(
            journal::read(&self.dir, armed)? == self.log,
            "Story journal advanced during the observation",
        )?;
        let stage = &self.replay["interaction"]["stage"];
        Ok(
            json!({"stage":stage,"campaign":self.config["campaign"],"world":1,
        "journal_sha256":format!("{:x}",Sha256::digest(self.log.as_bytes())),
        "hero":self.config["host"],"speaker":actors::VOLO,"instance":self.instance,
        "resource":match stage.as_str(){Some("OrdinaryActive")=>Some(dialogs::ORDINARY),Some("OperationActive")=>Some(dialogs::SURGERY),_=>None},
        "scope":"view-model only","action_permission":false,"dialogue":observation}),
        )
    }
}

fn qualify(replay: &Value, log: &str) -> Result<Option<i32>> {
    let rehearsal = match replay["verified"].as_str() {
        Some("volo-dialog") => false,
        Some("volo-rehearsal") => true,
        _ => return Err(error("Expected a volo-dialog or volo-rehearsal replay")),
    };
    let interaction = &replay["interaction"];
    let selector = match interaction["stage"].as_str() {
        Some("Before") => 3,
        Some("OrdinaryActive") => 5,
        Some("OrdinaryEnded") => 6,
        Some("Prepared") if rehearsal => 10,
        Some("OperationActive") => 8,
        Some("OperationEnded") => 9,
        _ => return Err(error("Expected a confirmed conversation or quiet control")),
    };
    let stamp = &replay["armed"];
    check(
        stamp["build"] == player::BUILD
            && replay["generations"] == 1
            && replay["gameplay_samples"] == 1
            && replay["loading_mappings"] == json!([])
            && replay["reload_observed"] == false
            && replay["observed_shutdown"] == false,
        "Only the first confirmed mapping and world are eligible",
    )?;
    let mut lines = log.lines();
    let first: Value = serde_json::from_str(lines.next().ok_or("Missing launch")?)?;
    check(first["armed"] == *stamp, "Changed launch identity")?;
    let mut world = false;
    let mut mapped = false;
    let mut signals = Vec::new();
    let mut last = Value::Null;
    let trials = interaction["trial"].as_array().ok_or("Missing sequence")?;
    let mut n = 0;
    for (i, line) in lines.enumerate() {
        let row: Value = serde_json::from_str(line)?;
        check(
            row["generation"] == 1 && row["session"] == stamp["session"] && row["seq"] == i + 1,
            "Story generation, launch or sequence changed",
        )?;
        let o = &row["observation"];
        if !o["mappings"].is_null() {
            check(i == 0 && !mapped, "Duplicate story mapping")?;
            mapped = true;
        }
        if !o["volo_world"].is_null() {
            check(
                mapped && !world && o["volo_world"] == json!({"world":1,"campaign_matched":true}),
                "Wrong Host world",
            )?;
            world = true;
        }
        let a = &o["arrival"];
        if a.is_null() {
            continue;
        }
        check(world, "Unqualified dialogue generation")?;
        match a["phase"].as_str() {
            Some("Dialog") => {
                check(
                    a["index"] == signals.len() + 1 && a["overflow"] == false,
                    "Missing dialogue signal",
                )?;
                signals.push(a["signal"].clone());
            }
            Some("Before" | "Trial") => {
                let result = if a["phase"] == "Before" {
                    check(n == 0 && a["selector"] == 3, "Invalid quiet control")?;
                    &interaction["before"]
                } else {
                    let trial = trials.get(n).ok_or("New trial since report")?;
                    let expected = conversation::sequence(rehearsal)
                        .get(n)
                        .ok_or("Too many trials")?;
                    check(
                        trial["selector"] == *expected
                            && a["selector"] == *expected
                            && trial["completed"] == true
                            && trial["preparation"] == a["preparation"],
                        "Changed trial or preparation",
                    )?;
                    n += 1;
                    trial
                };
                check(
                    result["pair"] == a["pair"]
                        && result["dialogs"] == a["dialogs"]
                        && result["player"] == a["host"]["GetPosition"]
                        && a["completed"] == true
                        && a["error"].is_null()
                        && row["server"]["stable"] == true
                        && row["server"]["matches_loaded_sample"] == true
                        && row["server"]["status"] == 13,
                    "Observation disagrees with the current journal",
                )?;
            }
            _ => {}
        }
        last = a.clone();
    }
    check(
        world
            && n == trials.len()
            && last["selector"] == selector
            && matches!(last["phase"].as_str(), Some("Trial" | "Before"))
            && last["prior_signals"] == signals.len()
            && last["signals"] == signals.len()
            && interaction["signals"].as_array() == Some(&signals),
        "Obsolete or incomplete conversation report",
    )?;
    conversation::verify(selector, &last, &signals, rehearsal)?;
    let c = &last["pair"]["conditions"];
    check(
        c["speaker"]["GetTemplate"] == actors::GLOBALS[0].2
            && volo::RESEARCH.iter().all(|(name, id)| {
                c["flags"][*name]["object"] == volo::GLOBAL && c["flags"][*name]["id"] == *id
            }),
        "Wrong speaker template or flag scope",
    )?;
    last["dialogs"]["hero"]["SpeakerGetDialog"]["instance"]
        .as_i64()
        .map(i32::try_from)
        .transpose()
        .map_err(Into::into)
}

#[test]
#[ignore = "Read verified retail executable files in GATEKIT_BG3_BIN"]
fn stock_dialogue_names() -> Result<()> {
    use gatekit_tadpole::{analysis::disassemble, file::PeFile};
    for name in ["bg3_dx11.exe", "bg3.exe"] {
        let directory = std::env::var_os("GATEKIT_BG3_BIN").ok_or("Set GATEKIT_BG3_BIN")?;
        let path = Path::new(&directory).join(name);
        let mut file = PeFile::open(&path)?;
        verify_image(&json!({"image":name,"sha256":file.sha256()?.to_ascii_lowercase()}))?;
        let shift: u64 = if name == "bg3.exe" { 0x1050 } else { 0 };
        let target = |file: &mut PeFile, site: u64| -> Result<u64> {
            let addr = site + shift;
            let instructions = disassemble(&file.read_rva(addr, 7)?, addr);
            let lea = &instructions[0];
            check(
                lea.text.starts_with("lea "),
                "Expected a relative property reference",
            )?;
            lea.memory_reference
                .ok_or_else(|| error("Missing property reference"))
        };
        let mut properties = Vec::new();
        for (entry, label, property, offset, instruction) in [
            (
                0x141c820,
                0x141c83b,
                "SelectedCharacter",
                0,
                "mov rax,[rcx+6B8h]",
            ),
            (
                0x13d08bc,
                0x13d0915,
                "PlayerCharacterProperties",
                0,
                "mov rax,[rcx+420h]",
            ),
            (
                0x13d7da3,
                0x13d7de1,
                "ActiveDialogue",
                0,
                "mov rax,[rcx+9B0h]",
            ),
            (
                0x14e0586,
                0x14e05e4,
                "ContinueAnswer",
                0,
                "mov rax,[rcx+318h]",
            ),
            (
                0x14e00cf,
                0x14e0126,
                "DialogInstanceID",
                0,
                "mov eax,[rcx+340h]",
            ),
            (0x14e0302, 0x14e0359, "BodyText", 0, "lea rax,[rcx+0A8h]"),
            (0x14e03a3, 0x14e03fa, "Answers", 13, "mov rbx,[rcx+0F8h]"),
            (
                0x14e0b82,
                0x14e0bb8,
                "LocalHighlightedAnswer",
                0,
                "mov rax,[rcx+2E0h]",
            ),
            (
                0x14e0bfb,
                0x14e0c17,
                "ShowAnswers",
                0,
                "movzx eax,byte ptr [rcx+300h]",
            ),
            (
                0x14e2c86,
                0x14e2ce6,
                "Enabled",
                0,
                "movzx eax,byte ptr [rcx+48h]",
            ),
            (0x14e2d29, 0x14e2d80, "BodyText", 0, "lea rax,[rcx+60h]"),
            (0x14e2dca, 0x14e2e21, "AnswerIdx", 0, "mov eax,[rcx+98h]"),
            (
                0x14e2e6b,
                0x14e2ec2,
                "HighlightedByHost",
                0,
                "movzx eax,byte ptr [rcx+0B0h]",
            ),
            (0x14e2f05, 0x14e2f5c, "BoundEvent", 0, "mov eax,[rcx+0C8h]"),
        ] {
            let text = target(&mut file, label)?;
            assert_eq!(
                file.read_rva(text, property.len() + 1)?,
                format!("{property}\0").as_bytes(),
                "{name}: {property}"
            );
            let getter = target(&mut file, entry)? + offset;
            assert_eq!(
                disassemble(&file.read_rva(getter, 10)?, getter)[0].text,
                instruction,
                "{name}: {property}"
            );
            properties.push(json!({"name":property,"getter_lea":format!("{:x}",entry+shift),"label_lea":format!("{:x}",label+shift),
                "label":format!("{text:x}"),"getter":format!("{:x}",getter-offset),"read":format!("{getter:x}"),"instruction":instruction}));
        }
        let layout = Layout::for_image(name)?;
        let mut strings = Vec::new();
        for (pos, op) in [
            (0x14e0f02, "lea rbx,[rdi+98h]"),
            (0x14e0f2a, "or eax,17h"),
            (0x14e0f30, "mov word ptr [rbx+17h],1"),
            (0x14e340c, "lea rbx,[rdi+50h]"),
            (0x14e342e, "or eax,17h"),
            (0x14e3434, "mov word ptr [rbx+17h],1"),
            (0x14e3696, "cmp byte ptr [rbx+67h],0"),
            (0x14e369c, "mov rcx,[rbx+68h]"),
        ] {
            let addr = pos + shift;
            let code = disassemble(&file.read_rva(addr, 12)?, addr);
            assert_eq!(code[0].text, op, "{name}: {addr:x}");
            strings.push(json!({"rva":format!("{addr:x}"),"instruction":op}));
        }
        let mut constructors = Vec::new();
        for (class, pos, tables) in [
            ("VMLocalPlayer", 0x141c9f8, layout.player),
            ("VMCharacter", 0x13d15ba, layout.character),
            ("PlayerCharacterProperties", 0x13d7e98, layout.properties),
            ("VMDialogue", 0x14e0e44, layout.vm),
            ("Answers", 0x14e2048, layout.list),
            ("VMDialogueAnswer", 0x14e33d5, layout.answer),
        ] {
            assert_eq!(
                [target(&mut file, pos)?, target(&mut file, pos + 10)?],
                tables,
                "{name}: {pos:x}"
            );
            constructors.push(
                json!({"class":class,"lea":[format!("{:x}",pos+shift),format!("{:x}",pos+10+shift)],
                "tables":tables.map(|t|format!("{t:x}"))}),
            );
        }
        println!(
            "{}",
            json!({"image":name,"sha256":file.sha256()?.to_ascii_lowercase(),"rvas":"hex","properties":properties,"constructors":constructors,"string_access":strings,
            "registration_slots":{"VMDialogue":format!("{:x}",layout.vm_slot),"DialogInstance":format!("{:x}",layout.instance_slot),
                "VMCharacter":format!("{:x}",layout.character_slot),"VMLocalPlayer":format!("{:x}",layout.player_slot)}})
        );
    }
    Ok(())
}

#[test]
#[ignore = "Set GATEKIT_DIALOGUE_REPLAY and GATEKIT_DIALOGUE_JOURNAL to captured report and full launch JSONL"]
fn replay_boundary() -> Result<()> {
    let path = std::env::var_os("GATEKIT_DIALOGUE_REPLAY").ok_or("Missing replay")?;
    let (replay, _) = document(Path::new(&path))?;
    let path = std::env::var_os("GATEKIT_DIALOGUE_JOURNAL").ok_or("Missing journal")?;
    let input = fs::read_to_string(path)?;
    let interaction = &replay["interaction"];
    let trial = interaction["trial"]
        .as_array()
        .ok_or("Missing trials")?
        .last();
    let selector = trial.map_or(3, |t| t["selector"].as_u64().unwrap());
    let mut log = String::new();
    for line in input.lines() {
        let v: Value = serde_json::from_str(line.trim_start_matches('\u{feff}'))?;
        log.push_str(line.trim_start_matches('\u{feff}'));
        log.push('\n');
        let row = &v["observation"]["arrival"];
        if row["selector"] == selector && matches!(row["phase"].as_str(), Some("Before" | "Trial"))
        {
            break;
        }
    }
    let active = matches!(selector, 5 | 8);
    assert_eq!(qualify(&replay, &log)?.is_some(), active);
    if input.lines().count() > log.lines().count() {
        assert!(qualify(&replay, &input).is_err());
    }
    let mut changed = replay.clone();
    changed["generations"] = json!(2);
    assert!(qualify(&changed, &log).is_err());
    let mut changed = replay.clone();
    changed["armed"]["born"] = json!(0);
    assert!(qualify(&changed, &log).is_err());
    for key in ["hero", "speaker"] {
        let mut changed = replay.clone();
        let row = if let Some(last) = changed["interaction"]["trial"]
            .as_array_mut()
            .unwrap()
            .last_mut()
        {
            last
        } else {
            &mut changed["interaction"]["before"]
        };
        row["pair"]["conditions"][key]["actor"] = json!("other");
        assert!(qualify(&changed, &log).is_err());
    }
    let mut next: Value = serde_json::from_str(log.lines().last().unwrap())?;
    next["seq"] = json!(log.lines().count());
    next["generation"] = json!(2);
    next["observation"] = json!({"mappings":[]});
    assert!(qualify(&replay, &format!("{log}{next}\n")).is_err());
    Ok(())
}
