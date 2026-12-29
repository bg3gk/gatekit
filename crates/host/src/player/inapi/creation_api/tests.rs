use super::*;
use crate::player::inapi::{Query, ui_watch::HISTORY};
use gatekit_sdk::{
    self as sdk,
    inapi::{CREATION_MAX_BYTES, CreationGroup, CreationTicket, CreationWatch},
};

type Book = crate::player::inapi::ui_watch::Book<Policy>;
const OWNER: &str = "native:example/editor:1";
const OTHER: &str = "native:example/editor:2";

fn menu() -> Creation {
    Creation {
        revision: 0,
        player: 0,
        page: CreationPage::MainMenu,
        group: CreationGroup::Menu,
        modal: None,
        selected: None,
        displayed: None,
        available: vec![],
    }
}

fn editor(selected: &str) -> Creation {
    Creation {
        page: CreationPage::CharacterCreation,
        player: 3,
        group: CreationGroup::Appearance,
        selected: Some(selected.into()),
        displayed: Some(format!("Identity: {selected}")),
        available: vec!["NextIdentity".into(), "PrevIdentity".into()],
        ..menu()
    }
}

fn show(book: &mut Book, row: Creation) {
    book.publish(&Ok(Some(creation_ui::fixture(row))));
}

fn select(row: &Creation) -> CreationAction {
    CreationAction {
        revision: row.revision,
        player: row.player,
        option: "NextIdentity".into(),
    }
}

#[test]
fn native_transport_has_exact_bounds_and_rejects_non_native_callers() {
    for (op, input, output) in [
        (sdk::INAPI_CREATION_READ, 0, CREATION_MAX_BYTES),
        (sdk::INAPI_CREATION_WATCH, 0, CreationWatch::SIZE + 1),
        (
            sdk::INAPI_CREATION_NEXT,
            CreationWatch::SIZE,
            CREATION_MAX_BYTES,
        ),
        (
            sdk::INAPI_CREATION_STOP,
            CreationWatch::SIZE,
            CreationWatch::SIZE + 1,
        ),
        (
            sdk::INAPI_CREATION_SUBMIT,
            CreationAction::SIZE,
            CreationTicket::SIZE + 1,
        ),
        (sdk::INAPI_CREATION_STATUS, CreationTicket::SIZE, 3),
    ] {
        let route = Query::for_request(op, input).unwrap();
        assert_eq!((route.input, route.output), (input, output));
        let mut bytes = vec![1; input];
        if op == sdk::INAPI_CREATION_SUBMIT {
            // A full string needs no zero padding.
            bytes[12] = u8::MAX;
        }
        for owner in ["", "wasm:example/editor:1"] {
            let reply = (route.invoke)(owner, &bytes).unwrap();
            let fixed = matches!(
                op,
                sdk::INAPI_CREATION_WATCH | sdk::INAPI_CREATION_STOP | sdk::INAPI_CREATION_SUBMIT
            );
            assert_eq!(reply.len(), if fixed { output } else { 1 });
            assert_eq!(reply[0], Error::Stale as u8);
            assert!(reply[1..].iter().all(|&byte| byte == 0));
        }
    }
}

#[test]
fn watch_retains_independent_choice_and_return_before_the_first_drain() {
    let mut book = Book::default();
    let watch = book.watch(OWNER).unwrap();
    assert_eq!(book.next(OWNER, watch), Err(Error::Busy));
    show(&mut book, menu());
    show(&mut book, menu());
    book.publish(&Ok(None));
    show(&mut book, editor("Male"));
    show(&mut book, editor("Female"));
    show(&mut book, editor("Male"));
    let main = book.next(OWNER, watch).unwrap().unwrap();
    assert_eq!(main.page, CreationPage::MainMenu);
    assert_eq!(main.player, 0);
    assert_eq!(book.next(OWNER, watch), Ok(None));
    let first = book.next(OWNER, watch).unwrap().unwrap();
    let changed = book.next(OWNER, watch).unwrap().unwrap();
    let restored = book.next(OWNER, watch).unwrap().unwrap();
    assert_eq!(first.selected.as_deref(), Some("Male"));
    assert_eq!(changed.selected.as_deref(), Some("Female"));
    assert_eq!(restored.selected, first.selected);
    assert_eq!(restored.displayed, first.displayed);
    assert!(first.revision < changed.revision && changed.revision < restored.revision);
    assert_eq!(book.submit(OWNER, select(&first)), Err(Error::Stale));
    assert_eq!(book.read(OWNER), Err(Error::Busy));
    show(&mut book, editor("Male"));
    assert_eq!(book.read(OWNER), Ok(Some(restored)));
    assert_eq!(book.next(OWNER, watch), Err(Error::Busy));
}

