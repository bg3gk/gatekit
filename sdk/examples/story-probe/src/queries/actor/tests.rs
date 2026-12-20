use super::*;
use std::cell::RefCell;

const ID: &str = "11111111-2222-3333-4444-555555555555";
const OTHER: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const POINT: [f32; 3] = [5.75, -0.0009765625, 0.25];

pub(super) fn fixture() -> (Value, Value) {
    let config: Value = serde_json::from_slice(inventory::EXPERIMENT).unwrap();
    let items=crate::kit::ITEMS.map(|role|{
        let name=format!("{role:?}");
        let id=&config["initial_inventory"][&name];
        json!({"role":name,"template":role.root(),"actual":role.root(),"owner":config["host"],"count":u32::from(!id.is_null()),"instance":id})
    });
    let position = [3.75, -0.0009765625, 2.25];
    let report = json!({"inventory":{"completed":true,"items":items},"GetPosition":position,
        "staging":{"completed":true,"IsControlled":1,"anchor":config["host"],"step":"FindValidPosition",
        "position":position,"radius":RADIUS,"valid":POINT,"avoid_danger":1}});
    (config, report)
}

#[test]
fn creation_requires_exact_baseline_and_prevalidated_placement() {
    let (config, report) = fixture();
    assert!(Trial::arm(&config, &report, 1).is_ok());
    for key in [
        "anchor",
        "IsControlled",
        "position",
        "completed",
        "step",
        "valid",
        "radius",
        "avoid_danger",
    ] {
        let mut changed = report.clone();
        changed["staging"][key] = Value::Null;
        assert!(Trial::arm(&config, &changed, 1).is_err(), "{key}");
    }
    for point in [
        json!([5.75, 0.0, -4.0]),
        report["GetPosition"].clone(),
        json!([0, 0]),
    ] {
        let mut changed = report.clone();
        changed["staging"]["valid"] = point;
        assert!(Trial::arm(&config, &changed, 1).is_err());
    }
    let mut changed = report;
    changed["inventory"]["items"][0]["count"] = json!(3);
    assert!(Trial::arm(&config, &changed, 1).is_err());
}

#[test]
fn create_once_even_for_nested_reordered_or_duplicate_notifications() {
    let (c, r) = fixture();
    for nested in 0..=2 {
        for first in [false, true] {
            let mut t = Trial::arm(&c, &r, 1).unwrap();
            assert_eq!(t.begin(), Some(Phase::Creating));
            for i in 0..=2 {
                if i < 2 || nested == 2 {
                    assert_eq!(t.begin(), None);
                }
                if i == nested {
                    t.created(ID).unwrap()
                }
                if i < 2 {
                    let signal = Signal {
                        instance: ID.into(),
                        entry: (i == 0) == first,
                    };
                    assert!(t.signal(&signal).unwrap());
                    assert!(!t.signal(&signal).unwrap());
                }
            }
            assert_eq!(t.begin(), Some(Phase::Verifying));
            assert_eq!(t.begin(), None);
            assert!(t.created(ID).is_err());
            t.phase = Phase::Retired;
            assert_eq!(t.begin(), None);
        }
    }
}

#[test]
fn require_returned_actor_and_both_events_to_identify_one_instance() {
    let (c, r) = fixture();
    let mut t = Trial::arm(&c, &r, 2).unwrap();
    t.begin();
    assert!(t.clone().created(TEMPLATE).is_err());
    assert!(t.clone().created(&t.host).is_err());
    assert!(
        t.signal(&Signal {
            instance: ID.into(),
            entry: true
        })
        .unwrap()
    );
    assert!(t.clone().created(OTHER).is_err());
    t.created(ID).unwrap();
    assert_eq!(t.begin(), None);
    assert!(
        t.signal(&Signal {
            instance: OTHER.into(),
            entry: false
        })
        .is_err()
    );
    assert_eq!(t.begin(), None);
}

