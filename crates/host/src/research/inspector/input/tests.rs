use super::*;
use sdk::inapi::{KeyTicket, encode as reply};

#[test]
fn widget_shorthand_samples_once_and_refuses_a_different_page() {
    let mut surface = [0; 64];
    surface[..8].copy_from_slice(b"LoadGame");
    let row = KeyboardState {
        session: u64::MAX,
        world: 0,
        device: 2,
        revision: 3,
        local: 0,
        page: 2,
        surface,
        focus: 0,
    };
    for name in ["LoadGame", "MainMenu"] {
        let mut calls = Vec::new();
        let result = query(
            "inapi.input.keyboard.send",
            &[json!(name), json!({"key":"Escape"})],
            row.session,
            |key, bytes| {
                calls.push(key);
                if key == sdk::INAPI_KEYBOARD_READ {
                    assert!(bytes.is_empty());
                    return Ok(reply(Ok(row)));
                }
                assert_eq!(key, sdk::INAPI_KEYBOARD_SUBMIT);
                assert_eq!(
                    KeyboardRequest::decode(bytes).unwrap().parse(),
                    Some((row, vec![Key::Escape], false))
                );
                Ok(reply(Ok(KeyTicket { id: u64::MAX })))
            },
        );
        if name == "LoadGame" {
            assert_eq!(result.unwrap()["id"], u64::MAX.to_string());
            assert_eq!(
                calls,
                [sdk::INAPI_KEYBOARD_READ, sdk::INAPI_KEYBOARD_SUBMIT]
            );
        } else {
            assert_eq!(result, Err(Error::Stale));
            assert_eq!(calls, [sdk::INAPI_KEYBOARD_READ]);
        }
    }
}

fn widget() -> [u8; 64] {
    let mut bytes = [0; 64];
    bytes[..7].copy_from_slice(b"HotBar2");
    bytes
}

const SESSION: u64 = (1 << 53) + 19;
fn invalid(name: &str, args: &[Value]) -> Error {
    query(name, args, SESSION, |_, _| {
        panic!("invalid request reached the game")
    })
    .unwrap_err()
}

#[test]
fn held_chord_preserves_focus_and_exact_identity() {
    let observed = KeyboardState {
        session: SESSION,
        world: u64::MAX,
        device: u64::MAX - 1,
        revision: SESSION + 1,
        local: 1,
        page: 5,
        surface: widget(),
        focus: SESSION + 2,
    };
    let state = query("inapi.input.keyboard", &[], SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_KEYBOARD_READ);
        assert!(b.is_empty());
        Ok(reply(Ok(observed)))
    })
    .unwrap();
    assert_eq!(state["surface"], "HotBar2");
    assert_eq!(state["focus"], (SESSION + 2).to_string());
    let name = "inapi.input.keyboard.send";
    let chord = json!({"key":"Right","modifiers":["LeftCtrl","RightShift"],"hold":true});
    let ticket = query(name, &[state.clone(), chord.clone()], SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_KEYBOARD_SUBMIT);
        assert_eq!(
            KeyboardRequest::decode(b).unwrap().parse(),
            Some((
                observed,
                vec![Key::LeftCtrl, Key::RightShift, Key::Right],
                true
            ))
        );
        Ok(reply(Ok(KeyTicket { id: SESSION + 5 })))
    })
    .unwrap();
    assert_eq!(ticket["id"], (SESSION + 5).to_string());
    for bad in [
        json!({"key":"A","modifiers":["RightAlt","RightAlt"]}),
        json!({"key":"LeftCtrl","modifiers":["RightShift"]}),
        json!({"key":"Ctrl"}),
        json!({"key":"A","owner":"tools:1"}),
        json!({"key":"A","hold":1}),
    ] {
        assert_eq!(invalid(name, &[state.clone(), bad]), Error::Invalid);
    }
    for (field, bad) in [
        ("world", json!(1)),
        ("focus", json!("01")),
        ("session", json!("+1")),
        ("surface", json!("HotBar2\u{0}")),
        ("owner", json!("console")),
        ("revision", json!("18446744073709551616")),
    ] {
        let mut changed = state.clone();
        changed[field] = bad;
        assert_eq!(invalid(name, &[changed, chord.clone()]), Error::Invalid);
    }
    assert_eq!(
        query(name, &[state, chord], SESSION, |_, _| Ok(vec![])),
        Err(Error::OutcomeUnknown)
    );
}

