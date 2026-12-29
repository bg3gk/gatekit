//! Compile catalog scripts under the same memory and fuel limits as live tasks.
use super::*;
use sdk::inapi::{
    ACCEPT, ANSWER_UNKNOWN_COST, COST_UNKNOWN, DECLINE, INAPI_COMBAT_WAIT, NO, Operation,
    REACTION_ACCEPT, REACTION_CONFIRMED, REACTION_DECLINE, ReactionEvent, ReactionKey,
    ReactionOffer, ReactionRequest, ReactionStatus, ReactionTicket, UNKNOWN, YES,
};
use std::{
    io::Write,
    path::PathBuf,
    process::{Command as Compiler, Stdio},
};

pub(super) fn compile_example(op: Operation) -> Vec<u8> {
    compile_script(op.name, op.script.unwrap())
}

fn compile_script(name: &str, script: &str) -> Vec<u8> {
    let library =
        PathBuf::from(std::env::var_os("GATEKIT_CELL_LIB").expect("Set GATEKIT_CELL_LIB"));
    // rustc replaces extensions for intermediate objects. Dotted operation
    // names otherwise collide when catalog examples compile concurrently.
    let path = std::env::current_exe().unwrap().with_file_name(format!(
        "{}-{}.wasm",
        name.replace('.', "_"),
        std::process::id()
    ));
    assert!(!path.exists());
    let mut child = Compiler::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args([
            "--target=wasm32-unknown-unknown",
            "--edition=2024",
            "--crate-type=cdylib",
            "-Copt-level=1",
            "-Coverflow-checks=yes",
            "-Cpanic=abort",
            "-Cstrip=debuginfo",
        ])
        .arg("-L")
        .arg(&library)
        .arg("--extern")
        .arg(format!(
            "gatekit_cell={}",
            library.join("libgatekit_cell.rlib").display()
        ))
        .arg("-o")
        .arg(&path)
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let script = script.strip_prefix(":task\n").unwrap();
    write!(
        child.stdin.take().unwrap(),
        r#"use gatekit_cell::{{Value, task::*}};
async fn run(_:Value) -> Result<(), String> {{
    let game=game();
    {script}
    Ok(())
}}
#[unsafe(no_mangle)]
pub extern "C" fn gatekit_task(len: i32) -> i32 {{ poll(len, run) }}"#
    )
    .unwrap();
    assert!(child.wait().unwrap().success());
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    bytes
}

