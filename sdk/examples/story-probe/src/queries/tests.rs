//! Native argument and cleanup fixture. The test entry never loads Osiris.
use super::*;
use std::cell::{Cell, RefCell};

#[derive(Default, Copy, Clone, Eq, PartialEq)]
enum Fault {
    #[default]
    None,
    Multiplayer,
    ShortGuid,
    UnexpectedTag,
    NotPlayer,
    RegionDeclined,
    ReplacedInput,
    MalformedRegion,
    InvalidCoordinate,
    Construct,
}

#[derive(Default)]
struct Calls {
    fault: Fault,
    issued: Vec<u32>,
    constructed: usize,
    destroyed: usize,
    linked_on_drop: bool,
    allocations: usize,
    releases: usize,
    foreign_free: bool,
    malformed: bool,
}

thread_local! {static CALLS:RefCell<Calls>=RefCell::default();}

const HERO: &CStr = c"Hero_11111111-2222-3333-4444-555555555555";
// A distinct test allocation token. The engine returns borrowed strings
// while leaving the external byte zero on both query outputs.
const INPUT_COPY: u64 = 0x1000;

unsafe extern "system" fn construct(node: *mut Node) -> *mut Node {
    CALLS.with_borrow_mut(|state| {
        if state.fault == Fault::Construct && state.constructed == 3 {
            return ptr::null_mut();
        }
        state.constructed += 1;
        node
    })
}
unsafe extern "system" fn destroy(node: *mut Node) {
    CALLS.with_borrow_mut(|state| {
        state.destroyed += 1;
        state.linked_on_drop |= unsafe { !(*node).next.is_null() };
        let node = unsafe { &*node };
        if node.value != 0 && matches!(node.tag, 4..=6 | 11 | 16) && node.external == 0 {
            if node.value == INPUT_COPY {
                state.releases += 1;
            } else {
                state.foreign_free = true;
            }
        }
    });
}
unsafe extern "system" fn set_type(node: *mut Node, ty: u16) {
    unsafe { (*node).tag = ty };
}
unsafe extern "system" fn set_string(node: *mut Node, value: *const u8) {
    CALLS.with_borrow_mut(|state| {
        let input = unsafe { CStr::from_ptr(value.cast()) };
        state.malformed |= match unsafe { (*node).tag } {
            #[cfg(feature = "volo-interaction")]
            11 => ![crate::dialogs::ORDINARY, crate::dialogs::SURGERY]
                .contains(&input.to_str().unwrap_or("")),
            #[cfg(feature = "volo-interaction")]
            5 | 6 if input.to_str().ok() == Some(crate::actors::VOLO) => false,
            #[cfg(feature = "volo-check")]
            16 => input.to_str().ok() != Some(crate::volo::RESEARCH[0].1),
            #[cfg(feature = "volo-check")]
            5 if input.to_str().ok() == Some(crate::volo::GLOBAL) => false,
            _ => input != HERO,
        };
        state.allocations += 1;
    });
    unsafe { (*node).value = INPUT_COPY };
}