#[test]
fn mouse_drag_uses_logical_units_and_rejects_a_partial_gesture() {
    let observed = MouseState {
        session: SESSION,
        world: 0,
        device: 11,
        revision: SESSION + 1,
        local: 0,
        surface: widget(),
        focus: 0,
        width: 800,
        height: 600,
        x: 0,
        y: 0,
        buttons: 0,
    };
    let name = "inapi.input.mouse.send";
    let state = state("mouse", &reply(Ok(observed)), None).unwrap();
    let gesture = json!([{"move":[799,599]},{"down":"left"},{"relative":[-10,-20]},{"up":"left"},{"double_click":"middle"},{"wheel":[1,-1]}]);
    let ticket = query(name, &[state.clone(), gesture], SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_MOUSE_SUBMIT);
        assert_eq!(
            MouseRequest::decode(b).unwrap().parse(),
            Some((
                observed,
                vec![
                    MouseAction::Move(799, 599),
                    MouseAction::Down(MouseButton::Left),
                    MouseAction::Relative(-10, -20),
                    MouseAction::Up(MouseButton::Left),
                    MouseAction::DoubleClick(MouseButton::Middle),
                    MouseAction::Wheel(1, -1),
                ]
            ))
        );
        Ok(reply(Ok(sdk::inapi::MouseTicket { id: 21 })))
    })
    .unwrap();
    assert_eq!(ticket["source"], "mouse");
    for gesture in [
        json!([{"move":[800,0]},{"move":[1,1]}]),
        json!([{"up":"left"}]),
        json!([{"relative":[-1,0]}]),
        json!([{"wheel":[0,0]}]),
    ] {
        assert_eq!(invalid(name, &[state.clone(), gesture]), Error::Invalid);
    }
}

#[test]
fn pad_watch_binds_the_slot_and_keeps_analog_extremes() {
    let reader = PadWatch::from_source(1, SESSION + 1).unwrap();
    let watch = query("inapi.input.pad.watch", &[json!(1)], SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_PAD_WATCH);
        assert_eq!(b, [1]);
        Ok(reply(Ok(reader)))
    })
    .unwrap();
    let pad = PadState {
        session: SESSION,
        world: SESSION + 1,
        device: 9,
        revision: u64::MAX,
        slot: 1,
        local: 2,
        layout: 2,
        opened: 1,
        buttons: 0,
        left_x: 0,
        left_y: 0,
        right_x: 0,
        right_y: 0,
        left_trigger: 0,
        right_trigger: 0,
    };
    let next = "inapi.input.pad.next";
    let state = query(next, std::slice::from_ref(&watch), SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_PAD_NEXT);
        assert_eq!(PadWatch::decode(b), Some(reader));
        Ok(reply(Ok(pad)))
    })
    .unwrap();
    assert_eq!(
        query(next, std::slice::from_ref(&watch), SESSION, |_, _| Ok(
            reply(Ok(PadState { slot: 0, ..pad }))
        )),
        Err(Error::Stale)
    );
    let name = "inapi.input.pad.send";
    for (action, expected) in [
        (
            json!({"tap":"DpadLeft"}),
            PadAction::Tap(PadButton::DpadLeft),
        ),
        (
            json!({"set":{"left_y":-32767,"right_trigger":32767}}),
            PadAction::Set(PadSample {
                left_y: -32767,
                right_trigger: 32767,
                ..PadSample::default()
            }),
        ),
        (json!("disconnect"), PadAction::Disconnect),
    ] {
        let ticket = query(name, &[state.clone(), action], SESSION, |key, b| {
            assert_eq!(key, sdk::INAPI_PAD_SUBMIT);
            assert_eq!(
                PadRequest::decode(b).unwrap().parse(),
                Some((pad, expected))
            );
            Ok(reply(Ok(sdk::inapi::PadTicket::from_source(
                1,
                SESSION + 2,
            )
            .unwrap())))
        })
        .unwrap();
        assert_eq!(ticket["id"], ((SESSION + 2) * 2 + 1).to_string());
    }
    for bad in [
        json!("connect"),
        json!({"tap":"other"}),
        json!({"set":{"left_y":-32768}}),
        json!({"set":{"right_trigger":-1}}),
        json!({"set":{"owner":"console"}}),
    ] {
        assert_eq!(invalid(name, &[state.clone(), bad]), Error::Invalid);
    }
    let echo = query(
        "inapi.input.pad.stop",
        std::slice::from_ref(&watch),
        SESSION,
        |key, b| {
            assert_eq!(key, sdk::INAPI_PAD_STOP);
            Ok(reply(Ok(PadWatch::decode(b).unwrap())))
        },
    )
    .unwrap();
    assert_eq!(echo, watch);
}