// Feed synthetic Host replies to the actual script. Every poll must yield
// the expected operation, including during an incomplete Ask publication.
struct Script(wasm::Task);

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn input_catalog_scripts_enter_the_task_transport() {
    let mut scripts = std::collections::BTreeSet::new();
    for &op in sdk::inapi::OPERATIONS
        .iter()
        .filter(|op| op.name.starts_with("inapi.input."))
    {
        if !scripts.insert(op.script.expect("missing input task")) {
            continue;
        }
        let code = compile_example(op);
        let mut script = Script(wasm::Task::load(&code).unwrap());
        let first = script.poll(Resume::Event(json!({"event":"Start"})));
        assert!(
            matches!(first, Step::Inapi {args: (key, _), ..} if inapi::input_operation(key)),
            "{}",
            op.name
        );
    }
    assert!(!scripts.is_empty());
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn input_guide_task_keeps_the_watch_and_checks_delivery_separately() {
    use sdk::inapi::{Key, KeyTicket, KeyboardRequest, KeyboardState, KeyboardWatch};
    let guide = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdk/INAPI.md"));
    let script = guide
        .split_once("## Observe a key in a Rust task")
        .unwrap()
        .1
        .split_once("~~~text")
        .unwrap()
        .1
        .split_once("~~~")
        .unwrap()
        .0
        .trim()
        .replace("\r\n", "\n");
    let code = compile_script("input-guide", &script);
    let mut task = Script(wasm::Task::load(&code).unwrap());
    let watch = KeyboardWatch { id: u64::MAX };
    let ticket = KeyTicket { id: HERO.instance };
    let mut row = KeyboardState {
        session: u64::MAX,
        world: 0,
        device: HERO.instance,
        revision: 1,
        local: 0,
        page: 2,
        surface: [0; 64],
        focus: 0,
    };
    row.surface[..8].copy_from_slice(b"LoadGame");
    let start = task.poll(Resume::Event(json!({"event":"Start","world":"0"})));
    assert!(
        matches!(start, Step::Inapi {args:(sdk::INAPI_KEYBOARD_WATCH, input), ..} if input.is_empty())
    );
    let next = |step| matches!(step, Step::Inapi {args:(sdk::INAPI_KEYBOARD_NEXT, input), ..} if KeyboardWatch::decode(&input) == Some(watch));
    assert!(next(
        task.poll(reply(sdk::INAPI_KEYBOARD_WATCH, encode(Ok(watch))))
    ));
    let press = task.poll(reply(sdk::INAPI_KEYBOARD_NEXT, encode(Ok(row))));
    assert!(
        matches!(press, Step::Inapi {args:(sdk::INAPI_KEYBOARD_SUBMIT, input), ..}
        if KeyboardRequest::decode(&input).and_then(KeyboardRequest::parse) == Some((row, vec![Key::Escape], false)))
    );
    assert!(next(
        task.poll(reply(sdk::INAPI_KEYBOARD_SUBMIT, encode(Ok(ticket))))
    ));
    row.revision += 1;
    let status = task.poll(reply(sdk::INAPI_KEYBOARD_NEXT, encode(Ok(row))));
    assert!(
        matches!(status, Step::Inapi {args:(sdk::INAPI_KEYBOARD_STATUS, input), ..} if KeyTicket::decode(&input) == Some(ticket))
    );
    let read = task.poll(reply(sdk::INAPI_KEYBOARD_STATUS, vec![0, 1, 0]));
    assert!(
        matches!(read, Step::Inapi {args:(sdk::INAPI_KEYBOARD_READ, input), output} if input.is_empty() && output == "Released LoadGame")
    );
    row.surface[..8].copy_from_slice(b"MainMenu");
    row.page = 1;
    row.revision += 1;
    let stop = task.poll(reply(sdk::INAPI_KEYBOARD_READ, encode(Ok(row))));
    assert!(
        matches!(stop, Step::Inapi {args:(sdk::INAPI_KEYBOARD_STOP, input), output} if KeyboardWatch::decode(&input) == Some(watch) && output == "MainMenu")
    );
    assert!(matches!(
        task.poll(reply(sdk::INAPI_KEYBOARD_STOP, encode(Ok(watch)))),
        Step::Done { .. }
    ));
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_model_read_keeps_the_original_address_after_a_full_page() {
    use sdk::inapi::{
        UI_ITEM, UI_MAX_ITEMS, UiBatch, UiItem, UiItemKey, UiItemScope, UiItemSource, UiItemVisual,
        UiItems, UiKey, UiNode, UiQuery, encode_ui,
    };
    fn query(step: Step) -> UiQuery {
        let Step::Inapi {
            args: (sdk::INAPI_UI, bytes),
            ..
        } = step
        else {
            panic!("expected UI read");
        };
        UiQuery::decode(&bytes).unwrap()
    }
    let code = compile_example(UI_ITEM);
    let mut script = Script(wasm::Task::load(&code).unwrap());
    let search = query(script.poll(Resume::Event(json!({"event":"Start"}))));
    let UiQuery::Find(ref filter) = search else {
        panic!("expected owner search");
    };
    let owner = UiKey {
        generation: u64::MAX,
        id: 9_007_199_254_740_993,
        player: 0,
    };
    let mut batch = UiBatch {
        revision: 1,
        queue_micros: 0,
        ui_micros: 1,
        complete: true,
        next: None,
        items: None,
        slot: None,
        nodes: vec![UiNode {
            key: owner,
            name: Some(filter.name().to_owned()),
            role: Some("list".into()),
            type_name: None,
            parent: Some(2),
            children: Some(1),
            visible: Some(true),
            enabled: None,
            visibility: None,
            tab: None,
            field: None,
        }],
    };
    let request = query(script.poll(reply(sdk::INAPI_UI, encode_ui(&search, Ok(batch.clone())))));
    assert_eq!(
        request,
        UiQuery::Items {
            owner,
            generation: 0,
            offset: 0
        }
    );
    let generation = owner.id + 1;
    let mut page = UiItems {
        owner,
        generation,
        source: UiItemSource::Inventory,
        scope: UiItemScope::Source,
        total: Some(UI_MAX_ITEMS as u32 + 1),
        rows: (0..UI_MAX_ITEMS as u32)
            .map(|index| UiItem {
                key: UiItemKey {
                    owner,
                    generation,
                    index,
                    uuid: (u128::MAX - index as u128).to_be_bytes(),
                },
                slot: Some(index + 1),
                count: 4,
                visual: UiItemVisual::Unrealized,
                viewport: sdk::inapi::UiViewport::Unknown,
            })
            .collect(),
    };
    batch.nodes.clear();
    batch.revision += 1;
    batch.complete = false;
    batch.next = Some(UI_MAX_ITEMS as u32);
    batch.items = Some(page.clone());
    let exact = query(script.poll(reply(sdk::INAPI_UI, encode_ui(&request, Ok(batch.clone())))));
    assert_eq!(
        exact,
        UiQuery::Item {
            key: page.rows[0].key
        }
    );
    page.rows.truncate(1);
    page.rows[0].visual = UiItemVisual::Present(Some(u64::MAX));
    batch.revision += 1;
    batch.complete = true;
    batch.next = None;
    batch.items = Some(page);
    let end = script.poll(reply(sdk::INAPI_UI, encode_ui(&exact, Ok(batch))));
    assert!(
        matches!(end, Step::Done {output} if output.contains("Present") && output.contains(&u64::MAX.to_string()))
    );
}

fn start_ui_action(code: &[u8]) -> (Script, Step) {
    let hero = Controlled {
        world: HERO.world,
        player: 1,
        instance: HERO.instance,
        uuid: HERO.uuid,
        revision: 1,
        age_micros: 0,
    };
    let mut script = Script(wasm::Task::load(code).unwrap());
    let first = script.poll(Resume::Event(json!({"event":"Start"})));
    assert!(
        matches!(first, Step::Inapi {args:(sdk::INAPI_PARTY_CONTROLLED,input), ..} if input.is_empty())
    );
    let next = script.poll(reply(sdk::INAPI_PARTY_CONTROLLED, encode(Ok(hero))));
    (script, next)
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_activation_waits_on_the_ticket_from_a_unique_visual() {
    use sdk::inapi::{UI_ACTIVATE, UiBatch, UiFind, UiKey, UiNode, UiQuery, encode_ui};
    let code = compile_example(UI_ACTIVATE);
    let button = UiKey {
        generation: u64::MAX,
        id: 9_007_199_254_740_993,
        player: 0,
    };
    let query = UiQuery::Find(UiFind::new("GameMenu", "ResumeButton", "button").unwrap());
    for complete in [false, true] {
        let (mut script, find) = start_ui_action(&code);
        assert!(
            matches!(find, Step::Inapi {args:(sdk::INAPI_UI,input), ..} if UiQuery::decode(&input).as_ref() == Some(&query))
        );
        let batch = UiBatch {
            revision: 1,
            queue_micros: 14,
            ui_micros: 5,
            complete,
            next: None,
            items: None,
            slot: None,
            nodes: vec![UiNode {
                tab: None,
                field: None,
                key: button,
                parent: Some(2),
                name: Some("ResumeButton".into()),
                role: Some("button".into()),
                type_name: None,
                visibility: None,
                visible: Some(true),
                enabled: Some(true),
                children: Some(0),
            }],
        };
        let reserve = script.poll(reply(sdk::INAPI_UI, encode_ui(&query, Ok(batch))));
        if !complete {
            assert!(matches!(reserve, Step::Error { .. }));
            continue;
        }
        finish_ui_action(script, reserve, button, None, None, true);
    }
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_list_actions_wait_on_the_exact_row_and_distinguish_a_move_from_reveal() {
    use sdk::inapi::{InventoryMove, UI_MOVE_ITEM, UI_REVEAL, UiItemKey, UiKey};
    let code = compile_example(UI_REVEAL);
    let item = UiItemKey {
        owner: UiKey {
            generation: 9_007_199_254_740_993,
            id: 4,
            player: 0,
        },
        generation: 9_007_199_254_740_994,
        index: 4,
        uuid: [1; 16],
    };
    for sent in [false, true] {
        let (script, reserve) = start_ui_action(&code);
        finish_ui_action(script, reserve, item.owner, Some(item), None, sent);
    }
    let code = compile_example(UI_MOVE_ITEM);
    let (script, reserve) = start_ui_action(&code);
    let movement = InventoryMove {
        item,
        from: 7,
        to: 16,
        count: 1,
    };
    finish_ui_action(script, reserve, item.owner, None, Some(movement), true);
}

fn finish_ui_action(
    mut script: Script,
    reserve: Step,
    button: sdk::inapi::UiKey,
    reveal: Option<sdk::inapi::UiItemKey>,
    move_item: Option<sdk::inapi::InventoryMove>,
    sent: bool,
) {
    use sdk::inapi::{
        ACTIVATION_CONFIRMED, ActivationKey, ActivationRequest, ActivationStatus, ActivationTicket,
        INAPI_UI_WAIT,
    };
    assert!(
        matches!(reserve, Step::Inapi {args:(sdk::INAPI_UI_KEY,input), ..} if input.is_empty())
    );
    let key = ActivationKey {
        world: HERO.world,
        session: u64::MAX,
        id: 1,
    };
    let Step::Inapi {
        args: (sdk::INAPI_UI_ACTIVATE, input),
        ..
    } = script.poll(reply(sdk::INAPI_UI_KEY, encode(Ok(key))))
    else {
        panic!("expected activation");
    };
    assert_eq!(
        ActivationRequest::decode_with(&input),
        Some((
            ActivationRequest {
                button,
                reveal,
                move_item,
                actor: HERO,
                player: 1
            },
            key
        ))
    );
    let ticket = ActivationTicket {
        world: HERO.world,
        session: key.session,
        id: 2,
    };
    let wait = script.poll(reply(sdk::INAPI_UI_ACTIVATE, encode(Ok(ticket))));
    assert!(
        matches!(wait, Step::Inapi {args:(INAPI_UI_WAIT,input), ..} if ActivationTicket::decode(&input)==Some(ticket))
    );
    let result = ActivationStatus {
        state: ACTIVATION_CONFIRMED,
        dispatched: u8::from(sent),
        reason: 0,
        queue_micros: 40,
        ui_micros: 12,
        client_micros: if move_item.is_some() { 6 } else { 0 },
        dispatch_micros: if sent { 52 } else { 0 },
        confirmed_micros: 90,
    };
    let end = script.poll(reply(INAPI_UI_WAIT, encode(Ok(result))));
    assert!(matches!(end,Step::Done{output} if output.contains("Confirmed")));
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_summary_renders_all_sections_inside_one_turn() {
    let code = compile_example(sdk::inapi::SUMMARY);
    let mut script = Script(wasm::Task::load(&code).unwrap());
    let start = script.poll(Resume::Event(json!({"event":"Start"})));
    assert!(
        matches!(start, Step::Inapi {args:(sdk::INAPI_SUMMARY, input), ..} if input.is_empty())
    );
    let before = wasm::metrics();
    let result = script.poll(crate::player::game::tests::maximum_summary());
    let Step::Done { output } = result else {
        panic!("Expected compact summary")
    };
    eprintln!(
        "{} output bytes, {} fuel",
        output.len(),
        wasm::metrics().fuel - before.fuel
    );
    assert!(output.contains("HP 4/10"));
    assert_eq!(
        output.matches("sample/shop/stock").count(),
        sdk::inapi::SUMMARY_SECTIONS
    );
    assert!(output.contains("one=1,1,1…"));
}

impl Script {
    fn poll(&mut self, row: Resume) -> Step {
        let bytes = self.0.poll(&row.bytes()).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn selected(code: &[u8], offer: ReactionOffer) -> (Self, Step) {
        let mut script = Self(wasm::Task::load(code).unwrap());
        let selected = Controlled {
            world: offer.world,
            player: offer.player,
            uuid: offer.reactor,
            instance: HERO.instance,
            revision: 1,
            age_micros: 0,
        };
        let first = script.poll(Resume::Event(json!({"event":"Start"})));
        assert!(
            matches!(first, Step::Inapi { args: (sdk::INAPI_PARTY_CONTROLLED, input), .. } if input.is_empty())
        );
        let next = script.poll(reply(sdk::INAPI_PARTY_CONTROLLED, encode(Ok(selected))));
        (script, next)
    }

    fn start(code: &[u8], offer: ReactionOffer) -> Self {
        let (script, next) = Self::selected(code, offer);
        assert!(
            matches!(next, Step::Inapi { args: (sdk::INAPI_COMBAT_SUBSCRIBE, input), .. } if input.is_empty())
        );
        script
    }

    fn publish(&mut self, position: u64, event: ReactionEvent) -> Step {
        let offer = inapi::reaction::fixture::offer();
        let cursor = ReactionCursor {
            world: offer.world,
            session: offer.session,
            id: u64::MAX,
            position,
        };
        let op = if matches!(event, ReactionEvent::Snapshot(_)) {
            sdk::INAPI_COMBAT_SUBSCRIBE
        } else {
            sdk::INAPI_COMBAT_NEXT
        };
        let update = ReactionUpdate { cursor, event };
        let step = self.poll(reply(op, encode_reaction_update(Ok(Some(update)))));
        if let Step::Inapi {
            args: (sdk::INAPI_COMBAT_NEXT, input),
            ..
        } = &step
        {
            assert_eq!(ReactionCursor::decode(input), Some(cursor));
        }
        step
    }
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_view_compares_visible_controls_with_an_independent_offer() {
    use sdk::inapi::{PlayerView, VIEW, encode_reactions};
    let code = compile_example(VIEW);
    let offer = inapi::reaction::fixture::offer();
    let shown = PlayerView {
        world: offer.world,
        session: offer.session,
        player: offer.player,
        question: offer.question,
        option: offer.option,
        reactor: offer.reactor,
        accept: true,
        decline: true,
    };
    let hidden = PlayerView {
        question: 0,
        option: 0,
        reactor: [0; 16],
        accept: false,
        decline: false,
        ..shown
    };
    for (view, matches) in [(shown, true), (hidden, false)] {
        let (mut script, next) = Script::selected(&code, offer);
        assert!(
            matches!(next, Step::Inapi { args: (sdk::INAPI_VIEW, input), .. } if input == offer.player.to_le_bytes())
        );
        let next = script.poll(reply(sdk::INAPI_VIEW, encode(Ok(view))));
        assert!(
            matches!(next, Step::Inapi { args: (sdk::INAPI_COMBAT_REACTIONS, input), output }
                if input.is_empty() && output == format!("{view:?}"))
        );
        let end = script.poll(reply(
            sdk::INAPI_COMBAT_REACTIONS,
            encode_reactions(Ok(Some(offer))),
        ));
        assert!(
            matches!(end, Step::Done { output } if output.contains(&format!("same question={matches}")))
        );
    }
}

#[test]
#[ignore = "requires GATEKIT_CELL_LIB and the pinned Rust wasm32 target"]
fn catalog_reaction_uses_the_latest_complete_offer_and_separate_confirmation() {
    use ReactionEvent::*;
    let offer = inapi::reaction::fixture::offer();
    let partial = ReactionOffer {
        option: offer.option - 1,
        action: [0; 128],
        cost: 0,
        cost_state: COST_UNKNOWN,
        accept_reason: ANSWER_UNKNOWN_COST,
        ..offer
    };
    for (op, decision) in [(REACTION_ACCEPT, ACCEPT), (REACTION_DECLINE, DECLINE)] {
        let code = compile_example(op);
        let mut lost = Script::start(&code, offer);
        assert!(matches!(
            lost.publish(0, Snapshot(None)),
            Step::Inapi {
                args: (sdk::INAPI_COMBAT_NEXT, _),
                ..
            }
        ));
        assert!(
            matches!(lost.publish(65, Gap(Ok(Some(offer)))), Step::Error { output } if output.contains("history"))
        );
        let mut wrong = Script::start(&code, offer);
        let other = ReactionOffer {
            reactor: [9; 16],
            ..offer
        };
        assert!(
            matches!(wrong.publish(1, Snapshot(Some(other))), Step::Error { output } if output.contains("reactor"))
        );
        for already_open in [false, true] {
            let mut script = Script::start(&code, offer);
            let event = if already_open {
                Snapshot(Some(offer))
            } else {
                for (position, event) in [(0, Snapshot(None)), (1, Appeared(partial))] {
                    assert!(matches!(
                        script.publish(position, event),
                        Step::Inapi {
                            args: (sdk::INAPI_COMBAT_NEXT, _),
                            ..
                        }
                    ));
                }
                Changed(offer)
            };
            assert!(
                matches!(script.publish(2, event), Step::Inapi { args: (sdk::INAPI_COMBAT_KEY, input), .. } if input.is_empty())
            );
            let key = ReactionKey {
                world: offer.world,
                session: offer.session,
                id: (1 << 53) + 1,
            };
            let Step::Inapi {
                args: (sdk::INAPI_COMBAT_ANSWER, input),
                output,
            } = script.poll(reply(sdk::INAPI_COMBAT_KEY, encode(Ok(key))))
            else {
                panic!("missing answer")
            };
            assert!(output.contains(&format!("{key:?}")));
            let choice = ReactionRequest {
                world: offer.world,
                session: offer.session,
                question: offer.question,
                option: offer.option,
                decision,
            };
            assert_eq!(ReactionRequest::decode_with(&input), Some((choice, key)));
            let ticket = ReactionTicket {
                world: key.world,
                session: key.session,
                id: key.id + 1,
            };
            let Step::Inapi {
                args: (INAPI_COMBAT_WAIT, input),
                output,
            } = script.poll(reply(sdk::INAPI_COMBAT_ANSWER, encode(Ok(ticket))))
            else {
                panic!("missing wait")
            };
            assert_eq!(ReactionTicket::decode(&input), Some(ticket));
            assert_eq!(output, format!("{ticket:?}"));
            let attack = decision == ACCEPT;
            let result = ReactionStatus {
                state: REACTION_CONFIRMED,
                dispatched: 1,
                decision,
                manual: if attack { YES } else { NO },
                resolved: YES,
                resumed: YES,
                attack: if attack { YES } else { NO },
                hit: if attack { NO } else { UNKNOWN },
                reason: 0,
                cost_known: 1,
                before: 1,
                after: u32::from(!attack),
                attack_id: i32::from(attack),
                dispatch_micros: 1,
                completion_micros: 2,
                expected_cost: u32::from(attack),
                actual_action: if attack { offer.action } else { [0; 128] },
            };
            let Step::Inapi {
                args: (sdk::INAPI_COMBAT_NEXT, input),
                output,
            } = script.poll(reply(INAPI_COMBAT_WAIT, encode(Ok(result))))
            else {
                panic!("missing end observation")
            };
            assert!(output.contains("Confirmed"));
            assert_eq!(ReactionCursor::decode(&input).unwrap().position, 2);
            assert!(
                matches!(script.publish(3, Ended(offer)), Step::Done { output } if output.contains("Ended"))
            );
        }
    }
}
