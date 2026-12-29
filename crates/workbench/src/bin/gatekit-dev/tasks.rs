//! Task headers use the same editor, revision checks and delivery cursor as cells.
use super::*;
use gatekit_session::inspector::tasks::{Key, Script, activate};
use std::time::Instant;

pub(super) struct Task<'a> {
    pub(super) source: &'a str,
    pub(super) body: &'a str,
    pub(super) script: Option<Script>,
    replace: Option<Key>,
}

impl<'a> Task<'a> {
    pub(super) fn parse(source: &'a str) -> std::result::Result<Option<Self>, String> {
        let trimmed = source.trim_start();
        let (header, body) = trimmed.split_once('\n').unwrap_or((trimmed, ""));
        let header = header.trim_end();
        let (name, args) = header
            .split_once(char::is_whitespace)
            .unwrap_or((header, ""));
        let (script, replace) = match name {
            ":task" if args.is_empty() => (None, None),
            ":task" => return Err("Put the Rust body on the line after :task".into()),
            ":replace" => (None, Some(Key::parse(args)?)),
            ":provider" | ":transform" => {
                let args = args.trim_start();
                let (owner, key) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                gatekit_packages::id(owner).map_err(|err| err.to_string())?;
                let replace = (!key.is_empty()).then(|| Key::parse(key)).transpose()?;
                let script = if name == ":provider" {
                    Script::Provider(owner.into())
                } else {
                    Script::Transform(owner.into())
                };
                (Some(script), replace)
            }
            _ => return Ok(None),
        };
        if source.len() > 16384 || body.trim().is_empty() {
            return Err(
                "Expected a task header followed by Rust on the next line, up to 16 KiB".into(),
            );
        }
        Ok(Some(Self {
            source,
            body,
            script,
            replace,
        }))
    }
}

impl Console {
    pub(super) fn submit_live(
        &mut self,
        workspace: &Path,
        request: &Value,
        obs: Value,
        prior: EventPrefix,
        send: impl FnMut(&Value) -> io::Result<Value>,
    ) -> Result<Value> {
        let source = request["source"].as_str().ok_or("Expected Rust source")?;
        let Some(task) = Task::parse(source)? else {
            return self.submit(workspace, request, obs, prior);
        };
        // Catch up existing handlers first. The task has private Wasm memory
        // and never receives the cells' copied observations or retained state.
        let mut reply = self.deliver(workspace, None, obs, prior)?;
        let epoch = reply["epoch"].as_u64().ok_or("Missing observation epoch")?;
        let session = self.session.as_mut().ok_or("Missing task compiler")?;
        let preview = request["op"] == "preview";
        let before = Instant::now();
        let compiled = session.compile_task(&task, preview);
        reply["compile_us"] = json!(before.elapsed().as_micros());
        if let Some(script) = &task.script {
            reply[script.field()] = script.owner().into();
        }
        match compiled {
            Err(error) => reply["error"] = error.into(),
            Ok(cells::Compiled { wasm, declarations }) if preview => {
                reply["value"] =
                    json!({"compiled":true, "activated":false, "wasm_bytes":wasm.len()});
                match task.script {
                    Some(Script::Provider(_)) => {
                        let exports = declarations.exports;
                        reply["value"]["export_count"] = json!(exports.len());
                        reply["value"]["exports"] = json!(&exports[..exports.len().min(16)]);
                    }
                    Some(Script::Transform(_)) => {
                        let point = &declarations.imports[0];
                        reply["value"]["operation"] = json!(point.operation);
                        reply["value"]["generation"] = json!(point.generation);
                    }
                    None => {}
                }
            }
            Ok(cells::Compiled { wasm, .. }) => {
                reply["wasm_bytes"] = json!(wasm.len());
                let start = Instant::now();
                match activate(epoch, &wasm, task.replace, task.script.as_ref(), send) {
                    Ok(row) => reply["value"] = row,
                    Err(error) => reply["error"] = error.to_string().into(),
                }
                reply["transfer_us"] = json!(start.elapsed().as_micros());
            }
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_session::inspector::tasks::{Command, Upload};

    const GUIDE: &str = concat!(
        include_str!("../../../../host/DEVELOPER.md"),
        include_str!("../../../../host/OBSERVE.md"),
        include_str!("../../../../host/INTERACTION.md"),
        include_str!("../../../../host/SCRIPT.md"),
    );

    fn examples() -> impl Iterator<Item = &'static str> {
        GUIDE
            .split_once("### Host-owned Rust tasks")
            .unwrap()
            .1
            .split("\n## ")
            .next()
            .unwrap()
            .split("~~~text\n")
            .skip(1)
            .map(|block| block.split_once("\n~~~").unwrap().0)
    }

    #[test]
    fn cli_examples_match_the_summary_and_editor_guide() {
        let commands: Vec<_> = USAGE
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| {
                assert!(GUIDE.lines().any(|example| example == line));
                parse_command(line.as_bytes()).unwrap()
            })
            .collect();
        assert_eq!(
            commands[0],
            json!({"op":"call","name":"inapi.summary","args":[]})
        );
        assert_eq!(commands[1]["op"], "rust");
        assert_eq!(commands[1]["source"], examples().next().unwrap());
        assert_eq!(
            commands[2],
            json!({"op":"call","name":"inapi.view","args":[1]})
        );
        assert_eq!(
            commands[3],
            json!({"op":"call","name":"inapi.ui.surfaces","args":[]})
        );
        assert_eq!(
            commands[4],
            json!({"op":"call","name":"inapi.ui.find","args":["GameMenu","ResumeButton","button"]})
        );
    }

