//! Exercise the distributed catalog through both the CLI and the read API.
use gatekit_candlekeep::{PortableSummary, Result, Store};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
    time::Instant,
};

fn run(db: &Path, args: &[&str]) -> String {
    run_cli(Path::new(env!("CARGO_BIN_EXE_candlekeep")), db, args)
}

fn run_cli(executable: &Path, db: &Path, args: &[&str]) -> String {
    let start = Instant::now();
    let output = Command::new(executable)
        .current_dir(db.parent().unwrap())
        .env("PATH", "")
        .arg("--db")
        .arg(db)
        .arg("--json")
        .args(args)
        .output()
        .expect("run Candlekeep");
    let elapsed = start.elapsed();
    assert!(
        output.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!("{} {elapsed:?}", args[0]);
    String::from_utf8(output.stdout).unwrap()
}

fn fixture(case: &str) -> (PathBuf, PathBuf) {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/catalog.jsonl");
    let path = env::current_exe()
        .unwrap()
        .with_file_name(format!("ck-{case}-{}", process::id()));
    fs::create_dir(&path).unwrap();
    (source, path.join("reader.sqlite"))
}

#[test]
fn shared_catalog_restores_without_images_or_indexes_and_keeps_local_edits() {
    let (source, db) = fixture("reader");
    let input = fs::read_to_string(&source).unwrap();
    let import = ["import-portable", source.to_str().unwrap()];
    let report = run(&db, &import);
    eprintln!("restore: {report}");
    assert_eq!(report.trim(), input.lines().last().unwrap());
    assert_eq!(
        run(&db, &["check-shared", source.to_str().unwrap()]),
        report
    );
    let mut repeated = Vec::new();
    for _ in 0..2 {
        repeated.push(run(&db, &["resolve", "SDL2::SDL_PollEvent"]));
    }
    assert_eq!(repeated[0], repeated[1]);
    assert!(repeated[0].contains("ck:91"));
    for (id, name) in [
        ("ck:26", "ecl::SavegameManager::m_ptr"),
        ("ck:186", "Story.DIV.Call"),
        ("ck:205", "Osiris.QueryNodeCall"),
        ("ck:228", "UI.VMDialogueAnswer.BodyText.Getter"),
    ] {
        assert!(run(&db, &["show", id]).contains(name));
    }
    let old = "6fa3cd43e1ade63c49d7ab9d82231f6e60ff5fc906db62c1be76cd926f37af00";
    assert!(run(&db, &["at", old, "100694088"]).contains("ck:26"));
    let pause = run(
        &db,
        &[
            "receipt",
            "ui.pause-menu.screen-observation",
            "dx11-2836-return",
        ],
    );
    assert!(pause.contains(r#""operation":"read","status":"verified""#));
    assert!(pause.contains(r#""operation":"action","status":"candidate""#));
    assert!(
        run(&db, &["subjects", "Pause menu screen"]).contains("ui.pause-menu.screen-observation")
    );
    assert!(!db.with_added_extension("indexes.sqlite").exists());
    assert_eq!(run(&db, &import), report);
    assert_eq!(run(&db, &["export-portable"]), input);

    let reader = Store::open_read_only(&db).unwrap();
    verify_evidence(&reader).unwrap();
    let summary: PortableSummary = serde_json::from_str(&report).unwrap();
    let unrelated = reader.show("ck:91").unwrap().bindings[0].location.clone();
    let batch = || {
        reader
            .at_many_with_revision(std::slice::from_ref(&unrelated))
            .unwrap()
    };
    let (revision, matches) = batch();
    assert_eq!(revision, summary.revision);
    assert_eq!(matches[0], reader.at(&unrelated).unwrap());

    let local = "Local observation of the dialogue answer";
    run(&db, &["note", "ck:228", local, "--author", "fixture"]);
    // The catalog advances even when none of the requested names changed.
    assert_eq!(batch(), (revision + 1, matches));
    drop(reader);
    let before = run(&db, &["export-portable"]);
    run(&db, &["note", "ck:228", local, "--author", "fixture"]);
    run(&db, &import);
    let after = run(&db, &["export-portable"]);
    assert_eq!(before, after);
    run(&db, &["note", "ck:228", local, "--author", "observer"]);
    let symbol = Store::open_read_only(&db).unwrap().show("ck:228").unwrap();
    assert_eq!(symbol.notes.iter().filter(|n| n.text == local).count(), 2);
    eprintln!("catalog {} bytes", fs::metadata(&db).unwrap().len());
    cleanup(&db);
}

fn cleanup(db: &Path) {
    fs::remove_file(db).unwrap();
    for name in ["reader.sqlite-shm", "reader.sqlite-wal"] {
        let file = db.with_file_name(name);
        if file.try_exists().unwrap() {
            fs::remove_file(file).unwrap();
        }
    }
    fs::remove_dir(db.parent().unwrap()).unwrap();
}

#[test]
#[ignore = "requires BG3_BIN for the corresponding SDL2 and Osiris images"]
fn selected_images_restore_independent_indexes() {
    let bin = PathBuf::from(env::var_os("BG3_BIN").unwrap());
    let (source, db) = fixture("index");
    let (source, executable) = match env::var_os("GATEKIT_INSTALLED_TOOLS") {
        Some(dir) => {
            let dir = fs::canonicalize(dir).unwrap();
            (dir.join("data/catalog.jsonl"), dir.join("candlekeep.exe"))
        }
        None => (source, PathBuf::from(env!("CARGO_BIN_EXE_candlekeep"))),
    };
    let run = |db: &Path, args: &[&str]| run_cli(&executable, db, args);
    let cache = db.with_added_extension("indexes.sqlite");
    let input = fs::read_to_string(&source).unwrap();
    let first = run(&db, &["import-portable", source.to_str().unwrap()]);
    eprintln!("restore: {first}");
    let resolve = run(&db, &["show", "ck:205"]);
    let mut total = 0;
    for pass in ["cold", "reused", "recovered"] {
        for file in ["SDL2.dll", "Osiris.dll"] {
            let image = bin.join(file);
            let result = run(&db, &["select-image", image.to_str().unwrap()]);
            assert!(result.contains(&format!(r#""reused":{}"#, pass == "reused")));
            eprintln!("{pass} {result}");
        }
        assert_eq!(run(&db, &["show", "ck:205"]), resolve);
        assert_eq!(run(&db, &["export-portable"]), input);
        let size = fs::metadata(&cache).unwrap().len();
        if total == 0 {
            total = size;
        }
        assert_eq!(size, total);
        if pass != "cold" {
            fs::remove_file(&cache).unwrap();
        }
    }
    eprintln!("index {total} bytes");
    assert!(!cache.exists());
    assert_eq!(run(&db, &["show", "ck:205"]), resolve);
    cleanup(&db);
}

fn verify_evidence(store: &Store) -> Result<()> {
    let images = store.images()?;
    for image in images
        .iter()
        .filter(|i| i.product == "bg3" && matches!(i.variant.as_str(), "dx11" | "vulkan"))
    {
        let one = |name: &str| -> Result<_> {
            let mut found = store.resolve(name, Some(&image.sha256))?;
            assert_eq!(found.len(), 1, "{name} {}", image.name);
            let symbol = found.pop().unwrap();
            assert_eq!(symbol.bindings.len(), 1, "{name} {}", image.name);
            Ok(symbol)
        };
        let startup = store.resolve("ecl::EocClient::Load::StartupChoice", Some(&image.sha256))?;
        assert_eq!(!startup.is_empty(), image.build == "27290467");
        let vk = image.variant == "vulkan";
        match image.build.as_str() {
            "25605617" => {
                let clear = one("UI.MainCanvas.ClearStore")?;
                let binding = &clear.bindings[0];
                assert_eq!(binding.method, "reviewed");
                assert!(
                    binding
                        .observations
                        .iter()
                        .any(|o| o.text.contains("Vulkan static pair only"))
                );
                for (name, present) in [
                    ("Vulkan.Present.SampledReturn", vk),
                    ("UI.MainCanvas.AfterClear", !vk),
                ] {
                    assert_eq!(
                        !store.resolve(name, Some(&image.sha256))?.is_empty(),
                        present
                    );
                }
            }
            "27290467" => {
                // The two names describe different parts of the same entry.
                // A lookup must preserve both interpretations on each renderer.
                let preview = one("ResetPreviewBufferAndSubmitRequest")?;
                let location = &preview.bindings[0].location;
                assert_eq!(location.rva, if vk { 0x17d5c90 } else { 0x17d4c20 });
                let matches = store.at(location)?;
                assert!(matches.iter().any(|s| s.id == preview.id));
                assert!(
                    matches
                        .iter()
                        .any(|s| s.id == "ck:336" && s.id != preview.id)
                );
                let accessor = one("Localization.ResolveMoveController")?;
                let pool = one("Localization.TranslatedStringRepository")?;
                // Tadpole observed mov rcx,[rip+disp32] at entry + 6.
                // Resolve its reference independently of the data binding.
                let (entry, displacement) = if vk {
                    (0x0429_53f0, 0x0204_0673)
                } else {
                    (0x0425_eb80, 0x01de_d733)
                };
                assert_eq!(accessor.bindings[0].location.rva, entry);
                assert_eq!(pool.bindings[0].location.rva, entry + 6 + 7 + displacement);
                assert_eq!(
                    accessor.bindings[0].method,
                    if vk { "matched" } else { "observed" }
                );
                assert_eq!(
                    pool.bindings[0].method,
                    if vk { "reviewed" } else { "observed" }
                );
                assert!(
                    pool.notes
                        .iter()
                        .any(|n| n.text.contains("combined result only"))
                );
                for (name, evidence) in [
                    ("Story.DIV.Call", "SetFlag command"),
                    ("Story.DIV.Query", "GetHasDefaultDialog"),
                    ("Story.DIV.QueryTable", "GetDistanceTo"),
                    (
                        "ecl::EquipmentVisualsComponent::ClientTypeIdSlot",
                        "0x88-byte values",
                    ),
                    (
                        "eoc::unsheath::StateComponent::ClientTypeIdSlot",
                        "3, 1, 2, 1, 3",
                    ),
                    (
                        "ecl::dialog::DialogInstanceComponent::ClientTypeIdSlot",
                        "ID 222",
                    ),
                    ("UI.VMDialogueAnswer.BodyText.Getter", "Nautiloid nursery"),
                ] {
                    assert!(
                        one(name)?.notes.iter().any(|n| n.text.contains(evidence)),
                        "{name}"
                    );
                }
                let mut locations = std::collections::BTreeSet::new();
                for (owner, fields) in [
                    (
                        "VMLocalPlayer",
                        &[
                            "SelectedCharacter",
                            "IsLocalPlayer",
                            "IsHost",
                            "PeerId",
                            "PlayerId",
                            "UserId",
                            "IsControllerCursorActive",
                        ][..],
                    ),
                    ("VMCharacter", &["PlayerCharacterProperties"]),
                    (
                        "PlayerCharacterProperties",
                        &["ActiveDialogue", "OwnerUserID", "IsListening"],
                    ),
                    (
                        "VMDialogue",
                        &[
                            "ContinueAnswer",
                            "DialogInstanceID",
                            "DialogueCharacter",
                            "Layout",
                            "BodyText",
                            "Answers",
                            "LocalHighlightedAnswer",
                            "ShowAnswers",
                        ],
                    ),
                    ("Answers", &[]),
                    (
                        "VMDialogueAnswer",
                        &[
                            "Enabled",
                            "BodyText",
                            "AnswerIdx",
                            "HighlightedByHost",
                            "BoundEvent",
                        ],
                    ),
                ] {
                    let tables = ["PrimaryTable", "SecondaryTable"].map(String::from);
                    for member in tables
                        .into_iter()
                        .chain(fields.iter().map(|field| format!("{field}.Getter")))
                    {
                        let symbol = one(&format!("UI.{owner}.{member}"))?;
                        assert!(locations.insert(symbol.bindings[0].location.rva));
                    }
                }
                for name in [
                    "Input.ManagerSlot",
                    "Input.ModeSwitch",
                    "Input.UI.PlayersSlot",
                    "Input.Mode.SetSwitch",
                    "Input.Mode.ClearSwitch",
                    "Input.UI.SelectorCompare",
                    "Input.UI.SlotExtend",
                ] {
                    let symbol = one(name)?;
                    let binding = &symbol.bindings[0];
                    assert_eq!(binding.method, "reviewed");
                    assert!(!binding.observations.is_empty());
                    assert!(locations.insert(binding.location.rva));
                }
            }
            _ => {}
        }
    }
    let mut module = None;
    for (name, rva) in [
        ("Osiris.DIV.QueryReturn", 0x54624),
        ("Osiris.QueryNodeCall", 0x54975),
        ("Osiris.QueryNodeDispatch", 0x543b0),
        ("Osiris.DefinitionNodeApply", 0x58140),
    ] {
        let symbols = store.resolve(name, None)?;
        assert_eq!(symbols.len(), 1);
        let [binding] = symbols[0].bindings.as_slice() else {
            panic!("Missing shared DLL binding for {name}")
        };
        assert_eq!(binding.location.rva, rva);
        let digest = &binding.location.image_sha256;
        assert_eq!(module.get_or_insert_with(|| digest.clone()), digest);
    }
    Ok(())
}

#[test]
fn reports_keep_their_targets_and_do_not_grant_action_access() -> Result<()> {
    use gatekit_candlekeep::research::{Operation, Origin};
    const COMBAT: &str = "bg3.story.combat";
    const EXIT: &str = "bg3.diagnostics.process-exit";
    const EQUIPMENT: &str = "bg3.equipment.cinematic.ranged-main-hand";
    let input = fs::File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("data/catalog.jsonl"))?;
    let db = Store::from_portable(std::io::BufReader::new(input))?;
    let snapshot = db.research_snapshot(&[COMBAT, EXIT, EQUIPMENT])?;
    assert_eq!(db.at_many_with_revision(&[])?, (snapshot.revision, vec![]));
    let observation = |id: &str, key: &str| snapshot.observation(id, key).unwrap();
    let mapping = observation(COMBAT, "combat-signatures");
    let repeat = observation(COMBAT, "combat-signatures-repeat");
    assert_ne!(mapping.source_sha256, repeat.source_sha256);
    assert_eq!(mapping.target, repeat.target);
    assert_eq!(mapping.target.as_ref().unwrap().renderer, "dx11");
    let failure = observation(EQUIPMENT, "desired-state-release-failure");
    let review = observation(EQUIPMENT, "desired-state-neighbours");
    assert_eq!(review.origin, Origin::Lead);
    assert_eq!(failure.target, review.target);
    let dx = observation(EQUIPMENT, "private-model-dx11");
    let vk = observation(EQUIPMENT, "private-model-vulkan");
    assert_eq!(vk.target, failure.target);
    assert_ne!(dx.target, vk.target);
    for (id, sample) in [
        (COMBAT, mapping),
        (EXIT, observation(EXIT, "exit-cleanup-uncertain")),
        (EQUIPMENT, failure),
        (EQUIPMENT, dx),
        (EQUIPMENT, vk),
    ] {
        let target = sample.target.as_ref().unwrap();
        assert!(snapshot.current(id, target, Operation::Action).is_none());
        assert!(snapshot.verified_read(id, &sample.key).is_none());
    }
    Ok(())
}

#[test]
fn private_save_reviews_keep_their_scope_and_navigation_links_grant_no_access() -> Result<()> {
    use gatekit_candlekeep::research::{Fact, Operation, Origin, Status};
    const SAVE: &str = "bg3.save.meta.module-short-desc";
    const NAV: &str = "bg3.ui.main-menu.declarative.open-save-list";
    let file = fs::File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("data/catalog.jsonl"))?;
    let store = Store::from_portable(std::io::BufReader::new(file))?;
    let snapshot = store.research_snapshot(&[SAVE, NAV])?;
    let mut renderers = std::collections::BTreeSet::new();
    for entry in store.findings(SAVE)? {
        let Fact::Observation(observation) = entry.finding.fact else {
            continue;
        };
        assert_eq!(observation.origin, Origin::Private);
        let receipt = observation.receipt.as_ref().unwrap();
        assert!(receipt.body.is_none() && receipt.body_sha256.is_some());
        let target = observation.target.as_ref().unwrap();
        let current = snapshot.current(SAVE, target, Operation::Read).unwrap();
        let expected = if target.renderer == "dx11" {
            Status::Stale
        } else {
            Status::Verified
        };
        assert_eq!(current.status, expected);
        assert!(snapshot.current(SAVE, target, Operation::Action).is_none());
        renderers.insert(target.renderer.clone());
    }
    assert!(renderers.contains("dx11") && renderers.contains("vulkan"));
    let mut count = 0;
    for entry in store.findings(NAV)? {
        let Fact::Observation(observation) = entry.finding.fact else {
            continue;
        };
        assert_eq!(observation.origin, Origin::Reference);
        let receipt = observation.receipt.as_ref().unwrap();
        assert!(receipt.body.is_none() && receipt.body_sha256.is_none());
        assert!(store.receipt(NAV, &receipt.key)?.reviews.is_empty());
        assert!(snapshot.verified_read(NAV, &observation.key).is_none());
        count += 1;
    }
    assert!(count >= 2);
    Ok(())
}

#[test]
#[ignore = "requires the owner's CANDLEKEEP_PRIVATE_RECEIPTS file"]
fn owner_can_verify_save_evidence_offline_without_disclosing_the_records() -> Result<()> {
    use gatekit_candlekeep::research::{Fact, Origin};
    const SUBJECT: &str = "bg3.save.meta.module-short-desc";
    let owner = env::var("CANDLEKEEP_PRIVATE_RECEIPTS")?;
    let (source, db) = fixture("private");
    run(&db, &["import-portable", source.to_str().unwrap()]);
    let entries = Store::open_read_only(&db)?.findings(SUBJECT)?;
    let mut count = 0;
    for entry in entries {
        let Fact::Observation(obs) = entry.finding.fact else {
            continue;
        };
        if obs.origin != Origin::Private {
            continue;
        }
        let receipt = obs.receipt.ok_or("missing private receipt reference")?;
        let result = process::Command::new(env!("CARGO_BIN_EXE_candlekeep"))
            .arg("--db")
            .arg(&db)
            .args(["receipt", SUBJECT, &receipt.key, "--check-private", &owner])
            .output()?;
        assert!(result.status.success() && result.stderr.is_empty());
        let report: serde_json::Value = serde_json::from_slice(&result.stdout)?;
        assert!(report.as_object().is_some_and(|fields| fields.len() == 3));
        assert!(
            report["private_receipt_verified"] == true
                && report["observation_sha256"] == entry.digest
        );
        assert!(report["bytes"].as_u64().is_some_and(|n| n > 0));
        count += 1;
    }
    assert!(count > 0);
    eprintln!("{count} private save receipts matched");
    cleanup(&db);
    Ok(())
}

#[test]
fn toolkit_traces_retain_adjacent_calls_and_returns_as_unqualified_leads() -> Result<()> {
    use gatekit_candlekeep::research::{Fact, Origin};
    let input = fs::File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("data/catalog.jsonl"))?;
    let db = Store::from_portable(std::io::BufReader::new(input))?;
    for name in ["GetTemplate", "IntegerSum"] {
        let id = format!("osiris.editor.query.{name}");
        let entries = db.findings(&id)?;
        let observation = entries
            .iter()
            .find_map(|entry| match &entry.finding.fact {
                Fact::Observation(record) if record.origin == Origin::Lead => Some(record),
                _ => None,
            })
            .ok_or("missing editor lead")?;
        let mut lines = observation.summary.lines();
        assert!(
            lines
                .next()
                .unwrap()
                .starts_with(&format!("exec [DIV query] {name}("))
        );
        assert!(
            lines
                .next()
                .unwrap()
                .trim_start()
                .starts_with(&format!("Query returns: {name}("))
        );
        assert!(lines.next().is_none());
        assert!(observation.target.is_none());
        assert!(
            db.research_snapshot(&[&id])?
                .verified_read(&id, &observation.key)
                .is_none()
        );
    }
    Ok(())
}
