use super::*;
use std::cell::Cell;

fn baseline() -> Value {
    let config = fixture().unwrap();
    json!({"eligible":true,"IsSpeakerReserved":0,"host":{"GetPosition":config["origin"]}})
}

#[test]
fn only_explicit_matching_requests_reach_the_queue_once_and_restore_after_reload() {
    let target = Target {
        world: 1,
        ticket: Ticket {
            stamp: 123,
            mapping: 2,
            candidate: [1.0, 2.0, 3.0],
        },
    };
    let mut trial = Trial::default();
    let now = Instant::now();
    assert!(trial.queue(1, 2, now).is_err());
    for key in ["IsSpeakerReserved", "host", "eligible"] {
        let mut changed = baseline();
        changed[key] = Value::Null;
        trial.offer(target, &mut changed);
        assert_eq!(changed["ready"], false);
        assert!(trial.queue(1, 2, now).is_err());
    }
    let mut row = baseline();
    trial.offer(target, &mut row);
    assert_eq!(row["ready"], true);
    assert!(!trial.can_apply(now));
    assert!(trial.queue(2, 2, now).is_err());
    assert!(trial.queue(1, 3, now).is_err());
    trial.queue(1, 2, now).unwrap();
    assert!(trial.queue(1, 2, now).is_err());
    trial.phase = Phase::Calling;
    assert!(trial.can_apply(now));
    assert!(!trial.can_apply(now + LEASE + Duration::from_millis(1)));
    trial.expire();
    assert!(!trial.can_apply(now));
    let mut after = baseline();
    trial.offer(target, &mut after);
    assert_eq!(after["restored"], false);
    let next = Target {
        world: 2,
        ticket: Ticket {
            mapping: 3,
            ..target.ticket
        },
    };
    trial.offer(next, &mut after);
    assert_eq!(after["ready"], false);
    assert_eq!(after["restored"], true);
    assert!(trial.queue(2, 3, now).is_err());
    after["IsSpeakerReserved"] = json!(1);
    trial.offer(next, &mut after);
    assert_eq!(after["restored"], false);
}

thread_local! {
    static DESTROYED:Cell<usize>=const{Cell::new(0)};
}
unsafe extern "system" fn construct(n: *mut Node) -> *mut Node {
    n
}
unsafe extern "system" fn destroy(n: *mut Node) {
    if unsafe { (*n).next.is_null() } {
        DESTROYED.set(DESTROYED.get() + 1);
    }
}
unsafe extern "system" fn set_type(n: *mut Node, ty: u16) {
    unsafe { (*n).tag = ty }
}
unsafe extern "system" fn copy(n: *mut Node, text: *const u8) {
    unsafe { (*n).value = text as u64 }
}
unsafe extern "system" fn check(id: u32, first: *mut Node) -> u8 {
    if id != 0x80001011 || first.is_null() {
        return 0;
    }
    let nodes = unsafe { std::slice::from_raw_parts(first, 10) };
    if !nodes
        .iter()
        .map(|n| n.tag)
        .eq([5, 3, 3, 3, 4, 1, 1, 1, 1, 1])
        || !nodes
            .iter()
            .take(9)
            .enumerate()
            .all(|(i, n)| n.next == first.wrapping_add(i + 1))
        || !nodes[9].next.is_null()
        || !nodes[5..].iter().map(|n| n.value).eq([0, 0, 0, 0, 1])
        || !nodes[1..4]
            .iter()
            .map(|n| f32::from_bits(n.value as u32))
            .eq([1.5, 2.0, -3.0])
        || unsafe { CStr::from_ptr(nodes[0].value as *const _) } != c"hero"
        || !unsafe { CStr::from_ptr(nodes[4].value as *const _) }.is_empty()
    {
        return 0;
    }
    1
}

#[test]
fn guide_entry_uses_only_the_hero_and_no_followers_summons_or_combat_override() {
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string: copy,
        query: check,
    };
    DESTROYED.set(0);
    dispatch(&methods, check, c"hero", [1.5, 2.0, -3.0]).unwrap();
    assert_eq!(DESTROYED.get(), 10);
    assert!(dispatch(&methods, check, c"hero", [1.5, f32::NAN, -3.0]).is_err());
    assert_eq!(DESTROYED.get(), 10);
}
