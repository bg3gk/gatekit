//! The fixture tracks individual string allocations separately from
//! borrowed OUT values. No engine DLL or package storage participates.
use super::*;
use crate::kit::Item;
use std::cell::{Cell, RefCell};

#[derive(Default, Clone, Copy, Eq, PartialEq)]
enum Fault {
    #[default]
    None,
    Negative,
    Stale,
    Declined,
    WrongItem,
    WrongOwner,
    ReplacedSecondInput,
    WrongTag,
}

#[derive(Default)]
struct Fixture {
    fault: Fault,
    strings: Vec<CString>,
    foreign_release: bool,
    calls: Vec<u32>,
}

const HERO: &CStr = c"Hero_11111111-2222-3333-4444-555555555555";
const ITEM: &CStr = c"Sword_aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const ROOT: &CStr = c"467ddb4f-6791-41fa-99f7-ee8620d63bbe";

thread_local! {static FIXTURE:RefCell<Fixture>=RefCell::default();}

unsafe extern "system" fn construct(node: *mut Node) -> *mut Node {
    node
}
unsafe extern "system" fn set_type(node: *mut Node, ty: u16) {
    unsafe { (*node).tag = ty }
}
unsafe extern "system" fn set_string(node: *mut Node, value: *const u8) {
    FIXTURE.with_borrow_mut(|f| {
        let s = unsafe { CStr::from_ptr(value.cast()) }.to_owned();
        unsafe { (*node).value = s.as_ptr() as usize as u64 };
        f.strings.push(s);
    });
}
unsafe extern "system" fn destroy(node: *mut Node) {
    let node = unsafe { &*node };
    FIXTURE.with_borrow_mut(|f| {
        if !node.next.is_null() {
            f.foreign_release = true;
        }
        if node.value != 0 && matches!(node.tag, 4..=7 | 21) {
            let Some(i) = f
                .strings
                .iter()
                .position(|s| s.as_ptr() as usize as u64 == node.value)
            else {
                f.foreign_release = true;
                return;
            };
            f.strings.swap_remove(i);
        }
    });
}

unsafe extern "system" fn query(handle: u32, first: *mut Node) -> u8 {
    FIXTURE.with_borrow_mut(|f| {
        f.calls.push(handle);
        let tags: &[u16] = match handle {
            0x80000a72 => &[21, 5, 1],
            0x80000a8a => &[21, 5, 7],
            0x800010ca | 0x80001dca => &[5, 5],
            _ => return 0,
        };
        let mut cursor = first;
        let mut inputs = Vec::new();
        for (i, &tag) in tags.iter().enumerate() {
            if cursor.is_null() || unsafe { (*cursor).tag } != tag {
                return 0;
            }
            let node = unsafe { &*cursor };
            if i + 1 < tags.len() {
                let Some(s) = f
                    .strings
                    .iter()
                    .find(|s| s.as_ptr() as usize as u64 == node.value)
                else {
                    return 0;
                };
                inputs.push(s.as_c_str());
            }
            cursor = node.next;
        }
        if !cursor.is_null() {
            return 0;
        }
        let nodes = unsafe { std::slice::from_raw_parts_mut(first, tags.len()) };
        if tags.len() == 3 && inputs[1] != HERO || tags.len() == 2 && inputs[0] != ITEM {
            return 0;
        }
        let output = match handle {
            0x80000a72 => {
                if f.fault == Fault::Negative {
                    nodes[2].value = u32::MAX.into();
                    return 1;
                }
                nodes[2].value = u64::from(inputs[0] == ROOT);
                return 1;
            }
            0x80000a8a => {
                if f.fault == Fault::ReplacedSecondInput {
                    nodes[1].value = 0;
                }
                if f.fault == Fault::WrongTag {
                    nodes[2].tag = 5;
                }
                ITEM
            }
            0x80001dca if f.fault != Fault::WrongItem => ROOT,
            0x800010ca if f.fault != Fault::WrongOwner => HERO,
            _ => ITEM,
        };
        nodes[tags.len() - 1].value = output.as_ptr() as usize as u64;
        u8::from(f.fault != Fault::Declined)
    })
}

fn run(fault: Fault) -> (Result<()>, Value, Vec<u32>) {
    FIXTURE.set(Fixture {
        fault,
        ..Default::default()
    });
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string,
        query,
    };
    let checks = Cell::new(0);
    let mut report = json!({"items":[]});
    let status = scan(
        &methods,
        &|| {
            checks.set(checks.get() + 1);
            if fault == Fault::Stale && checks.get() >= 4 {
                Err("stale")
            } else {
                Ok(())
            }
        },
        HERO,
        &mut report,
    );
    let f = FIXTURE.take();
    assert!(!f.foreign_release);
    assert!(f.strings.is_empty());
    (status, report, f.calls)
}

#[test]
fn empty_roots_require_one_count_and_present_roots_require_both_ids() {
    assert_eq!(ROOT.to_str().unwrap(), Item::Shortsword.root());
    let (status, report, calls) = run(Fault::None);
    status.unwrap();
    assert_eq!(
        &calls[..4],
        &[0x80000a72, 0x80000a8a, 0x80001dca, 0x800010ca]
    );
    assert_eq!(calls.len(), ITEMS.len() + 3);
    assert_eq!(report["items"].as_array().unwrap().len(), ITEMS.len());
    assert_eq!(report["items"][0]["owner"], guid(HERO).unwrap());
    assert_eq!(report["items"][1]["count"], 0);
}

#[test]
fn partial_results_wrong_owner_or_stale_world_stop_without_reissuing_or_releasing_output() {
    for (fault, issued) in [
        (Fault::Negative, 1),
        (Fault::Stale, 2),
        (Fault::Declined, 2),
        (Fault::WrongItem, 3),
        (Fault::WrongOwner, 4),
        (Fault::WrongTag, 2),
        (Fault::ReplacedSecondInput, 2),
    ] {
        let (status, report, calls) = run(fault);
        assert!(status.is_err());
        assert_eq!(calls.len(), issued);
        assert!(report["items"].as_array().unwrap().is_empty());
    }
}