unsafe extern "system" fn query(id: u32, first: *mut Node) -> u8 {
    CALLS.with_borrow_mut(|state| {
        state.issued.push(id);
        let expected: &[u16] = match id {
            #[cfg(feature = "volo-interaction")]
            0x8000277a => &[5, 1, 11, 1],
            #[cfg(feature = "volo-interaction")]
            0x80002782 => &[11, 1],
            #[cfg(feature = "volo-interaction")]
            0x8000278a => &[11, 1, 1],
            #[cfg(feature = "volo-interaction")]
            0x80002832 => &[6, 1],
            #[cfg(feature = "volo-interaction")]
            0x8000283a => &[6, 11],
            #[cfg(feature = "volo-check")]
            0x80000f3a => &[16, 4],
            #[cfg(feature = "volo-check")]
            0x80000f1a => &[16, 5, 1],
            0x800016c2 => &[1],
            0x8000038a => &[6],
            0x80000562 => &[6, 1],
            0x800019a2 => &[5, 4],
            0x800010fa => &[5, 3, 3, 3],
            _ => {
                state.malformed = true;
                return 0;
            }
        };
        let mut node = first;
        for &tag in expected {
            if node.is_null() || unsafe { (*node).tag } != tag {
                state.malformed = true;
                return 0;
            }
            node = unsafe { (*node).next };
        }
        state.malformed |= !node.is_null();
        let count = expected.len();
        let out = unsafe { std::slice::from_raw_parts_mut(first, count) };
        match id {
            #[cfg(feature = "volo-interaction")]
            0x8000277a => {
                state.malformed |= out[1].value != 0;
                out[2].value = c"f754e023-af3e-9ee6-d345-f7f88e7be0c8".as_ptr() as u64;
                out[3].value = 9;
                if state.issued.len() == 2 {
                    return 0;
                }
            }
            #[cfg(feature = "volo-interaction")]
            0x80002782 => {
                if state.issued.iter().filter(|&&n| n == id).count() > 1 {
                    return 0;
                }
                out[1].value = 0;
            }
            #[cfg(feature = "volo-interaction")]
            0x8000278a => {
                state.malformed |= !matches!(out[1].value, 1 | 2);
                out[2].value = u64::from(out[1].value == 1);
            }
            #[cfg(feature = "volo-interaction")]
            0x80002832 => out[1].value = u64::from(state.issued.len() > 1),
            #[cfg(feature = "volo-interaction")]
            0x8000283a => out[1].value = c"f754e023-af3e-9ee6-d345-f7f88e7be0c8".as_ptr() as u64,
            #[cfg(feature = "volo-check")]
            0x80000f3a => out[1].value = c"GLO_Volo_State_Researching".as_ptr() as usize as u64,
            #[cfg(feature = "volo-check")]
            0x80000f1a => out[2].value = 0,
            0x800016c2 => {
                out[0].value = if state.fault == Fault::Multiplayer {
                    2
                } else {
                    1
                }
            }
            0x8000038a => {
                if state.fault == Fault::UnexpectedTag {
                    out[0].tag = 5;
                }
                let name = if state.fault == Fault::ShortGuid {
                    c"hero"
                } else {
                    HERO
                };
                out[0].value = name.as_ptr() as usize as u64;
            }
            0x80000562 => out[1].value = u64::from(state.fault != Fault::NotPlayer),
            0x800019a2 => {
                out[1].value = c"Basic_Level_A".as_ptr() as usize as u64;
                if state.fault == Fault::RegionDeclined {
                    return 0;
                }
                if state.fault == Fault::ReplacedInput {
                    out[0].value = out[1].value;
                }
                if state.fault == Fault::MalformedRegion {
                    out[1].value = c"bad id".as_ptr() as usize as u64;
                }
            }
            0x800010fa => {
                let x = if state.fault == Fault::InvalidCoordinate {
                    f32::NAN
                } else {
                    2.0
                };
                for (node, coordinate) in out[1..].iter_mut().zip([x, -3.0, 4.5]) {
                    node.value = coordinate.to_bits().into();
                }
            }
            _ => return 0,
        }
        1
    })
}

#[cfg(feature = "volo-interaction")]
#[test]
fn dialog_reads_check_each_row_and_borrow_only_successful_resource_outputs() {
    use volo::resources;
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string,
        query,
    };
    for limit in [4, 9] {
        CALLS.set(Calls::default());
        let verified = RefCell::new(Vec::new());
        let result = resources::sample(&methods, HERO, |op| {
            let mut calls = verified.borrow_mut();
            if calls.len() == limit {
                return Err("expired");
            }
            calls.push(op.handle());
            Ok(())
        });
        let calls = CALLS.take();
        assert!(!calls.malformed && !calls.linked_on_drop && !calls.foreign_free);
        assert_eq!(calls.allocations, calls.releases);
        assert_eq!(calls.constructed, calls.destroyed);
        assert_eq!(calls.issued, verified.take());
        if limit == 4 {
            assert_eq!(result, Err("expired"));
            assert_eq!(calls.issued.len(), 4);
            continue;
        }
        assert_eq!(
            calls.issued,
            [
                0x80002832, 0x8000277a, 0x80002832, 0x8000283a, 0x8000277a, 0x80002782, 0x8000278a,
                0x8000278a, 0x80002782
            ]
        );
        let out = result.unwrap();
        assert_eq!(out["hero"]["SpeakerGetDialog"], "declined");
        assert!(out["hero"]["GetDefaultDialog"].is_null());
        assert_eq!(out["speaker"]["GetDefaultDialog"], crate::dialogs::ORDINARY);
        assert_eq!(out["speaker"]["SpeakerGetDialog"]["instance"], 9);
        assert_eq!(
            out["ordinary"]["DialogSpeakerHasLines"],
            json!({"1":1,"2":0})
        );
        assert_eq!(out["operation"]["DialogIsAutomated"], "declined");
        assert!(out["operation"]["DialogSpeakerHasLines"].is_null());
    }
}

