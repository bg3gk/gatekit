use super::*;
use gatekit_sdk::{
    self as sdk,
    inapi::{KeyboardRequest, KeyboardText, MouseRequest, PadRequest, encode_focus},
};

fn surface() -> [u8; 64] {
    let mut name = [0; 64];
    name[..8].copy_from_slice(b"MainMenu");
    name
}

fn done() -> Value {
    json!({"wait":"done","output":""})
}

#[test]
fn keyboard_script_uses_one_subscription_and_exact_ticket_in_menu() {
    let before = KeyboardState {
        session: u64::MAX,
        world: 0,
        device: HERO.instance,
        revision: HERO.world,
        local: 0,
        page: 1,
        surface: surface(),
        focus: 0,
    };
    let watch = KeyboardWatch { id: u64::MAX };
    let ticket = KeyTicket { id: HERO.world };
    let start = drive(json!({"event":"Start","world":"0"}), |_| async {
        let input = game().input();
        let watch = input.watch().await?;
        let state = input.next(watch).await?;
        assert_eq!(state.recipient()?, KeyboardPage::MainMenu);
        let ticket = input.hold(state, Key::LeftAlt).await?;
        assert_eq!(input.status(ticket).await?, InputStatus::Held);
        input.cancel(ticket).await?;
        assert_eq!(input.next(watch).await, Err(InApiError::Changed));
        assert_eq!(input.stop(watch).await, Err(InApiError::Stale));
        Ok(())
    });
    assert_eq!(start, request(sdk::INAPI_KEYBOARD_WATCH, vec![]));
    let next = request(sdk::INAPI_KEYBOARD_NEXT, bytes(watch));
    assert_eq!(reply(sdk::INAPI_KEYBOARD_WATCH, encode(Ok(watch))), next);
    let press = KeyboardRequest::new(before, &[], Key::LeftAlt, true).unwrap();
    assert_eq!(
        reply(sdk::INAPI_KEYBOARD_NEXT, encode(Ok(before))),
        request(sdk::INAPI_KEYBOARD_SUBMIT, bytes(press))
    );
    assert_eq!(
        reply(sdk::INAPI_KEYBOARD_SUBMIT, encode(Ok(ticket))),
        request(sdk::INAPI_KEYBOARD_STATUS, bytes(ticket))
    );
    assert_eq!(
        reply(sdk::INAPI_KEYBOARD_STATUS, vec![0, 4, 0]),
        request(sdk::INAPI_KEYBOARD_CANCEL, bytes(ticket))
    );
    assert_eq!(reply(sdk::INAPI_KEYBOARD_CANCEL, encode(Ok(ticket))), next);
    assert_eq!(
        reply(
            sdk::INAPI_KEYBOARD_NEXT,
            encode::<KeyboardState>(Err(InApiError::Changed))
        ),
        request(sdk::INAPI_KEYBOARD_STOP, bytes(watch))
    );
    assert_eq!(
        reply(
            sdk::INAPI_KEYBOARD_STOP,
            encode(Ok(KeyboardWatch { id: 1 }))
        ),
        done()
    );
}

#[test]
fn focus_identity_and_utf8_survive_the_exchange_and_loss_is_unknown() {
    let focus = UiFocus {
        key: UiKey {
            generation: HERO.world,
            id: HERO.instance,
            player: 0,
        },
        world: HERO.world,
        player: HERO.player,
        actor: HERO.uuid,
        session: u64::MAX,
        device: 9,
        revision: 8,
        focused: true,
    };
    const TEXT: &str = "Яркая звезда над крепостью";
    let start = drive(json!({"event":"Start"}), |_| async move {
        let field = game().ui().focus(focus.key).await?;
        assert_eq!(
            game().input().text(field, TEXT).await,
            Err(InApiError::OutcomeUnknown)
        );
        Ok(())
    });
    assert_eq!(start, request(sdk::INAPI_FOCUS_READ, bytes(focus.key)));
    assert_eq!(
        reply(sdk::INAPI_FOCUS_READ, encode_focus(Ok(focus))),
        request(
            sdk::INAPI_KEYBOARD_TEXT,
            bytes(KeyboardText::new(focus, TEXT).unwrap())
        )
    );
    assert_eq!(resume(json!({"event":"WorldLeft"})), done());
}

#[test]
fn ordered_pointer_actions_are_bound_to_the_observed_window() {
    let state = MouseState {
        session: u64::MAX,
        world: 0,
        device: 1,
        revision: HERO.world,
        local: 0,
        surface: surface(),
        focus: 0,
        width: 1920,
        height: 1080,
        x: 0,
        y: 0,
        buttons: 0,
    };
    let steps = [
        MouseAction::Move(1919, 1079),
        MouseAction::Down(MouseButton::Left),
    ];
    let start = drive(json!({"event":"Start"}), |_| async move {
        let input = game().input();
        let pointer = input.mouse().await?;
        assert_eq!(
            input
                .send_mouse(pointer, &[MouseAction::Move(1920, 0)])
                .await,
            Err(InApiError::Invalid)
        );
        assert_eq!(
            input.send_mouse(pointer, &steps).await,
            Err(InApiError::OutcomeUnknown)
        );
        Ok(())
    });
    assert_eq!(start, request(sdk::INAPI_MOUSE_READ, vec![]));
    assert_eq!(
        reply(sdk::INAPI_MOUSE_READ, encode(Ok(state))),
        request(
            sdk::INAPI_MOUSE_SUBMIT,
            bytes(MouseRequest::new(state, &steps).unwrap())
        )
    );
    assert_eq!(reply(sdk::INAPI_MOUSE_SUBMIT, vec![0]), done());
}

#[test]
fn pad_read_and_submit_reject_a_different_virtual_slot() {
    let state = PadState {
        session: u64::MAX,
        world: 0,
        device: 0,
        revision: HERO.world,
        slot: 1,
        local: 0,
        opened: 0,
        layout: 1,
        buttons: 0,
        left_x: 0,
        left_y: 0,
        right_x: 0,
        right_y: 0,
        left_trigger: 0,
        right_trigger: 0,
    };
    let start = drive(json!({"event":"Start"}), |_| async {
        let input = game().input();
        assert_eq!(input.pad(2).await, Err(InApiError::Invalid));
        assert_eq!(input.pad(0).await, Err(InApiError::Stale));
        let pad = input.pad(1).await?;
        assert_eq!(
            input.send_pad(pad, PadAction::Connect).await,
            Err(InApiError::OutcomeUnknown)
        );
        Ok(())
    });
    assert_eq!(start, request(sdk::INAPI_PAD_READ, vec![0]));
    assert_eq!(
        reply(sdk::INAPI_PAD_READ, encode(Ok(state))),
        request(sdk::INAPI_PAD_READ, vec![1])
    );
    assert_eq!(
        reply(sdk::INAPI_PAD_READ, encode(Ok(state))),
        request(
            sdk::INAPI_PAD_SUBMIT,
            bytes(PadRequest::new(state, PadAction::Connect).unwrap())
        )
    );
    let wrong = PadTicket::from_source(0, 1).unwrap();
    assert_eq!(reply(sdk::INAPI_PAD_SUBMIT, encode(Ok(wrong))), done());
}
