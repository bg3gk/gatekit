//! Independent SDL provider for the native side of the application table.
//! No OS device, SDL driver, private Host handle or Host event queue is
//! used to construct the native list or produce its events.
use super::*;
use std::ffi::c_void;
use std::ptr::{null_mut, without_provenance_mut};

type Handle = *mut c_void;

struct Pad {
    instance: i32,
    player: i32,
    opened: bool,
    down: u8,
}

impl Pad {
    fn handle(&self) -> Handle {
        without_provenance_mut(self.instance as usize + 1)
    }
    fn joystick(&self) -> Handle {
        without_provenance_mut(self.instance as usize + (1 << 32))
    }
}

static LIST: Mutex<Vec<Pad>> = Mutex::new(Vec::new());
fn list() -> MutexGuard<'static, Vec<Pad>> {
    LIST.lock().unwrap()
}

extern "C" fn count() -> i32 {
    list().len() as i32
}
extern "C" fn instance(i: i32) -> i32 {
    list().get(i as usize).map_or(-1, |p| p.instance)
}
extern "C" fn player(i: i32) -> i32 {
    list().get(i as usize).map_or(-1, |p| p.player)
}
extern "C" fn open(i: i32) -> Handle {
    list().get_mut(i as usize).map_or(null_mut(), |p| {
        p.opened = true;
        p.handle()
    })
}
extern "C" fn close(h: Handle) {
    if let Some(p) = list().iter_mut().find(|p| p.handle() == h) {
        p.opened = false;
    }
}
extern "C" fn by_id(id: i32) -> Handle {
    list()
        .iter()
        .find(|p| p.opened && p.instance == id)
        .map_or(null_mut(), Pad::handle)
}
extern "C" fn by_player(slot: i32) -> Handle {
    list()
        .iter()
        .find(|p| p.opened && p.player == slot)
        .map_or(null_mut(), Pad::handle)
}
extern "C" fn button(h: Handle, key: i32) -> u8 {
    list()
        .iter()
        .find(|p| p.opened && p.handle() == h && key == 0)
        .map_or(0, |p| p.down)
}
extern "C" fn raw(h: Handle) -> Handle {
    list()
        .iter()
        .find(|p| p.opened && p.handle() == h)
        .map_or(null_mut(), Pad::joystick)
}
extern "C" fn raw_player(h: Handle) -> i32 {
    list()
        .iter()
        .find(|p| p.opened && p.joystick() == h)
        .map_or(-1, |p| p.player)
}
extern "C" fn raw_id(h: Handle) -> i32 {
    list()
        .iter()
        .find(|p| p.opened && p.joystick() == h)
        .map_or(-1, |p| p.instance)
}
extern "C" fn raw_by_player(slot: i32) -> Handle {
    raw(by_player(slot))
}
extern "C" fn raw_by_id(id: i32) -> Handle {
    raw(by_id(id))
}

pub(super) fn provide(table: &mut [usize; 844]) {
    table[158] = count as *const () as usize;
    table[583] = instance as *const () as usize;
    table[652] = player as *const () as usize;
    table[103] = open as *const () as usize;
    table[117] = close as *const () as usize;
    table[551] = by_id as *const () as usize;
    table[686] = by_player as *const () as usize;
    table[116] = button as *const () as usize;
    table[106] = raw as *const () as usize;
    table[653] = raw_player as *const () as usize;
    table[167] = raw_id as *const () as usize;
    table[688] = raw_by_player as *const () as usize;
    table[552] = raw_by_id as *const () as usize;
}