#[derive(Default)]
struct Trace {
    values: Vec<(u16, u64)>,
    invalid: bool,
    destroyed: u32,
    released: u32,
    failed: bool,
}
thread_local! {static TRACE:RefCell<Trace>=RefCell::default();}
unsafe extern "system" fn construct(p: *mut Node) -> *mut Node {
    p
}
unsafe extern "system" fn set_type(p: *mut Node, tag: u16) {
    unsafe { (*p).tag = tag }
}
unsafe extern "system" fn set_string(p: *mut Node, s: *const u8) {
    let s = unsafe { CStr::from_ptr(s.cast()) }.to_bytes();
    unsafe {
        (*p).value = if s == TEMPLATE.as_bytes() {
            100
        } else if s == FINISHED.as_bytes() {
            200
        } else {
            0
        }
    };
}
unsafe extern "system" fn destroy(p: *mut Node) {
    let n = unsafe { &*p };
    TRACE.with_borrow_mut(|t| {
        t.destroyed += 1;
        t.invalid |= !n.next.is_null();
        if matches!(n.tag, 4 | 5) && n.value != 0 {
            t.released += 1;
            t.invalid |= !matches!(n.value, 100 | 200);
        }
    });
}
unsafe extern "system" fn query(handle: u32, mut p: *mut Node) -> u8 {
    TRACE.with_borrow_mut(|t| {
        t.invalid |= handle != 0x80000fda;
        for i in 0..8 {
            if p.is_null() {
                t.invalid = true;
                return 0;
            }
            let n = unsafe { &mut *p };
            t.values.push((n.tag, n.value));
            if i == 7 {
                n.value = c"Temp_11111111-2222-3333-4444-555555555555".as_ptr() as u64
            }
            p = n.next;
        }
        t.invalid |= !p.is_null();
        u8::from(!t.failed)
    })
}

#[test]
fn temporary_spawn_uses_fixed_flags_one_marker_and_borrowed_output() {
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string,
        query,
    };
    for failed in [false, true] {
        TRACE.with_borrow_mut(|t| t.failed = failed);
        let result = create(&methods, POINT);
        if failed {
            assert!(result.is_err())
        } else {
            assert_eq!(result.unwrap(), ID)
        }
        let t = TRACE.take();
        let real = |x: f32| (3, u64::from(x.to_bits()));
        assert_eq!(
            t.values,
            vec![
                (5, 100),
                real(POINT[0]),
                real(POINT[1]),
                real(POINT[2]),
                (1, 1),
                (1, 1),
                (4, 200),
                (5, 0)
            ]
        );
        assert!(!t.invalid);
        assert_eq!((t.destroyed, t.released), (8, 2));
    }
}

#[test]
fn events_are_joined_by_template_region_and_fixed_marker() {
    let actor = CString::new(ID).unwrap();
    let template = CString::new(TEMPLATE).unwrap();
    let marker = CString::new(FINISHED).unwrap();
    let name = c"Basic_Level_A";
    let check = |arg: &CStr, entry: bool, external: u8, region: &str| {
        let mut last = Node {
            tag: 4,
            external: 1,
            value: name.as_ptr() as u64,
            ..Default::default()
        };
        let mut mid = Node {
            tag: if entry { 19 } else { 4 },
            external,
            value: arg.as_ptr() as u64,
            next: if entry {
                &mut last
            } else {
                std::ptr::null_mut()
            },
            ..Default::default()
        };
        let first = Node {
            tag: 5,
            external: 1,
            value: actor.as_ptr() as u64,
            next: &mut mid,
            ..Default::default()
        };
        signal(
            if entry {
                ENTERED.handle()
            } else {
                MARKER.handle()
            },
            std::ptr::from_ref(&first) as usize,
            region,
        )
    };
    let region = name.to_str().unwrap();
    assert!(check(&template, true, 1, "other").unwrap().is_none());
    assert!(check(&template, true, 1, region).unwrap().unwrap().entry);
    assert!(check(&template, false, 1, region).unwrap().is_none());
    let event = check(&marker, false, 1, region).unwrap().unwrap();
    assert_eq!(event.instance, ID);
    assert!(!event.entry);
    assert!(check(&marker, false, 0, region).is_err());
    let mut t = Trial::arm(&fixture().0, &fixture().1, 3).unwrap();
    t.begin();
    t.phase = Phase::Retired;
    assert!(t.created(ID).is_err());
    assert_eq!(t.instance.as_deref(), Some(ID));
    assert_eq!(t.begin(), None);
}

#[test]
fn reload_checks_owner_and_absence_without_issuing_any_command() {
    unsafe extern "system" fn check(handle: u32, p: *mut Node) -> u8 {
        let n = unsafe { &*p };
        let v = if handle == Read::Controlled.handle() && n.value == 100 {
            1
        } else if handle == Read::Exists.handle() && n.value == 200 {
            u64::from(TRACE.with_borrow(|t| t.failed))
        } else {
            return 0;
        };
        unsafe { (*n.next).value = v };
        1
    }
    let methods = Methods {
        construct,
        destroy,
        set_type,
        set_string,
        query: check,
    };
    let game = driver::View {
        methods: &methods,
        current: &|| Ok(()),
    };
    for remains in [false, true] {
        let mut out = json!({});
        TRACE.with_borrow_mut(|t| t.failed = remains);
        let host = CString::new(TEMPLATE).unwrap();
        let created = CString::new(FINISHED).unwrap();
        let result = game.restored(&host, &created, &mut out);
        assert_eq!(result.is_err(), remains);
        assert_eq!(out["Exists"], u64::from(remains));
        assert_eq!(out["IsControlled"], 1);
        TRACE.take();
    }
}