#[test]
fn text_keeps_the_field_identity_and_rejects_unfocused_or_incomplete_rows() {
    let field = UiFocus {
        key: sdk::inapi::UiKey {
            generation: SESSION + 4,
            id: SESSION + 5,
            player: 0,
        },
        actor: [1; 16],
        player: 12,
        world: SESSION + 1,
        session: SESSION,
        device: SESSION + 2,
        revision: SESSION + 3,
        focused: true,
    };
    let target = ui::visual_key(field.key);
    let row = query("inapi.input.focus", &[target], SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_FOCUS_READ);
        assert_eq!(sdk::inapi::UiKey::decode(b), Some(field.key));
        Ok(sdk::inapi::encode_focus(Ok(field)))
    })
    .unwrap();
    let name = "inapi.input.focus.send";
    let text = "Зелье ".repeat(10);
    let ticket = query(name, &[row.clone(), json!(text)], SESSION, |key, b| {
        assert_eq!(key, sdk::INAPI_KEYBOARD_TEXT);
        assert_eq!(
            KeyboardText::decode(b).unwrap().parse(),
            Some((field, text.as_str()))
        );
        Ok(reply(Ok(sdk::inapi::UiInputTicket { id: 3 })))
    })
    .unwrap();
    assert_eq!(ticket["source"], "focus");
    assert_eq!(
        invalid(name, &[row.clone(), json!("x".repeat(129))]),
        Error::Capacity
    );
    assert_eq!(invalid(name, &[row.clone(), json!("a\nb")]), Error::Invalid);
    let mut target = row.clone();
    target["focused"] = json!(false);
    assert_eq!(invalid(name, &[target, json!("A")]), Error::Unavailable);
    let mut target = row;
    target.as_object_mut().unwrap().remove("actor");
    assert_eq!(invalid(name, &[target, json!("A")]), Error::Invalid);
}

