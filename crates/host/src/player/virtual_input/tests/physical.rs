//! Model the inspector frame and native SDL events independently.
use super::*;
use events::PointerStep;

#[test]
fn physical_ownership_survives_an_early_release_by_the_user() {
    for button in [Button::Key(225), Button::Mouse(5)] {
        for already_down in [true, false] {
            let mut s = surface();
            s.submit(vec![Command::Hold(button)], 10).unwrap();
            if !already_down {
                assert_eq!(step(&mut s, None).len(), 1);
            }
            assert!(step(&mut s, Some(button)).is_empty());
            assert!(step(&mut s, None).is_empty());
            s.release();
            assert!(step(&mut s, None).is_empty());

            // A new lease can still press and release normally.
            s.submit(vec![Command::Hold(button)], 1).unwrap();
            assert_eq!(step(&mut s, None).len(), 1);
            assert_eq!(step(&mut s, None).len(), 1);
        }
    }
}

fn native(s: Surface, mut event: Event) -> Surface {
    assert!(SURFACE.replace(Some([s, surface()])).is_none());
    let before = sdl::input_epoch();
    let original = event.0;
    // SAFETY: model a consuming poll with one complete SDL2 event.
    assert_eq!(unsafe { sdl::event(event.0.as_mut_ptr(), 1) }, 1);
    assert_eq!(event.0, original);
    assert_ne!(sdl::input_epoch(), before);
    let [s, _] = SURFACE.take().unwrap();
    s
}

#[test]
fn native_key_between_polls_retires_only_the_matching_window_and_modifier() {
    let mut s = surface();
    s.submit(
        vec![
            Command::Hold(Button::Key(225)),
            Command::Hold(Button::Key(12)),
        ],
        10,
    )
    .unwrap();
    let batch = step(&mut s, None);
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[1].0[24], 1);
    s.stream.events.extend(batch);
    let window = s.window;
    s = native(s, Event::key(window + 1, 45, 225, 313, 1, true));
    assert_eq!(s.stream.events.len(), 2);
    s = native(s, Event::key(window, 46, 225, 313, 1, true));
    assert_eq!(s.stream.events.front().unwrap().0[24], 1);
    s = native(s, Event::key(window, 47, 225, 313, 0, false));
    let remaining = s.stream.events.pop_front().unwrap();
    assert_eq!((number(&remaining, 16), remaining.0[24]), (12, 0));
    assert!(s.stream.events.is_empty());
    assert!(step(&mut s, None).is_empty());
    s.release();
    let up = step(&mut s, None);
    assert_eq!(up.len(), 1);
    assert_eq!((number(&up[0], 0), number(&up[0], 16)), (0x301, 12));
}

#[test]
fn native_button_between_polls_withdraws_a_queued_release() {
    let mut s = surface();
    s.submit(
        vec![
            Command::Hold(Button::Mouse(1)),
            Command::Hold(Button::Mouse(3)),
        ],
        1,
    )
    .unwrap();
    assert_eq!(step(&mut s, None).len(), 2);
    let up = step(&mut s, None);
    assert_eq!(up.len(), 2);
    s.stream.events.extend(up);
    let physical = Event::pointer(
        s.window,
        45,
        [20, 30],
        PointerStep::Button {
            index: 3,
            down: true,
            clicks: 1,
        },
    );
    s = native(s, physical);
    let remaining = s.stream.events.pop_front().unwrap();
    assert_eq!((number(&remaining, 0), remaining.0[16]), (0x402, 1));
    assert!(s.stream.events.is_empty());
    assert!(step(&mut s, None).is_empty());
}

#[test]
fn physical_takeover_during_a_drag_preserves_the_other_owners_button() {
    let mut s = surface();
    let left = s.router.acquire("test/left", 1, 10).unwrap();
    let other = s.router.acquire("test/other", 1, 10).unwrap();
    s.router
        .queue(left, Command::Hold(Button::Mouse(1)))
        .unwrap();
    s.router
        .queue(other, Command::Hold(Button::Mouse(5)))
        .unwrap();
    assert_eq!(step(&mut s, None).len(), 2);
    s.router
        .queue(other, Command::Pulse(Pulse::Relative(7, 8)))
        .unwrap();
    let drag = step(&mut s, None);
    assert_eq!(number(&drag[0], 16), 17);
    s.stream.events.extend(drag);
    for down in [true, false] {
        let event = Event::pointer(
            s.window,
            45,
            [20, 30],
            PointerStep::Button {
                index: 1,
                down,
                clicks: 1,
            },
        );
        s = native(s, event);
    }
    let motion = s.stream.events.pop_front().unwrap();
    assert_eq!((number(&motion, 0), number(&motion, 16)), (0x400, 16));
    s.router.cancel(left);
    assert!(step(&mut s, None).is_empty());
    s.router.cancel(other);
    let up = step(&mut s, None);
    assert_eq!(up.len(), 1);
    assert_eq!((number(&up[0], 0), up[0].0[16]), (0x402, 5));
}