#[test]
fn group_modal_and_label_updates_are_distinct_from_selection() {
    let mut book = Book::default();
    let watch = book.watch(OWNER).unwrap();
    let mut row = editor("Male");
    row.available.clear();
    show(&mut book, row.clone());
    let first = book.next(OWNER, watch).unwrap().unwrap();
    assert_eq!(book.submit(OWNER, select(&first)), Err(Error::Unavailable));
    row.modal = Some("MessageBox".into());
    show(&mut book, row.clone());
    row.group = CreationGroup::Other;
    show(&mut book, row.clone());
    row.displayed = None;
    show(&mut book, row);
    let blocked = book.next(OWNER, watch).unwrap().unwrap();
    assert_eq!(blocked.modal.as_deref(), Some("MessageBox"));
    assert_eq!(blocked.selected, first.selected);
    assert_eq!(
        book.next(OWNER, watch).unwrap().unwrap().group,
        CreationGroup::Other
    );
    assert_eq!(book.next(OWNER, watch).unwrap().unwrap().displayed, None);
    assert_eq!(book.next(OWNER, watch), Err(Error::Busy));
}

#[test]
fn modal_after_submission_rejects_without_authorizing_dispatch() {
    let mut book = Book::default();
    let watch = book.watch(OWNER).unwrap();
    show(&mut book, editor("Male"));
    let row = book.next(OWNER, watch).unwrap().unwrap();
    let mut wrong = select(&row);
    wrong.player += 1;
    assert_eq!(book.submit(OWNER, wrong), Err(Error::Stale));
    let mut absent = select(&row);
    absent.option = "Disabled".into();
    assert_eq!(book.submit(OWNER, absent), Err(Error::Unavailable));
    let ticket = book.submit(OWNER, select(&row)).unwrap();
    assert_eq!(book.status(OWNER, ticket), Ok(CreationStatus::Pending));
    let mut blocked = editor("Male");
    blocked.modal = Some("MessageBox".into());
    blocked.available.clear();
    show(&mut book, blocked);
    assert!(book.commit(|_, _| panic!()).is_none());
    assert_eq!(
        book.status(OWNER, ticket),
        Ok(CreationStatus::Rejected(Error::Stale))
    );
    let blocked = book.next(OWNER, watch).unwrap().unwrap();
    assert_eq!(
        book.submit(OWNER, select(&blocked)),
        Err(Error::Unavailable)
    );
}

#[test]
fn dispatch_does_not_publish_a_choice_and_a_receipt_cannot_authorize_a_retry() {
    let mut book = Book::default();
    let watch = book.watch(OWNER).unwrap();
    show(&mut book, editor("Male"));
    let row = book.next(OWNER, watch).unwrap().unwrap();
    let ticket = book.submit(OWNER, select(&row)).unwrap();
    show(&mut book, editor("Male"));
    let work = book
        .commit(|owner, world| {
            assert_eq!((owner, world), (OWNER, 0));
            Ok(())
        })
        .unwrap();
    assert_eq!(work.action.option, "NextIdentity");
    work.receipt.set(CreationStatus::Dispatched).unwrap();
    assert_eq!(book.status(OWNER, ticket), Ok(CreationStatus::Dispatched));
    assert_eq!(book.next(OWNER, watch), Err(Error::Busy));
    assert_eq!(book.submit(OWNER, select(&row)), Err(Error::Stale));
    show(&mut book, editor("Female"));
    let changed = book.next(OWNER, watch).unwrap().unwrap();
    let mut back = select(&changed);
    back.option = "PrevIdentity".into();
    let _ = book.submit(OWNER, back).unwrap();
    book.retire(OWNER);
    assert!(book.commit(|_, _| panic!()).is_none());
    assert_eq!(book.status(OWNER, ticket), Err(Error::Stale));
    assert_eq!(book.next(OTHER, watch), Err(Error::Stale));
    assert!(!book.active());
}

#[test]
fn a_slow_reader_cannot_corrupt_another_packages_baseline() {
    let mut book = Book::default();
    let slow = book.watch(OWNER).unwrap();
    let fast = book.watch(OTHER).unwrap();
    for i in 0..=HISTORY {
        let selected = if i % 2 == 0 { "Male" } else { "Female" };
        show(&mut book, editor(selected));
        let row = book.next(OTHER, fast).unwrap().unwrap();
        assert_eq!(row.selected.as_deref(), Some(selected));
    }
    assert_eq!(book.next(OWNER, slow), Err(Error::Changed));
    assert_eq!(book.next(OTHER, fast), Err(Error::Busy));
    assert_eq!(book.stop(OTHER, slow), Err(Error::Stale));
    assert_eq!(book.stop(OWNER, slow), Ok(slow));
    let replacement = book.watch(OWNER).unwrap();
    assert_ne!(replacement, slow);
    show(&mut book, editor("Male"));
    assert!(book.next(OWNER, replacement).unwrap().is_some());
    book.clear(1);
    assert_eq!(book.next(OWNER, replacement), Err(Error::Stale));
    assert_eq!(book.next(OTHER, fast), Err(Error::Stale));
}