#[test]
fn watch_and_ticket_are_scoped_to_source_kind_and_session() {
    let ticket =
        json!({"source":"keyboard","session":SESSION.to_string(),"kind":"ticket","id":"9"});
    let name = "inapi.input.keyboard.status";
    let args = std::slice::from_ref(&ticket);
    for (raw, expected) in [
        (vec![0, 0, 0], json!({"status":"Pending"})),
        (vec![0, 1, 0], json!({"status":"Released"})),
        (
            vec![0, 2, Error::Changed as u8],
            json!({"status":"Rejected","error":"Changed"}),
        ),
        (vec![0, 3, 0], json!({"status":"Unknown"})),
        (vec![0, 4, 0], json!({"status":"Held"})),
    ] {
        assert_eq!(
            query(name, args, SESSION, |key, b| {
                assert_eq!(key, sdk::INAPI_KEYBOARD_STATUS);
                assert_eq!(KeyTicket::decode(b).unwrap().id, 9);
                Ok(raw.clone())
            })
            .unwrap(),
            expected
        );
    }
    assert_eq!(
        query(name, args, SESSION + 1, |_, _| panic!()),
        Err(Error::Stale)
    );
    assert_eq!(invalid("inapi.input.mouse.cancel", args), Error::Stale);
    assert_eq!(invalid("inapi.input.keyboard.next", args), Error::Stale);
    assert_eq!(
        query("inapi.input.keyboard.cancel", args, SESSION, |_, _| Ok(
            reply(Ok(KeyTicket { id: 10 }))
        )),
        Err(Error::Stale)
    );
    assert_eq!(
        query(name, args, SESSION, |_, _| Ok(vec![Error::Stale as u8])),
        Err(Error::Stale)
    );
}

