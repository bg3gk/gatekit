use super::*;
use events::{Boundary, Event};

mod physical;

fn surface() -> Surface {
    let context = Context {
        profile: "tests".into(),
        session: "session".into(),
        player: 0,
        surface: "sdl-window".into(),
        generation: 3,
    };
    Surface {
        router: Router::new(context.clone()).unwrap(),
        context,
        frame: 0,
        held: Default::default(),
        pulses: Vec::new(),
        pixels: [3840, 2160],
        stream: Default::default(),
        window: 4,
        identity: 1,
        active: true,
    }
}

fn step(s: &mut Surface, physical: Option<Button>) -> Vec<Event> {
    s.frame += 1;
    let mut boundary = Boundary {
        context: &s.context,
        number: s.frame,
        window: s.window,
        size: s.pixels,
        ticks: 44,
        stream: &mut s.stream,
        keycode: &|key| i32::from(key) + 88,
        modifiers: 0,
        physical: &|button| Some(button) == physical,
    };
    s.router
        .dispatch(&mut boundary)
        .unwrap()
        .publication
        .unwrap();
    s.stream.events.drain(..).collect()
}

fn number(e: &Event, offset: usize) -> i32 {
    i32::from_ne_bytes(e.0[offset..offset + 4].try_into().unwrap())
}

#[test]
fn disconnect_between_polls_releases_only_the_delivered_modifier() {
    let mut s = surface();
    s.submit(
        vec![
            Command::Hold(Button::Key(225)),
            Command::Hold(Button::Key(12)),
        ],
        12,
    )
    .unwrap();
    let mut events = step(&mut s, None).into_iter();
    assert_eq!(number(&events.next().unwrap(), 16), 225);
    s.stream.events.extend(events);
    s.stream
        .events
        .push_back(Event::text(4, 44, "abandoned").unwrap());
    s.stream.abandon();
    s.renew().unwrap();
    let release = step(&mut s, None);
    assert_eq!(release.len(), 1);
    assert_eq!(
        (number(&release[0], 0), number(&release[0], 16)),
        (0x301, 225)
    );
    assert!(step(&mut s, None).is_empty());
}

#[test]
fn chord_releases_on_expiry_without_repeats_or_touching_physical_holds() {
    let mut s = surface();
    let key = Button::Key(12);
    let shift = Button::Key(225);
    s.submit(vec![Command::Hold(key), Command::Hold(shift)], 2)
        .unwrap();
    let down = step(&mut s, None);
    assert_eq!(down.len(), 2);
    assert_eq!((number(&down[0], 16), number(&down[1], 16)), (225, 12));
    assert_eq!(down[1].0[24], 1);
    assert_eq!(down[1].0[13], 0);
    assert!(step(&mut s, None).is_empty());
    let up = step(&mut s, Some(key));
    assert_eq!(up.len(), 1);
    assert_eq!((number(&up[0], 0), number(&up[0], 16)), (0x301, 225));
    assert_eq!(up[0].0[24], 0);
    assert!(step(&mut s, None).is_empty());
}

#[test]
fn virtual_mouse_stays_in_pixels_and_disconnect_releases_holds() {
    let mut s = surface();
    s.submit(
        vec![
            Command::Pulse(Pulse::Position(65535, 0)),
            Command::Hold(Button::Mouse(1)),
        ],
        60,
    )
    .unwrap();
    let down = step(&mut s, None);
    assert_eq!(down.len(), 2);
    assert_eq!((number(&down[0], 20), number(&down[0], 24)), (3839, 0));
    assert_eq!((number(&down[1], 0), number(&down[1], 20)), (0x401, 3839));
    s.submit(vec![Command::Pulse(Pulse::Relative(i32::MIN, i32::MAX))], 1)
        .unwrap();
    let drag = step(&mut s, None);
    assert_eq!(
        (
            number(&drag[0], 16),
            number(&drag[0], 20),
            number(&drag[0], 24)
        ),
        (1, 0, 2159)
    );
    s.release();
    let up = step(&mut s, None);
    assert_eq!(up.len(), 1);
    assert_eq!((number(&up[0], 0), number(&up[0], 24)), (0x402, 2159));
}

#[test]
fn invalid_batch_cannot_leave_a_partial_keydown() {
    let mut s = surface();
    assert!(
        s.submit(
            vec![
                Command::Hold(Button::Key(12)),
                Command::Pulse(Pulse::Text("x".repeat(32)))
            ],
            2
        )
        .is_err()
    );
    assert!(step(&mut s, None).is_empty());
    assert!(s.held.is_empty());
}

#[test]
fn pointer_records_keep_button_number_and_signed_motion() {
    let mut s = surface();
    s.pixels = [65536, 65536];
    s.submit(
        vec![
            Command::Pulse(Pulse::Position(120, 250)),
            Command::Hold(Button::Mouse(3)),
        ],
        2,
    )
    .unwrap();
    let down = step(&mut s, None);
    let click = &down[1];
    assert_eq!(click.0.len(), 56);
    assert_eq!(
        (number(click, 0), number(click, 8), click.0[16]),
        (0x401, s.window as i32, 3)
    );
    assert_eq!((number(click, 20), number(click, 24)), (120, 250));
    s.submit(vec![Command::Pulse(Pulse::Relative(-20, 35))], 1)
        .unwrap();
    let motion = &step(&mut s, None)[0];
    assert_eq!((number(motion, 28), number(motion, 32)), (-20, 35));
    assert_eq!(number(motion, 16), 4);
    let up = &step(&mut s, None)[0];
    assert_eq!((number(up, 0), up.0[16]), (0x402, 3));
    assert_eq!((number(up, 20), number(up, 24)), (100, 285));
}

#[test]
fn unsupported_window_controls_leave_no_pending_input() {
    let mut s = surface();
    for button in [Button::Key(0), Button::Mouse(6), Button::Gamepad(21)] {
        assert!(s.submit(vec![Command::Hold(button)], 1).is_err());
        assert!(step(&mut s, None).is_empty());
    }
}
