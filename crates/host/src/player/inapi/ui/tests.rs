use super::*;
use gatekit_sdk::inapi::UiKey;

fn request() -> (Request, notice::Watch<UiBatch>) {
    let (signal, watch) = notice::channel(None);
    (
        Request {
            queued: Instant::now(),
            query: UiQuery::Surfaces,
            scope: Scope {
                world: 1,
                binding: 2,
            },
            signal,
        },
        watch,
    )
}

#[test]
fn non_shared_and_malformed_keys_are_refused_before_dispatch() {
    let key = UiKey {
        generation: 1,
        id: 1,
        player: 1,
    };
    assert_eq!(validate(&UiQuery::Read { key }), Err(Error::Unavailable));
    assert_eq!(
        validate(&UiQuery::Children { key, offset: 0 }),
        Err(Error::Unavailable)
    );
    assert_eq!(
        validate(&UiQuery::Read {
            key: UiKey { id: 0, ..key }
        }),
        Err(Error::Invalid)
    );
}

#[test]
fn saturation_is_busy_and_dropped_receivers_reclaim_their_slots() {
    let mut queue = VecDeque::new();
    let mut live = Vec::new();
    for _ in 0..LIMIT {
        let (r, w) = request();
        enqueue(&mut queue, r).unwrap();
        live.push(w);
    }
    let (extra, _watch) = request();
    assert_eq!(enqueue(&mut queue, extra), Err(Error::Busy));
    let removed = queue.back().unwrap().signal.clone();
    live.pop();
    let (next, mut watch) = request();
    enqueue(&mut queue, next).unwrap();
    assert_eq!(queue.len(), LIMIT);
    assert!(removed.upgrade().is_none());
    assert!(watch.take().is_none());
    let tx = queue.pop_back().unwrap().signal.upgrade().unwrap();
    tx.send(Err(Error::Stale));
    tx.send(Err(Error::Changed));
    assert_eq!(watch.take(), Some(Err(Error::Stale)));
    assert!(watch.take().is_none());
}

#[test]
fn expired_worker_and_late_publication_cannot_feed_a_replacement() {
    let (old, worker) = request();
    let admitted = old.signal.upgrade().unwrap();
    assert_eq!(worker.receive(Duration::ZERO), Err(Error::Busy));
    let (next, mut watch) = request();
    admitted.send(Err(Error::Internal));
    assert!(watch.take().is_none());
    next.signal.upgrade().unwrap().send(Err(Error::Unavailable));
    assert_eq!(watch.take(), Some(Err(Error::Unavailable)));
}

#[test]
fn distinct_searches_keep_their_recipients_after_cancellation() {
    use gatekit_sdk::inapi::UiFind;
    let mut queue = VecDeque::new();
    let mut watchers = Vec::new();
    for name in ["left", "discard", "right"] {
        let (mut request, watch) = request();
        request.query = UiQuery::Find(UiFind::new("Page", name, "button").unwrap());
        enqueue(&mut queue, request).unwrap();
        watchers.push(watch);
    }
    drop(watchers.remove(1));
    for (index, request) in queue.into_iter().enumerate() {
        let Some(sender) = request.signal.upgrade() else {
            assert_eq!(index, 1);
            continue;
        };
        let UiQuery::Find(filter) = request.query else {
            panic!()
        };
        sender.send(Err(match filter.name() {
            "left" => Error::Stale,
            "right" => Error::Capacity,
            _ => panic!(),
        }));
    }
    assert_eq!(watchers[1].take(), Some(Err(Error::Capacity)));
    assert_eq!(watchers[0].take(), Some(Err(Error::Stale)));
}

#[test]
fn listener_requires_resident_writable_pages_including_the_last_byte() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };
    // Two private, committed x64 Windows pages. Touch both before querying
    // residency. Protect only the second one and test a straddling delegate.
    unsafe {
        let base = VirtualAlloc(
            std::ptr::null(),
            8192,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        assert!(!base.is_null());
        let second = base.cast::<u8>().add(4096);
        base.cast::<u8>().write_volatile(1);
        second.write_volatile(1);
        let end = second as usize;
        assert!(identity::writable_member(end - 16));
        let mut old = 0;
        assert_ne!(
            VirtualProtect(second.cast(), 4096, PAGE_READONLY, &mut old),
            0
        );
        assert!(identity::writable_member(end - 32));
        assert!(!identity::writable_member(end - 31));
        assert!(!identity::writable_member(end));
        assert_ne!(VirtualFree(base, 0, MEM_RELEASE), 0);
    }
    assert!(!identity::writable_member(usize::MAX));
}