    #[test]
    fn task_headers_are_explicit_and_never_replace_without_a_key() {
        for line in [
            "obs",
            ":on Drawn sequence",
            "::std::env::consts::OS",
            "let s = \":task\";",
        ] {
            assert!(Task::parse(line).unwrap().is_none());
        }
        for line in [
            ":task",
            ":task emit(1);",
            ":replace\nemit(1);",
            ":replace 7 1 2\nemit(1);",
            ":provider\nmod points {}",
            ":provider ../ledger\nmod points {}",
            ":provider guild/points 7\nmod points {}",
            ":provider guild/points 7 0\nmod points {}",
            ":provider guild/points 1 2 3\nmod points {}",
            ":provider guild/points\n   ",
            ":transform\nmod points {}",
            ":transform ../ledger\nmod points {}",
            ":transform guild/bonus 7\nmod points {}",
            ":transform guild/bonus 7 0\nmod points {}",
            ":transform guild/bonus\n   ",
        ] {
            assert!(Task::parse(line).is_err());
        }
        let task = Task::parse(":replace 9007199254740993 2\r\nemit(1);\r\n")
            .unwrap()
            .unwrap();
        assert_eq!(
            task.replace,
            Some(Key {
                id: 9007199254740993,
                generation: 2
            })
        );
        assert_eq!(task.body, "emit(1);\r\n");
        let provider = Task::parse(":provider guild/points 9007199254740993 2\r\nmod points {}")
            .unwrap()
            .unwrap();
        assert_eq!(
            provider.script,
            Some(Script::Provider("guild/points".into()))
        );
        assert_eq!(provider.replace, task.replace);
        assert!(
            Task::parse(&format!(
                "{}:provider guild/points\nmod points {{}}",
                " ".repeat(16384)
            ))
            .is_err()
        );
    }