#[cfg(feature = "volo-check")]
#[test]
fn research_flag_queries_release_only_owned_inputs_and_reject_a_wrong_tag() {
    use crate::observations::{FLAG_NAME, GET_FLAG};
    use crate::volo::{GLOBAL, RESEARCH};
    use Input::Text;
    CALLS.set(Calls::default());
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string,
        query,
    };
    let flag = CString::new(RESEARCH[0].1).unwrap();
    let global = CString::new(GLOBAL).unwrap();
    {
        let mut a = Arguments::new(&methods);
        let result = a
            .invoke(query, FLAG_NAME.handle(), FLAG_NAME.types(), &[Text(&flag)])
            .unwrap();
        assert_eq!(text(&result[1]).unwrap().to_str().unwrap(), RESEARCH[0].0);
    }
    let args = [Text(&flag), Text(&global)];
    assert!(
        Arguments::new(&methods)
            .invoke(query, GET_FLAG.handle(), &[15, 5, 1], &args)
            .is_err()
    );
    Arguments::new(&methods)
        .invoke(query, GET_FLAG.handle(), GET_FLAG.types(), &args)
        .unwrap();
    CALLS.with_borrow(|s| {
        assert!(!s.malformed && !s.foreign_free && !s.linked_on_drop);
        assert_eq!(
            (s.constructed, s.destroyed, s.allocations, s.releases),
            (5, 5, 3, 3)
        );
        assert_eq!(s.issued, [FLAG_NAME.handle(), GET_FLAG.handle()]);
    });
}

fn sample(fault: Fault, budget: usize) -> (Value, Result<()>, Vec<u32>) {
    CALLS.set(Calls {
        fault,
        ..Calls::default()
    });
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string,
        query,
    };
    let mut report = json!({});
    let checks = Cell::new(0);
    let result = inspect(
        &methods,
        || {
            checks.set(checks.get() + 1);
            if checks.get() > budget {
                Err("stale generation")
            } else {
                Ok(())
            }
        },
        &mut report,
    );
    let state = CALLS.take();
    assert_eq!(state.constructed, state.destroyed);
    assert!(!state.linked_on_drop);
    assert!(
        !state.foreign_free,
        "offered a borrowed query result to the Osiris allocator"
    );
    assert_eq!(state.allocations, state.releases);
    assert!(!state.malformed);
    (report, result.map(drop), state.issued)
}

#[test]
fn only_the_input_copy_can_reach_osiris_release_even_after_partial_output() {
    for fault in [
        Fault::None,
        Fault::RegionDeclined,
        Fault::ReplacedInput,
        Fault::MalformedRegion,
    ] {
        let (_, result, issued) = sample(fault, 6);
        assert_eq!(result.is_ok(), fault == Fault::None);
        assert_eq!(issued.len(), if fault == Fault::None { 5 } else { 4 });
    }
}

#[test]
fn only_fixed_local_queries_receive_the_validated_host_copy() {
    let (report, result, calls) = sample(Fault::None, 6);
    result.unwrap();
    assert_eq!(
        calls,
        [0x800016c2, 0x8000038a, 0x80000562, 0x800019a2, 0x800010fa]
    );
    assert_eq!(
        report["GetHostCharacter"],
        "11111111-2222-3333-4444-555555555555"
    );
    assert_eq!(report["IsPlayer"], 1);
    assert_eq!(report["GetRegion"], "Basic_Level_A");
    assert_eq!(report["GetPosition"], json!([2.0, -3.0, 4.5]));
}

#[test]
fn stale_owner_invalid_output_or_construction_failure_stops_at_the_first_error() {
    for (fault, expected) in [
        (Fault::Multiplayer, 1),
        (Fault::ShortGuid, 2),
        (Fault::UnexpectedTag, 2),
        (Fault::NotPlayer, 3),
        (Fault::RegionDeclined, 4),
        (Fault::InvalidCoordinate, 5),
        (Fault::Construct, 2),
    ] {
        let (_, result, issued) = sample(fault, 6);
        assert!(result.is_err());
        assert_eq!(issued.len(), expected);
    }
    for n in 0..=5 {
        let (_, result, issued) = sample(Fault::None, n);
        assert_eq!(result, Err("stale generation"));
        assert_eq!(issued.len(), n);
    }
}