pub(super) unsafe fn exercise(table: &[usize; 844], mut queue: impl FnMut(&mut Event)) {
    macro_rules! api {
        ($slot:literal, ($($ty:ty),*) -> $ret:ty) => {
            std::mem::transmute::<usize,unsafe extern "C" fn($($ty),*) -> $ret>(table[$slot])
        };
    }
    let mut native = |kind: u32, which: i32| {
        let mut record = Event([0; 56]);
        record.0[..4].copy_from_slice(&kind.to_ne_bytes());
        record.0[4..8].copy_from_slice(&321u32.to_ne_bytes());
        record.0[8..12].copy_from_slice(&which.to_ne_bytes());
        record.0[13] = u8::from(kind == 0x651);
        let original = record.0;
        queue(&mut record);
        let result = unsafe { crate::player::virtual_input::sdl::event(record.0.as_mut_ptr(), 1) };
        assert_eq!(result, 1);
        assert_eq!(record.0, original);
    };
    unsafe {
        let total = api!(158, () -> i32);
        let index = api!(583, (i32) -> i32);
        let slot = api!(652, (i32) -> i32);
        let controller = api!(103, (i32) -> Handle);
        let release = api!(117, (Handle) -> ());
        let lookup = api!(551, (i32) -> Handle);
        let assigned = api!(686, (i32) -> Handle);
        let pressed = api!(116, (Handle, i32) -> u8);
        let owner = api!(654, (Handle) -> i32);
        let joystick = api!(106, (Handle) -> Handle);
        let joystick_player = api!(653, (Handle) -> i32);
        let assigned_joystick = api!(688, (i32) -> Handle);
        let joystick_instance = api!(167, (Handle) -> i32);
        let joystick_lookup = api!(552, (i32) -> Handle);
        let mut stream = Stream::default();

        // The first physical device even occupies our initial candidate ID.
        list().push(Pad {
            instance: FIRST_INSTANCE,
            player: 0,
            opened: false,
            down: 1,
        });
        native(0x653, 0);
        let first = controller(0);
        assert_eq!(total(), 1);
        let id = attach_public(0).unwrap()["instance"].as_i64().unwrap() as i32;
        assert_ne!(id, FIRST_INSTANCE);
        drain(&mut stream, 1);
        assert_eq!(total(), 2);
        assert_eq!(index(0), FIRST_INSTANCE);
        assert_eq!(index(1), id);
        assert_eq!(lookup(FIRST_INSTANCE), first);
        assert_eq!(pressed(first, 0), 1);
        assert_eq!(word(&pop(&mut stream).unwrap(), 8), 1);
        let package = controller(1);
        assert_eq!(lookup(id), package);
        let state = public::snapshot(0).unwrap();
        assert_eq!(state.id, id as u64);
        assert!(state.opened);
        assert_eq!(state.joystick, joystick(package) as usize);
        assert_eq!(status(0)["attached"], false);
        assert_eq!((assigned(0), assigned(1)), (first, null_mut()));
        assert_eq!((slot(0), slot(1), owner(package)), (0, -1, -1));
        assert_eq!(joystick_player(joystick(package)), -1);
        assert_eq!(joystick_lookup(id), joystick(package));
        assert_eq!(joystick_instance(joystick(package)), id);
        assert_eq!(joystick_player(joystick(first)), 0);
        assert_eq!(joystick_lookup(FIRST_INSTANCE), joystick(first));
        assert_eq!(assigned_joystick(0), joystick(first));
        assert!(assigned(-1).is_null());
        assert!(assigned_joystick(-1).is_null());

        // Native insert between the two add records shifts only the
        // pending device index. Both native player assignments win.
        list().push(Pad {
            instance: 43,
            player: 1,
            opened: false,
            down: 0,
        });
        native(0x653, 1);
        native(0x605, 1);
        let second = controller(1);
        assert_eq!(dequeued(&mut stream), [(0x605, 2)]);
        assert_eq!((total(), index(1), index(2)), (3, 43, id));
        assert_eq!((assigned(0), assigned(1)), (first, second));
        assert_eq!((slot(2), owner(package)), (-1, -1));
        assert_eq!(lookup(id), package);
        list()[1].down = 1;
        native(0x651, 43);
        release(first);
        assert!(lookup(FIRST_INSTANCE).is_null());
        list().remove(0);
        native(0x654, FIRST_INSTANCE);
        native(0x606, FIRST_INSTANCE);
        assert_eq!((total(), index(0), index(1)), (2, 43, id));
        assert_eq!((assigned(0), assigned(1)), (null_mut(), second));
        assert_eq!(owner(package), -1);
        assert_eq!(joystick_instance(joystick(second)), 43);
        assert_eq!(assigned_joystick(1), joystick(second));
        assert_eq!(joystick_player(joystick(second)), 1);
        assert_eq!(joystick_lookup(id), joystick(package));

        // Hold A on all three inputs. A developer release or disconnect
        // must leave the package and the native controller alone.
        let mut frame = VirtualFrame::default();
        frame.buttons.insert(Button::Gamepad(0));
        assert!(publish(0, &frame).is_err());
        assert!(detach(0).is_err());
        assert!(attach(0).is_err());
        devices().live[0].next = Sample::read(&frame).unwrap();
        drain(&mut stream, 2);
        assert_eq!(dequeued(&mut stream), [(0x651, id), (0x603, id)]);
        let dev_id = attach(1).unwrap()["instance"].as_i64().unwrap() as i32;
        drain(&mut stream, 3);
        assert_eq!(dequeued(&mut stream), [(0x653, 2), (0x605, 2)]);
        let dev = controller(2);
        assert!(matches!(
            public::snapshot(1),
            Err(gatekit_sdk::inapi::Error::Busy)
        ));
        assert_eq!((owner(dev), assigned(0), assigned(1)), (0, dev, second));
        publish(1, &frame).unwrap();
        drain(&mut stream, 4);
        assert_eq!(dequeued(&mut stream), [(0x651, dev_id), (0x603, dev_id)]);
        assert_eq!(
            (pressed(second, 0), pressed(package, 0), pressed(dev, 0)),
            (1, 1, 1)
        );
        list()[0].down = 0;
        native(0x652, 43);
        assert_eq!(
            (pressed(second, 0), pressed(package, 0), pressed(dev, 0)),
            (0, 1, 1)
        );
        list()[0].down = 1;
        native(0x651, 43);
        disconnect();
        drain(&mut stream, 5);
        assert_eq!(
            dequeued(&mut stream),
            [
                (0x652, dev_id),
                (0x604, dev_id),
                (0x654, dev_id),
                (0x606, dev_id)
            ]
        );
        assert_eq!(
            (pressed(second, 0), pressed(package, 0), pressed(dev, 0)),
            (1, 1, 0)
        );
        assert!(lookup(dev_id).is_null());
        assert_eq!(public::snapshot(0).unwrap().sample.buttons, 1);
        assert_eq!(public::snapshot(1).unwrap().id, 0);
        release(dev);
        devices().detach(0).unwrap();
        drain(&mut stream, 6);
        assert_eq!(
            dequeued(&mut stream),
            [(0x652, id), (0x604, id), (0x654, id), (0x606, id)]
        );
        assert_eq!(
            (total(), pressed(second, 0), pressed(package, 0)),
            (1, 1, 0)
        );
        release(package);
        assert_eq!(public::snapshot(0).unwrap().id, 0);
        list()[0].down = 0;
        native(0x652, 43);
        assert_eq!(pressed(second, 0), 0);
        release(second);
        assert!(!list()[0].opened);
        list().clear();
        native(0x654, 43);
        assert_eq!(total(), 0);

        // A late native collision takes priority even after a virtual
        // button has been queued. No synthetic edge may reach that ID.
        let id = attach(0).unwrap()["instance"].as_i64().unwrap() as i32;
        drain(&mut stream, 7);
        assert_eq!(dequeued(&mut stream), [(0x653, 0), (0x605, 0)]);
        let expired = controller(0);
        publish(0, &frame).unwrap();
        drain(&mut stream, 8);
        list().push(Pad {
            instance: id,
            player: 0,
            opened: false,
            down: 0,
        });
        native(0x653, 0);
        assert_eq!(total(), 1);
        let replacement = controller(0);
        assert_ne!(replacement, expired);
        assert!(dequeued(&mut stream).is_empty());
        release(expired);
        assert_eq!(lookup(id), replacement);
        assert_eq!(pressed(replacement, 0), 0);
        drain(&mut stream, 9);
        assert!(dequeued(&mut stream).is_empty());
        release(replacement);
        list().clear();
        native(0x654, id);
        assert_eq!(total(), 0);
        println!(
            "Mixed provider: initial and late ID collisions, native insert between adds, reindex, native removal, unassigned joystick, independent native/package/developer A holds and release verified"
        );
    }
}