    #[test]
    fn a_duplicate_field_cannot_turn_a_preview_into_a_submission() {
        for line in [
            r#"{"op":"preview","op":"rust","source":":task\nemit(1);"}"#,
            r#"{"op":"run-file","source":"a","source":"b"}"#,
            r#"{"op":"cancelTask","id":"1","id":"2","generation":"1"}"#,
        ] {
            assert!(parse_command(line.as_bytes()).is_err());
        }
        assert!(parse_command(br#"{"op":"tasks"}"#).is_ok());
    }

    // Run both kinds through the real transfer receiver. Only the final
    // activation receipt is synthetic. The edited module must change while
    // its declared operations and owner stay the same.
    fn check_script_edit(
        mut console: Console,
        base: &Path,
        expected: Script,
        source: &str,
        edit: &str,
        preview: &Value,
    ) -> Result<()> {
        let mut run = |source: &str, key: Option<Key>| -> Result<Vec<u8>> {
            let mut upload = Upload::default();
            let mut module = None;
            let reply = console.submit_live(
                base,
                &json!({"op":"rust","source":source}),
                json!({"epoch":7,"sequence":0,"events":[]}),
                Default::default(),
                |request| match upload.receive(2, 7, request.clone()).unwrap() {
                    Some(Command::Publish {
                        wasm,
                        replace,
                        script,
                    }) => {
                        assert_eq!(script, expected);
                        assert_eq!(replace, key);
                        assert!(module.replace(wasm).is_none());
                        Ok(json!({"status":"Pending"}))
                    }
                    None => Ok(json!(true)),
                    _ => panic!("expected script activation"),
                },
            )?;
            assert_eq!(reply["value"]["status"], "Pending", "{reply}");
            let wasm = module.unwrap();
            assert_eq!(reply["wasm_bytes"], wasm.len());
            println!("{} fixture {reply}", expected.field());
            Ok(wasm)
        };
        let first = run(source, None)?;
        assert_eq!(preview["wasm_bytes"], first.len());
        let next = run(
            edit,
            Some(Key {
                id: 9,
                generation: 3,
            }),
        )?;
        assert_ne!(first, next);
        assert_eq!(
            gatekit_packages::wasm(&first)?,
            gatekit_packages::wasm(&next)?
        );
        drop(console);
        std::fs::remove_dir(base)?;
        Ok(())
    }

    #[test]
    #[ignore = "requires packaged cells and the pinned Rust wasm32 target"]
    fn transform_preview_and_replace_use_one_import_and_a_separate_owner() -> Result<()> {
        const SOURCE: &str = include_str!("../../../../../sdk/examples/reputation/transform.txt");
        let base = std::env::current_exe()?
            .with_file_name(format!("transform-guide-{}", std::process::id()));
        std::fs::create_dir(&base)?;
        let mut console = Console::default();
        let observation = json!({"epoch":7,"sequence":0,"events":[]});
        let mut local = |op: &str, source: &str| {
            console.submit_live(
                &base,
                &json!({"op":op,"source":source}),
                observation.clone(),
                Default::default(),
                |_| panic!("unexpected transfer"),
            )
        };
        let preview = local("preview", SOURCE)?;
        assert_eq!(preview["transform"], "sample/rule");
        assert_eq!(preview["value"]["activated"], false, "{preview}");
        assert_eq!(preview["value"]["operation"], "gatekit/reputation/adjust");
        assert_eq!(preview["value"]["generation"], 1);
        let wrong_kind = SOURCE.replacen(":transform", ":provider", 1);
        assert!(local("rust", &wrong_kind)?["error"].is_string());
        let provider = include_str!("../../../../../sdk/examples/reputation/console.txt");
        let wrong_kind = provider.replacen(":provider", ":transform", 1);
        assert!(local("rust", &wrong_kind)?["error"].is_string());
        let batch = SOURCE.replacen(
            "gatekit_sdk::wasm_transform!(adjust, ADJUST, offer);",
            "fn batch(_: adjust::Snapshot) -> adjust::Offer { adjust::Offer { kind: 0, value: 0 } }
             gatekit_sdk::wasm_handler!(adjust, batch);",
            1,
        );
        let rejected = local("rust", &batch)?;
        assert_eq!(
            rejected["error"], "Expected only a wasm_transform! callback",
            "{rejected}"
        );
        let bad = "\n:transform sample/rule 3 4\nconst NAME: u32 = false;";
        assert!(
            local("rust", bad)?["error"]
                .as_str()
                .unwrap()
                .contains("cell.rs:3:")
        );

        let replacement = SOURCE
            .replacen(":transform sample/rule", ":transform sample/rule 9 3", 1)
            .replacen("checked_add(6)", "checked_add(12)", 1);
        check_script_edit(
            console,
            &base,
            Script::Transform("sample/rule".into()),
            SOURCE,
            &replacement,
            &preview["value"],
        )
    }

    #[test]
    #[ignore = "requires packaged cells and the pinned Rust wasm32 target"]
    fn provider_example_previews_exports_and_transfers_only_a_valid_run() -> Result<()> {
        const SCRIPT: &str = include_str!("../../../../../sdk/examples/reputation/console.txt");
        let base = std::env::current_exe()?
            .with_file_name(format!("provider-guide-{}", std::process::id()));
        std::fs::create_dir(&base)?;
        let mut console = Console::default();
        let observation = json!({"epoch":7,"sequence":0,"events":[]});
        let mut no_transfer = |op: &str, source: &str| {
            console.submit_live(
                &base,
                &json!({"op":op,"source":source}),
                observation.clone(),
                Default::default(),
                |_| panic!("preview or invalid source sent a provider"),
            )
        };
        let section = include_str!("../../../../../sdk/EXTENSIONS.md")
            .split_once("## Publish a summary section")
            .unwrap()
            .1
            .split("~~~text")
            .nth(1)
            .unwrap()
            .split_once("~~~")
            .unwrap()
            .0
            .trim();
        let preview = no_transfer("preview", section)?;
        let value = &preview["value"];
        assert_eq!(value["activated"], false, "{preview}");
        assert_eq!(value["export_count"], 2, "{preview}");
        for name in ["sample/guild/badges", "sample/guild/record"] {
            assert!(
                value["exports"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["operation"] == name && item["generation"] == 1),
                "{preview}"
            );
        }
        let preview = no_transfer("preview", SCRIPT)?;
        let value = &preview["value"];
        assert_eq!(value["activated"], false, "{preview}");
        assert_eq!(value["export_count"], 7);
        assert!(
            value["exports"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["operation"] == "gatekit/reputation/written"
                    && item["generation"] == 1)
        );
        let wrong_owner = SCRIPT.replacen("gatekit/reputation", "guild/points", 1);
        let rejected = no_transfer("rust", &wrong_owner)?;
        assert!(
            rejected["error"]
                .as_str()
                .unwrap()
                .contains("cannot export")
        );
        let invalid = no_transfer(
            "rust",
            "\n:provider guild/points 1 2\nconst NAME: u32 = false;",
        )?;
        assert!(
            invalid["error"].as_str().unwrap().contains("cell.rs:3:"),
            "{invalid}"
        );

        let replacement = SCRIPT
            .replacen(
                ":provider gatekit/reputation",
                ":provider gatekit/reputation 9 3",
                1,
            )
            .replacen("const INITIAL: i32 = 0;", "const INITIAL: i32 = 5;", 1);
        check_script_edit(
            console,
            &base,
            Script::Provider("gatekit/reputation".into()),
            SCRIPT,
            &replacement,
            value,
        )
    }

    #[test]
    #[ignore = "requires packaged cells and the pinned Rust wasm32 target"]
    fn live_guide_previews_compile_and_only_run_transfers_a_checked_revision() -> Result<()> {
        let base =
            std::env::current_exe()?.with_file_name(format!("task-guide-{}", std::process::id()));
        std::fs::create_dir(&base)?;
        let scripts = scripts::Scripts::new(&base)?;
        let mut console = Console::default();
        let observation = json!({"epoch":7,"sequence":0,"events":[]});
        let mut preview = |request: Value| -> Result<Value> {
            let answer = console.submit_live(
                &base,
                &request,
                observation.clone(),
                Default::default(),
                |_| panic!("preview sent a task"),
            )?;
            assert_eq!(answer["value"]["activated"], false, "{answer}");
            Ok(answer)
        };
        let mut blocks = examples();
        let first = blocks.next().unwrap();
        for example in std::iter::once(first).chain(blocks) {
            preview(json!({"op":"preview","source":example}))?;
        }
        let introduction = include_str!("../../../../../sdk/INAPI.md")
            .split_once("~~~text\n")
            .unwrap()
            .1
            .split_once("\n~~~")
            .unwrap()
            .0;
        assert!(Task::parse(introduction)?.is_some());
        preview(json!({"op":"preview","source":introduction}))?;
        let mut inspector = Inspector::new(test_identity())?;
        let operations = inspector.line("inapi.help")?;
        let mut advertised = Vec::new();
        for operation in operations.as_array().unwrap() {
            let details = inspector.line(operation["details"].as_str().unwrap())?;
            if let Some(source) = details["script"].as_str() {
                assert!(Task::parse(source)?.is_some());
                preview(json!({"op":"preview","source":source}))?;
                advertised.push(operation["name"].as_str().unwrap());
            }
        }
        for name in [
            "inapi.summary",
            "inapi.inspect",
            "inapi.view",
            "inapi.ui.surfaces",
            "inapi.ui.find",
            "inapi.ui.children",
            "inapi.ui.read",
            "inapi.ui.tabs",
            "inapi.ui.items",
            "inapi.ui.item",
            "inapi.ui.key",
            "inapi.ui.activate",
            "inapi.ui.reveal",
            "inapi.ui.move_item",
            "inapi.ui.status",
            "inapi.ui.cancel",
            "inapi.party.controlled",
            "inapi.character.health",
            "inapi.character.position",
            "inapi.character.snapshot",
            "inapi.character.watch_health",
            "inapi.world.nearby",
            "inapi.open.key",
            "inapi.character.open",
            "inapi.character.open_with",
            "inapi.open.status",
            "inapi.open.cancel",
            "inapi.combat.reactions",
            "inapi.combat.subscribe",
            "inapi.combat.next",
            "inapi.combat.unsubscribe",
            "inapi.combat.key",
            "inapi.combat.accept",
            "inapi.combat.decline",
            "inapi.combat.status",
            "inapi.combat.cancel",
        ] {
            assert!(advertised.contains(&name), "Missing example for {name}");
        }
        let path = base.join("Scripts").join("points.rs");
        let source = first.replacen(":task", ":replace 9007199254740993 2", 1);
        let saved = scripts.save(&format!("points.rs -\n{source}"))?;
        let reference = format!("points.rs {}", saved["revision"].as_str().unwrap());
        let check = preview(scripts.evaluation("preview-file", &reference)?)?;
        let panel = panel_answer(&json!({"op":"preview-file","ticket":1}), Ok(check));
        let text: Value = serde_json::from_str(panel["text"].as_str().unwrap())?;
        assert_eq!(text["op"], "preview-file");
        assert_eq!(text["value"]["compiled"], true);
        let invalid = console.submit_live(
            &base,
            &json!({"op":"preview","source":":task\nlet hero = game.party().controlled().await?;\nlet _: bool = hero.health().await?;"}),
            observation.clone(),
            Default::default(),
            |_| panic!("ill-typed preview sent a task"),
        )?;
        let diagnostic = invalid["error"].as_str().unwrap();
        assert!(diagnostic.contains("cell.rs:3:"), "{diagnostic}");
        assert!(diagnostic.contains("Health"), "{diagnostic}");
        let history = json!({"op":"rust","source":":history"});
        let before = console.submit(&base, &history, observation.clone(), Default::default())?;
        assert_eq!(before["value"], json!([]));
        // A failed Run must stop before upload, even with a warm preview cache.
        let invalid_runs = [
            (
                "let _ = game.open_wait(game.open_key().await?).await?;",
                "OpenTicket",
            ),
            (
                "let _ = hero.open(hero.position().await?).await?;",
                "Target",
            ),
            (
                "let _ = game.world().nearby(hero.position().await?, false).await?;",
                "f32",
            ),
            (
                "let _ = game.combat().wait(game.combat().key().await?).await?;",
                "ReactionTicket",
            ),
            (
                "let _ = game.ui().wait(game.ui().key().await?).await?;",
                "ActivationTicket",
            ),
            (
                "let _ = game.ui().reveal(UiKey { generation: 1, id: 2, player: 0 }, *hero, game.ui().key().await?).await?;",
                "UiItemKey",
            ),
            (
                "let _ = game.ui().move_item(UiKey { generation: 1, id: 2, player: 0 }, 7, 16, 1, *hero, game.ui().key().await?).await?;",
                "UiItemKey",
            ),
            (
                "let _ = game.combat().reactions().await?[0].accept_with(game.open_key().await?).await?;",
                "ReactionKey",
            ),
        ];
        for (line, expected) in invalid_runs {
            let source = format!(":task\nlet hero = game.party().controlled().await?;\n{line}");
            let rejected = console.submit_live(
                &base,
                &json!({"op":"rust","source":source}),
                observation.clone(),
                Default::default(),
                |_| panic!("ill-typed action sent a task"),
            )?;
            let message = rejected["error"].as_str().unwrap();
            assert!(
                message.contains("cell.rs:3:") && message.contains(expected),
                "{message}"
            );
        }
        let mut upload = Upload::default();
        let result = console.submit_live(
            &base,
            &scripts.evaluation("run-file", &reference)?,
            observation.clone(),
            Default::default(),
            |request| match upload.receive(2, 7, request.clone()).unwrap() {
                Some(Command::Start { wasm, replace }) => {
                    assert_eq!(&wasm[..4], b"\0asm");
                    assert_eq!(
                        replace,
                        Some(Key {
                            id: 9007199254740993,
                            generation: 2
                        })
                    );
                    Ok(json!({"status":"Preparing"}))
                }
                None => Ok(json!(true)),
                _ => panic!("unexpected control"),
            },
        )?;
        assert_eq!(result["value"]["status"], "Preparing", "{result}");
        assert_eq!(result["wasm_bytes"], text["value"]["wasm_bytes"]);
        let after = console.submit(&base, &history, observation, Default::default())?;
        let history = after["value"].as_array().unwrap();
        assert_eq!(history.len(), invalid_runs.len() + 1);
        assert!(
            history[..invalid_runs.len()]
                .iter()
                .all(|row| row["ok"] == false)
        );
        assert_eq!(history[invalid_runs.len()]["source"], source);
        assert_eq!(std::fs::read_to_string(&path)?, source);
        std::fs::write(&path, first)?;
        assert!(scripts.evaluation("run-file", &reference).is_err());
        drop(console);
        drop(scripts);
        std::fs::remove_file(path)?;
        std::fs::remove_dir(base.join("Scripts"))?;
        std::fs::remove_dir(base)?;
        Ok(())
    }
}
