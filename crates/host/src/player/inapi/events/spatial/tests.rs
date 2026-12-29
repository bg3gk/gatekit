use super::*;

#[test]
fn off_stage_is_a_plain_exit_and_an_already_ready_cursor_needs_no_signal() {
    let mut s = Stream::default();
    let actor = row(9, 0., 0.);
    let first = start(&mut s, &[actor]);
    let visible = |off_stage| {
        crate::player::inapi::placed(true, false, false, false, off_stage)
            .map(|_| actor)
            .into_iter()
            .collect()
    };
    s.membership(Ok(visible(true)), |_| false);
    let ready = Arc::new(AtomicBool::new(false));
    assert!(
        s.arm(
            "A",
            first,
            Signal::Inspector(Wake::new().unwrap(), ready.clone())
        )
        .unwrap()
    );
    let next = s.spatial_change("A", first).unwrap().unwrap();
    assert_eq!(
        next.event,
        Event::Changed {
            entered: vec![],
            left: vec![actor],
            removed: vec![]
        }
    );
    s.membership(Ok(visible(false)), |_| false);
    assert!(!ready.load(Ordering::Acquire));
    assert_eq!(
        s.spatial_change("A", next.cursor).unwrap().unwrap().event,
        Event::Changed {
            entered: vec![actor],
            left: vec![],
            removed: vec![]
        }
    );
}

#[test]
fn a_registration_racing_a_change_sees_it_once() {
    let mut s = Stream::default();
    let a = start(&mut s, &[]);
    let actor = row(99, 1., 0.);
    let shared = std::sync::Mutex::new(s);
    let b = std::thread::scope(|scope| {
        scope.spawn(|| observed(&mut shared.lock().unwrap(), 0., &[actor]));
        shared
            .lock()
            .unwrap()
            .start_spatial("B", 4, 8, &mut 1)
            .unwrap()
    });
    let s = shared.into_inner().unwrap();
    let delta = s.spatial_change("A", a).unwrap().unwrap();
    if b.cursor.position == a.position {
        assert_eq!(b.event, Event::Snapshot(vec![]));
        assert_eq!(
            s.spatial_change("B", b.cursor).unwrap().unwrap().event,
            delta.event
        );
    } else {
        assert_eq!(b.event, Event::Snapshot(vec![actor]));
        assert_eq!(s.spatial_change("B", b.cursor), Ok(None));
    }
}
use gatekit_sdk::inapi::{CHARACTER, Sphere};

fn row(instance: u64, x: f32, y: f32) -> Found {
    Found {
        instance,
        x,
        y,
        z: 0.0,
        kind: CHARACTER,
        uuid: [0; 16],
    }
}
fn observed(stream: &mut Stream<Event>, center: f32, rows: &[Found]) {
    let sphere = Sphere {
        x: center,
        y: 0.,
        z: 0.,
        radius: 3.,
    };
    stream.membership(
        Ok(rows
            .iter()
            .copied()
            .filter(|v| sphere.contains([v.x, v.y, v.z]))
            .collect()),
        |_| false,
    );
}
fn start(stream: &mut Stream<Event>, rows: &[Found]) -> SpatialCursor {
    observed(stream, 0., rows);
    let initial = stream.start_spatial("A", 4, 8, &mut 0).unwrap();
    assert_eq!(initial.event, Event::Snapshot(rows.to_vec()));
    initial.cursor
}
fn wait(stream: &mut Stream<Event>, cursor: SpatialCursor) -> Arc<AtomicBool> {
    let ready = Arc::new(AtomicBool::new(false));
    let signal = Signal::Inspector(Wake::new().unwrap(), ready.clone());
    assert!(!stream.arm("A", cursor, signal).unwrap());
    ready
}
#[test]
fn moving_sphere_coalesces_between_observations_and_preserves_previous_coordinates() {
    let mut s = Stream::default();
    let a = row(1, 0., 0.);
    let b = row(2, 0., 3.);
    let c = row(3, 4., 0.);
    let cursor = start(&mut s, &[a, b]);
    let ready = wait(&mut s, cursor);
    let inside = Found {
        uuid: [10; 16],
        ..row(2, 0., 2.99)
    };
    observed(&mut s, 0., &[c, inside, a]);
    // The same third instance crossed the sphere between publications.
    observed(&mut s, 0., &[a, inside, row(3, -4., 0.)]);
    assert_eq!(s.spatial_change("A", cursor), Ok(None));
    assert!(!ready.load(Ordering::Acquire));
    observed(&mut s, 1., &[c, a, inside]);
    assert!(ready.load(Ordering::Acquire));
    let update = s.spatial_change("A", cursor).unwrap().unwrap();
    assert_eq!(
        update.event,
        Event::Changed {
            entered: vec![c],
            left: vec![inside],
            removed: vec![]
        }
    );
    assert_eq!(update.cursor.position, 1);
    assert_eq!(s.spatial_change("A", update.cursor), Ok(None));
}

