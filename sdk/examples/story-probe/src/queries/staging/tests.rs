use super::*;
use std::cell::{Cell, RefCell};

const HOST: &CStr = c"Host_11111111-2222-3333-4444-555555555555";
const COPY: u64 = 0x2000;
const XYZ: [f32; 3] = [-3.25, 2.5, 11.0];
#[derive(Default, Copy, Clone)]
enum Fault {
    #[default]
    None,
    Declined,
    Nonfinite,
    BadTag,
    Replaced,
}
#[derive(Default)]
struct Trace {
    called: usize,
    bad_shape: bool,
    tags: Vec<(u16, u64)>,
    destroyed: usize,
    released: usize,
}
thread_local! {
    static TRACE: RefCell<Trace>=RefCell::default();
    static FAULT:Cell<Fault>=Cell::default();
}
unsafe extern "system" fn construct(node: *mut Node) -> *mut Node {
    node
}
unsafe extern "system" fn set_type(node: *mut Node, tag: u16) {
    unsafe {
        (*node).tag = tag;
    }
}
unsafe extern "system" fn set_string(node: *mut Node, s: *const u8) {
    if unsafe { CStr::from_ptr(s.cast()) } == HOST {
        unsafe {
            (*node).value = COPY;
        }
    }
}
unsafe extern "system" fn destroy(node: *mut Node) {
    let n = unsafe { &*node };
    TRACE.with_borrow_mut(|t| {
        t.destroyed += 1;
        t.bad_shape |= !n.next.is_null();
        if n.tag == 5 {
            t.bad_shape |= n.value != COPY;
            t.released += 1;
        }
    });
}
unsafe extern "system" fn query(handle: u32, mut p: *mut Node) -> u8 {
    TRACE.with_borrow_mut(|t| {
        t.called += 1;
        t.bad_shape |= handle != 0x800011ea;
        for i in 0..9 {
            if p.is_null() {
                t.bad_shape = true;
                return 0;
            }
            let n = unsafe { &mut *p };
            t.tags.push((n.tag, n.value));
            if i >= 6 {
                n.value = u64::from(XYZ[i - 6].to_bits());
            }
            match FAULT.get() {
                Fault::BadTag if i == 8 => n.tag = 4,
                Fault::Nonfinite if i == 6 => n.value = u64::from(f32::NAN.to_bits()),
                Fault::Replaced if i == 4 => n.value = 0x7777,
                _ => (),
            }
            p = n.next;
        }
        t.bad_shape |= !p.is_null();
        u8::from(!matches!(FAULT.get(), Fault::Declined))
    })
}

fn methods() -> Methods {
    Methods {
        query,
        set_type,
        construct,
        destroy,
        set_string,
    }
}

#[test]
fn mixed_real_position_request_has_one_owned_string_and_three_outputs() {
    let result = find(&methods(), [-5.5, 1.0, 10.0], HOST).unwrap();
    assert_eq!(result, XYZ);
    let t = TRACE.take();
    assert_eq!((t.called, t.destroyed, t.released), (1, 9, 1));
    assert!(!t.bad_shape);
    let real = |x: f32| (3, u64::from(x.to_bits()));
    assert_eq!(
        t.tags,
        vec![
            real(-5.5),
            real(1.0),
            real(10.0),
            real(4.0),
            (5, COPY),
            (1, 1),
            (3, 0),
            (3, 0),
            (3, 0)
        ]
    );
}

#[test]
fn invalid_coordinates_never_dispatch_and_changed_output_never_releases_the_wrong_memory() {
    assert!(find(&methods(), [f32::INFINITY, 0.0, 1.0], HOST).is_err());
    assert_eq!(TRACE.take().called, 0);
    for fault in [
        Fault::Declined,
        Fault::BadTag,
        Fault::Nonfinite,
        Fault::Replaced,
    ] {
        FAULT.set(fault);
        assert!(find(&methods(), XYZ, HOST).is_err());
        let t = TRACE.take();
        assert_eq!((t.called, t.destroyed, t.released), (1, 9, 1));
        assert!(!t.bad_shape);
    }
}