#[test]
fn reject_duplicate_fields_and_caller_supplied_owners_in_tools_and_console() {
    for (name, args) in [
        (
            "keyboard.send",
            r#"["MainMenu",{"key":"W","k\u0065y":"A"}]"#,
        ),
        (
            "keyboard.send",
            r#"["MainMenu",{"key":"A","owner":"console"}]"#,
        ),
        (
            "keyboard.cancel",
            r#"[{"session":"1","source":"keyboard","kind":"ticket","id":"2","id":"3"}]"#,
        ),
        (
            "focus.watch",
            r#"[{"generation":"1","id":"2","player":0,"owner":"console"}]"#,
        ),
        (
            "focus.send",
            r#"[{"generation":"1","id":"2","i\u0064":"4","player":0},"Potion"]"#,
        ),
        (
            "focus.send",
            r#"[{"generation":"1","id":"2","player":0,"revision":"4"},"Potion"]"#,
        ),
    ] {
        let name = format!("inapi.input.{name}");
        assert!(check(&name, args.as_bytes(), false).is_err());
        let request = format!(r#"{{"op":"call","name":"{name}","args":{args}}}"#);
        assert!(super::super::parse_command(request.as_bytes()).is_err());
    }
    assert!(
        super::super::parse_command(
            br#"{"op":"call","name":"inapi.input.keyboard","args":[],"owner":"console"}"#
        )
        .is_err()
    );
}

#[test]
fn short_text_rechecks_only_the_selected_field_and_never_rebinds_a_full_row() {
    let field = UiFocus {
        key: sdk::inapi::UiKey {
            generation: SESSION + 1,
            id: SESSION + 2,
            player: 0,
        },
        world: SESSION + 3,
        player: 7,
        actor: [4; 16],
        session: SESSION,
        device: 18,
        revision: u64::MAX,
        focused: true,
    };
    let name = "inapi.input.focus.send";
    let args = [ui::visual_key(field.key), json!("Potion")];
    for (sample, error) in [
        (field, None),
        (
            UiFocus {
                key: sdk::inapi::UiKey {
                    id: SESSION + 4,
                    ..field.key
                },
                ..field
            },
            Some(Error::Stale),
        ),
        (
            UiFocus {
                focused: false,
                ..field
            },
            Some(Error::Unavailable),
        ),
    ] {
        let mut calls = Vec::new();
        let result = query(name, &args, SESSION, |key, request| {
            calls.push(key);
            if key == sdk::INAPI_FOCUS_READ {
                assert_eq!(sdk::inapi::UiKey::decode(request), Some(field.key));
                return Ok(sdk::inapi::encode_focus(Ok(sample)));
            }
            assert_eq!(key, sdk::INAPI_KEYBOARD_TEXT);
            assert_eq!(
                KeyboardText::decode(request).unwrap().parse(),
                Some((field, "Potion"))
            );
            Ok(reply(Ok(sdk::inapi::UiInputTicket { id: 1 })))
        });
        assert_eq!(result.err(), error);
        if error.is_some() {
            assert_eq!(calls, [sdk::INAPI_FOCUS_READ]);
        } else {
            assert_eq!(calls, [sdk::INAPI_FOCUS_READ, sdk::INAPI_KEYBOARD_TEXT]);
        }
    }
    let old = state("focus", &sdk::inapi::encode_focus(Ok(field)), None).unwrap();
    let mut calls = Vec::new();
    assert_eq!(
        query(name, &[old, json!("Potion")], SESSION, |key, _| {
            calls.push(key);
            Err(Error::Stale)
        }),
        Err(Error::Stale)
    );
    assert_eq!(calls, [sdk::INAPI_KEYBOARD_TEXT]);
}

#[test]
fn short_mouse_rechecks_the_widget_and_bounds_before_submitting() {
    let row = MouseState {
        session: SESSION,
        world: 0,
        device: 8,
        revision: 9,
        local: 0,
        surface: widget(),
        focus: 0,
        width: 800,
        height: 600,
        x: 0,
        y: 0,
        buttons: 0,
    };
    for (widget, x, error) in [
        ("MainMenu", 799, Some(Error::Stale)),
        ("HotBar2", 800, Some(Error::Invalid)),
        ("HotBar2", 799, None),
    ] {
        let args = [json!(widget), json!([{"move":[x,599]}])];
        let mut calls = Vec::new();
        let result = query("inapi.input.mouse.send", &args, SESSION, |key, request| {
            calls.push(key);
            if key == sdk::INAPI_MOUSE_READ {
                assert!(request.is_empty());
                return Ok(reply(Ok(row)));
            }
            assert_eq!(key, sdk::INAPI_MOUSE_SUBMIT);
            assert_eq!(
                MouseRequest::decode(request).unwrap().parse(),
                Some((row, vec![MouseAction::Move(799, 599)]))
            );
            Ok(reply(Ok(sdk::inapi::MouseTicket { id: 3 })))
        });
        assert_eq!(result.err(), error);
        assert_eq!(calls.len(), if error.is_some() { 1 } else { 2 });
    }
}

#[test]
fn short_pad_only_connects_the_selected_free_slot() {
    let row = PadState {
        session: SESSION,
        world: 0,
        device: 0,
        revision: 9,
        slot: 1,
        local: 0,
        layout: 1,
        opened: 0,
        buttons: 0,
        left_x: 0,
        left_y: 0,
        right_x: 0,
        right_y: 0,
        left_trigger: 0,
        right_trigger: 0,
    };
    let name = "inapi.input.pad.send";
    for action in [json!("disconnect"), json!({"tap":"A"}), json!({"set":{}})] {
        assert_eq!(invalid(name, &[json!(1), action]), Error::Invalid);
    }
    assert_eq!(invalid(name, &[json!(2), json!("connect")]), Error::Invalid);
    let args = [json!(1), json!("connect")];
    for sample in [
        PadState { slot: 0, ..row },
        PadState { device: 4, ..row },
        row,
    ] {
        let mut calls = Vec::new();
        let result = query(name, &args, SESSION, |key, request| {
            calls.push(key);
            if key == sdk::INAPI_PAD_READ {
                assert_eq!(request, [1]);
                return Ok(reply(Ok(sample)));
            }
            assert_eq!(key, sdk::INAPI_PAD_SUBMIT);
            assert_eq!(
                PadRequest::decode(request).unwrap().parse(),
                Some((row, PadAction::Connect))
            );
            Ok(reply(Ok(sdk::inapi::PadTicket::from_source(1, 7).unwrap())))
        });
        if sample == row {
            assert!(result.is_ok());
            assert_eq!(calls, [sdk::INAPI_PAD_READ, sdk::INAPI_PAD_SUBMIT]);
        } else {
            assert_eq!(result, Err(Error::Stale));
            assert_eq!(calls, [sdk::INAPI_PAD_READ]);
        }
    }
}