#[test]
fn late_reader_salt_reuse_and_reader_cancellation_are_independent() {
    let mut s = Stream::default();
    let a = start(&mut s, &[]);
    let old = row(0x100000012, 0., 0.);
    let new = row(0x200000012, 0., 0.);
    observed(&mut s, 0., &[old]);
    let b = s.start_spatial("B", 4, 8, &mut 1).unwrap();
    assert_eq!(b.event, Event::Snapshot(vec![old]));
    assert_eq!(s.spatial_change("B", b.cursor), Ok(None));
    let after = s.spatial_change("A", a).unwrap().unwrap().cursor;
    let ready = wait(&mut s, after);
    s.membership(Ok(vec![new]), |id| id == old.instance);
    assert!(ready.load(Ordering::Acquire));
    let event = Event::Changed {
        entered: vec![new],
        left: vec![],
        removed: vec![old],
    };
    assert_eq!(s.spatial_change("A", after).unwrap().unwrap().event, event);
    let seen = s.spatial_change("B", b.cursor).unwrap().unwrap();
    assert_eq!(seen.event, event);
    let pending = wait(
        &mut s,
        SpatialCursor {
            id: a.id,
            ..seen.cursor
        },
    );
    assert_eq!(s.release("B", a.id), Err(Error::Stale));
    s.release("A", a.id).unwrap();
    assert!(pending.load(Ordering::Acquire));
    assert_eq!(s.spatial_change("A", a), Err(Error::Stale));
    observed(&mut s, 0., &[]);
    assert!(s.spatial_change("B", seen.cursor).unwrap().is_some());
}

#[test]
fn source_loss_duplicate_rows_and_overflow_require_a_new_baseline() {
    let mut s = Stream::default();
    let a = row(1, 0., 0.);
    let first = start(&mut s, &[a]);
    s.membership(Err(Error::Unavailable), |_| false);
    observed(&mut s, 0., &[a, a]);
    let gap = s.spatial_change("A", first).unwrap().unwrap();
    assert_eq!(gap.event, Event::Gap(Err(Error::Unavailable)));
    assert_eq!(s.spatial_change("A", gap.cursor), Ok(None));
    observed(&mut s, 0., &[]);
    assert_eq!(
        s.spatial_change("A", gap.cursor).unwrap().unwrap().event,
        Event::Gap(Ok(vec![]))
    );
    for _ in 0..HISTORY {
        observed(&mut s, 0., &[a]);
        observed(&mut s, 0., &[]);
    }
    let recovered = s.spatial_change("A", first).unwrap().unwrap();
    assert_eq!(recovered.event, Event::Gap(Ok(vec![])));
    assert!(recovered.follows(Some(first)));
    for stale in [
        SpatialCursor { world: 5, ..first },
        SpatialCursor {
            session: 9,
            ..first
        },
    ] {
        assert_eq!(s.spatial_change("A", stale), Err(Error::Stale));
    }
}

#[test]
fn terminal_signal_survives_overflow_and_cannot_be_rearmed() {
    for end in [Event::CenterLost, Event::WorldEnded] {
        let mut s = Stream::default();
        let first = start(&mut s, &[]);
        for i in 1..=HISTORY {
            observed(&mut s, 0., &[row(i as u64, 0., 0.)]);
        }
        s.finish(end.clone());
        observed(&mut s, 0., &[]);
        let last = s.spatial_change("A", first).unwrap().unwrap();
        assert_eq!(last.event, end);
        assert_eq!(s.spatial_change("A", last.cursor), Err(Error::Stale));
        assert_eq!(s.start_spatial("B", 4, 8, &mut 1), Err(Error::Stale));
    }
}
