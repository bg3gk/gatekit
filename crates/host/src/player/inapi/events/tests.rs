use super::*;

const A: &str = "example/first";
const B: &str = "example/second";
const SESSION: u64 = (1 << 60) + 1;

fn same(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 == b.0
}

#[test]
fn registration_and_publication_have_one_order_even_across_replacement() {
    let mut stream = Stream::default();
    stream.publish(Ok(None), same);
    let a = stream.register(A, 1, SESSION).unwrap();
    let old = (101, 102);
    let revised = (101, 103);
    let new = (104, 105);
    assert_eq!(stream.publish(Ok(Some(old)), same), 1);
    let b = stream.register(B, 1, SESSION).unwrap();
    assert_eq!(stream.publish(Ok(Some(old)), same), 0);
    assert!(matches!(stream.read(A, a, 0), Ok(Some((1, Change::Appeared(o)))) if o == old));
    assert!(matches!(stream.read(B, b, 0), Err(Error::Invalid)));
    assert!(matches!(stream.read(B, b, 1), Ok(None)));
    assert_eq!(stream.publish(Ok(Some(revised)), same), 1);
    assert_eq!(stream.publish(Ok(Some(new)), same), 2);
    assert_eq!(stream.publish(Ok(None), same), 1);
    assert_eq!(stream.publish(Ok(None), same), 0);
    for (owner, id) in [(A, a), (B, b)] {
        assert!(
            matches!(stream.read(owner, id, 1), Ok(Some((2, Change::Changed(o)))) if o == revised)
        );
        assert!(
            matches!(stream.read(owner, id, 2), Ok(Some((3, Change::Ended(o)))) if o == revised)
        );
        assert!(
            matches!(stream.read(owner, id, 3), Ok(Some((4, Change::Appeared(o)))) if o == new)
        );
        assert!(matches!(stream.read(owner, id, 4), Ok(Some((5, Change::Ended(o)))) if o == new));
        assert!(matches!(stream.read(owner, id, 5), Ok(None)));
        assert!(matches!(stream.read(owner, id, 6), Err(Error::Invalid)));
    }
}

#[test]
fn only_the_lagging_reader_resets_and_can_resume_from_the_returned_position() {
    let mut stream = Stream::default();
    stream.publish(Ok(Some((1, 1))), same);
    let slow = stream.register(A, 1, SESSION).unwrap();
    let fast = stream.register(B, 1, SESSION).unwrap();
    for after in 0..=HISTORY as u64 {
        let revised = (1, after + 2);
        assert_eq!(stream.publish(Ok(Some(revised)), same), 1);
        assert!(matches!(stream.read(B, fast, after),
            Ok(Some((p, Change::Changed(o)))) if p == after + 1 && o == revised));
        if after + 1 == HISTORY as u64 {
            assert!(matches!(
                stream.read(A, slow, 0),
                Ok(Some((1, Change::Changed((1, 2)))))
            ));
        }
    }
    assert_eq!(stream.history.len(), HISTORY);
    let Some((position, Change::Gap(snapshot))) = stream.read(A, slow, 0).unwrap() else {
        panic!("lost history must be explicit");
    };
    assert_eq!(position, HISTORY as u64 + 1);
    assert_eq!(snapshot, Ok(Some((1, position + 1))));
    stream.publish(Ok(None), same);
    assert!(
        matches!(stream.read(A, slow, position), Ok(Some((p, Change::Ended(o))))
        if p == position + 1 && Some(o) == snapshot.unwrap())
    );
}

#[test]
fn source_loss_does_not_infer_an_end_or_an_empty_snapshot() {
    let mut stream = Stream::default();
    stream.publish(Ok(Some((1, 2))), same);
    let id = stream.register(A, 1, SESSION).unwrap();
    assert_eq!(stream.publish(Err(Error::Unavailable), same), 1);
    assert_eq!(stream.publish(Err(Error::Unavailable), same), 0);
    assert_eq!(stream.publish(Ok(None), same), 1);
    assert!(matches!(
        stream.read(A, id, 0),
        Ok(Some((1, Change::Gap(Err(Error::Unavailable)))))
    ));
    assert!(matches!(
        stream.read(A, id, 1),
        Ok(Some((2, Change::Gap(Ok(None)))))
    ));
}

#[test]
fn owner_replacement_drops_all_its_readers_and_keeps_the_other_owners_history() {
    let mut stream = Stream::default();
    stream.publish(Ok(None), same);
    let a = stream.register(A, 1, SESSION).unwrap();
    let sibling = stream.register(A, 1, SESSION).unwrap();
    let b = stream.register(B, 1, SESSION).unwrap();
    assert_eq!(stream.remove(B, a), Err(Error::Stale));
    stream.publish(Ok(Some((1, 2))), same);
    stream.disconnect(A);
    let replacement = stream.register(A, 1, SESSION).unwrap();
    for id in [a, sibling] {
        assert_ne!(id, replacement);
        assert!(matches!(stream.read(A, id, 0), Err(Error::Stale)));
    }
    assert!(matches!(
        stream.read(A, replacement, 0),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        stream.read(B, b, 0),
        Ok(Some((1, Change::Appeared((1, 2)))))
    ));
    stream.disconnect(A);
    stream.disconnect(B);
    assert!(!stream.active());
    assert!(stream.history.is_empty());
    assert_eq!(stream.publish(Ok(None), same), 0);
}

#[test]
fn capacity_and_exhausted_identifiers_cannot_evict_or_alias_another_reader() {
    let mut stream = Stream::default();
    stream.publish(Ok(None), same);
    assert_eq!(
        stream.register(&"x".repeat(OWNER_BYTES + 1), 1, SESSION),
        Err(Error::Invalid)
    );
    let a = stream.register(A, 1, SESSION).unwrap();
    for _ in 1..READERS {
        stream.register(B, 1, SESSION).unwrap();
    }
    assert_eq!(stream.register(B, 1, SESSION), Err(Error::Capacity));
    assert!(matches!(stream.read(A, a, 0), Ok(None)));
    stream.disconnect(B);
    stream.last_id = u64::MAX;
    assert_eq!(stream.register(B, 1, SESSION), Err(Error::Capacity));
    stream.position = u64::MAX;
    stream.publish(Ok(Some((1, 2))), same);
    assert!(matches!(stream.read(A, a, 0), Err(Error::Stale)));
}
