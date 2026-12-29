use super::*;
use gatekit_sdk::inapi::{ActiveRoll, DialogueAnswer, RollResult};

const OWNER: &str = "native:example/package:5";
const OTHER: &str = "native:example/package:6";
const ACCEPT: [u8; 16] = [5; 16];

#[test]
fn native_requests_agree_with_dialogue_limits_and_reject_other_transports() {
    use super::super::Query;
    use gatekit_sdk::{self as sdk, inapi::DIALOGUE_MAX_BYTES};
    for (key, input, output) in [
        (sdk::INAPI_DIALOGUE_READ, 0, DIALOGUE_MAX_BYTES),
        (sdk::INAPI_DIALOGUE_WATCH, 0, DialogueWatch::SIZE + 1),
        (
            sdk::INAPI_DIALOGUE_NEXT,
            DialogueWatch::SIZE,
            DIALOGUE_MAX_BYTES,
        ),
        (
            sdk::INAPI_DIALOGUE_STOP,
            DialogueWatch::SIZE,
            DialogueWatch::SIZE + 1,
        ),
        (
            sdk::INAPI_DIALOGUE_SUBMIT,
            DialogueAction::SIZE,
            DialogueTicket::SIZE + 1,
        ),
        (sdk::INAPI_DIALOGUE_STATUS, DialogueTicket::SIZE, 3),
    ] {
        let query = Query::for_request(key, input).unwrap();
        assert_eq!((query.input, query.output), (input, output));
        let mut bytes = vec![1; input];
        if key == sdk::INAPI_DIALOGUE_SUBMIT {
            bytes[8] = 5; // Answer with a nonzero UUID.
        }
        for caller in ["", "wasm:example/package:5"] {
            let response = (query.invoke)(caller, &bytes).unwrap();
            assert_eq!(response[0], Error::Stale as u8);
            assert!(response.len() <= output);
        }
    }
}

fn book() -> Book {
    let mut book = Book::default();
    book.clear(1);
    book
}

fn line() -> Dialogue {
    Dialogue {
        revision: 0,
        actor: Target {
            world: 1,
            uuid: [7; 16],
            instance: 1 << 55,
        },
        player: 9,
        instance: 3,
        node: [2; 16],
        show_answers: false,
        can_skip: true,
        modal: false,
        roll: false,
        check: None,
        text: "A line".into(),
        answers: vec![DialogueAnswer {
            index: 1,
            node: ACCEPT,
            enabled: true,
            text: "Answer".into(),
        }],
    }
}

fn show(book: &mut Book, value: Dialogue) {
    book.publish(&Ok(Some(dialogue_ui::fixture(value))));
}

fn skip(row: &Dialogue) -> DialogueAction {
    DialogueAction {
        revision: row.revision,
        command: DialogueCommand::Skip,
    }
}

fn choose(row: &Dialogue) -> DialogueAction {
    DialogueAction {
        revision: row.revision,
        command: DialogueCommand::Answer(ACCEPT),
    }
}

#[test]
fn no_reader_poll_produces_a_change_or_a_second_snapshot() {
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    for _ in 0..3 {
        assert_eq!(b.next(OWNER, reader), Err(Error::Busy));
    }
    b.publish(&Ok(None));
    assert_eq!(b.next(OWNER, reader), Ok(None));
    b.publish(&Ok(None));
    assert_eq!(b.next(OWNER, reader), Err(Error::Busy));
    show(&mut b, line());
    show(&mut b, line());
    let mut later = line();
    later.node = [3; 16];
    show(&mut b, later);
    let a = b.next(OWNER, reader).unwrap().unwrap();
    let c = b.next(OWNER, reader).unwrap().unwrap();
    assert_eq!(a.text, c.text);
    assert_ne!(a.revision, c.revision);
    assert_eq!(b.next(OWNER, reader), Err(Error::Busy));
    assert_eq!(b.submit(OWNER, skip(&a)), Err(Error::Stale));
    assert_eq!(b.read(OWNER), Err(Error::Busy));
    let mut same = line();
    same.node = c.node;
    show(&mut b, same);
    assert_eq!(b.read(OWNER), Ok(Some(c)));
    assert_eq!(b.next(OWNER, reader), Err(Error::Busy));
}

#[test]
fn reject_hidden_and_disabled_targets_without_consuming_the_choice() {
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    show(&mut b, line());
    let hidden = b.next(OWNER, reader).unwrap().unwrap();
    assert_eq!(b.submit(OWNER, choose(&hidden)), Err(Error::Unavailable));
    for (enabled, modal, roll, duplicate, expected) in [
        (false, false, false, false, Error::Unavailable),
        (true, true, false, false, Error::Unavailable),
        (true, false, true, false, Error::Unavailable),
        (true, false, false, true, Error::Ambiguous),
    ] {
        let mut value = line();
        value.show_answers = true;
        value.can_skip = false;
        value.answers[0].enabled = enabled;
        value.modal = modal;
        value.roll = roll;
        if duplicate {
            value.answers.push(value.answers[0].clone());
        }
        show(&mut b, value);
        let current = b.next(OWNER, reader).unwrap().unwrap();
        assert_eq!(b.submit(OWNER, choose(&current)), Err(expected));
    }
    let mut value = line();
    value.show_answers = true;
    value.can_skip = false;
    show(&mut b, value);
    let current = b.next(OWNER, reader).unwrap().unwrap();
    assert_eq!(b.submit(OWNER, skip(&current)), Err(Error::Unavailable));
    assert_eq!(b.submit(OWNER, skip(&hidden)), Err(Error::Stale));
    let ticket = b.submit(OWNER, choose(&current)).unwrap();
    assert_eq!(b.status(OTHER, ticket), Err(Error::Stale));
    assert_eq!(b.status(OWNER, ticket), Ok(DialogueStatus::Pending));
    let work = b.commit(|_, _| Ok(())).unwrap();
    assert_eq!(work.action.command, DialogueCommand::Answer(ACCEPT));
    work.receipt.set(DialogueStatus::Dispatched).unwrap();
    assert_eq!(b.status(OWNER, ticket), Ok(DialogueStatus::Dispatched));
    assert_eq!(b.submit(OWNER, choose(&current)), Err(Error::Stale));
}

#[test]
fn stale_binding_or_retired_owner_cannot_cross_commit() {
    for changed in [true, false] {
        let mut b = book();
        let reader = b.watch(OWNER).unwrap();
        show(&mut b, line());
        let first = b.next(OWNER, reader).unwrap().unwrap();
        let ticket = b.submit(OWNER, skip(&first)).unwrap();
        if changed {
            let mut another = line();
            another.actor.instance += 1;
            show(&mut b, another);
        }
        assert!(
            b.commit(|_, _| {
                assert!(!changed);
                Err(Error::Stale)
            })
            .is_none()
        );
        assert_eq!(
            b.status(OWNER, ticket),
            Ok(DialogueStatus::Rejected(Error::Stale))
        );
        b.retire(OWNER);
        assert_eq!(b.next(OWNER, reader), Err(Error::Stale));
        assert_eq!(b.status(OWNER, ticket), Err(Error::Stale));
        let new = b.watch(OTHER).unwrap();
        assert_ne!(reader, new);
        assert_eq!(b.stop(OTHER, reader), Err(Error::Stale));
        b.clear(2);
        assert_eq!(b.next(OTHER, new), Err(Error::Stale));
    }
}

#[test]
fn skip_stays_consumed_across_temporary_source_failure_and_ui_rebinding() {
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    show(&mut b, line());
    let first = b.next(OWNER, reader).unwrap().unwrap();
    let _ticket = b.submit(OWNER, skip(&first)).unwrap();
    assert_eq!(b.submit(OWNER, skip(&first)), Err(Error::Busy));
    assert!(b.commit(|_, _| Ok(())).is_some());
    assert!(b.commit(|_, _| panic!()).is_none());
    b.publish(&Err(Error::Unavailable));
    assert_eq!(b.next(OWNER, reader), Err(Error::Unavailable));
    let mut rebound = line();
    rebound.text = "New text".into();
    show(&mut b, rebound);
    let second = b.next(OWNER, reader).unwrap().unwrap();
    assert_ne!(second.revision, first.revision);
    assert_eq!(b.submit(OWNER, skip(&second)), Err(Error::Stale));
}

#[test]
fn overflow_requires_new_subscription_and_stop_is_scoped() {
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    for i in 0..=HISTORY {
        let mut state = line();
        state.instance = i as i32;
        show(&mut b, state);
    }
    assert_eq!(b.next(OWNER, reader), Err(Error::Changed));
    assert_eq!(b.stop(OTHER, reader), Err(Error::Stale));
    assert_eq!(b.stop(OWNER, reader), Ok(reader));
    assert_eq!(b.next(OWNER, reader), Err(Error::Stale));
    assert!(!b.active());
    let fresh = b.watch(OWNER).unwrap();
    show(&mut b, line());
    assert!(b.next(OWNER, fresh).unwrap().is_some());
}

fn check(phase: u8, action: Option<RollAction>) -> Dialogue {
    Dialogue {
        can_skip: false,
        roll: true,
        modal: action == Some(RollAction::Tutorial),
        check: Some(ActiveRoll {
            phase,
            difficulty: 10,
            skill: "Investigation".into(),
            ability: "Intelligence".into(),
            action,
            skipped: false,
            result: (phase == 5).then_some(RollResult {
                total: 6,
                success: false,
            }),
        }),
        answers: Vec::new(),
        ..line()
    }
}

fn request(value: &Dialogue, action: RollAction) -> DialogueAction {
    DialogueAction {
        revision: value.revision,
        command: DialogueCommand::Roll(action),
    }
}

#[test]
fn passive_reader_keeps_the_result_even_when_the_source_already_moved_on() {
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    for state in [
        check(1, Some(RollAction::Start)),
        check(3, None),
        check(3, Some(RollAction::Accelerate)),
        check(5, Some(RollAction::Continue)),
        line(),
    ] {
        show(&mut b, state);
    }
    let mut revision = 0;
    for phase in [1, 3, 3, 5] {
        let row = b.next(OWNER, reader).unwrap().unwrap();
        assert!(row.revision > revision);
        revision = row.revision;
        let observed = row.check.as_ref().unwrap();
        assert_eq!(observed.phase, phase);
        if phase == 5 {
            assert_eq!(
                observed.result,
                Some(RollResult {
                    total: 6,
                    success: false
                })
            );
            assert_eq!(
                b.submit(OWNER, request(&row, RollAction::Continue)),
                Err(Error::Stale)
            );
        } else {
            assert_eq!(observed.result, None);
        }
    }
    assert!(!b.next(OWNER, reader).unwrap().unwrap().roll);
    assert_eq!(b.next(OWNER, reader), Err(Error::Busy));
}

#[test]
fn each_roll_command_needs_its_own_eligible_observation() {
    use RollAction::*;
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    for (phase, allowed) in [(1, Tutorial), (1, Start), (3, Accelerate), (5, Continue)] {
        show(&mut b, check(phase, Some(allowed)));
        let row = b.next(OWNER, reader).unwrap().unwrap();
        assert_eq!(b.submit(OWNER, skip(&row)), Err(Error::Unavailable));
        assert_eq!(b.submit(OWNER, choose(&row)), Err(Error::Unavailable));
        for wrong in [Tutorial, Start, Accelerate, Continue] {
            if wrong != allowed {
                assert_eq!(
                    b.submit(OWNER, request(&row, wrong)),
                    Err(Error::Unavailable)
                );
            }
        }
        let command = request(&row, allowed);
        let ticket = b.submit(OWNER, command).unwrap();
        assert_eq!(b.submit(OWNER, command), Err(Error::Busy));
        let work = b.commit(|_, _| Ok(())).unwrap();
        work.receipt.set(DialogueStatus::Dispatched).unwrap();
        assert_eq!(b.status(OWNER, ticket), Ok(DialogueStatus::Dispatched));
        assert_eq!(b.next(OWNER, reader), Err(Error::Busy));
        assert_eq!(b.submit(OWNER, command), Err(Error::Stale));
    }
}

#[test]
fn normal_completion_before_commit_rejects_late_acceleration() {
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    show(&mut b, check(3, Some(RollAction::Accelerate)));
    let now = b.next(OWNER, reader).unwrap().unwrap();
    let ticket = b
        .submit(OWNER, request(&now, RollAction::Accelerate))
        .unwrap();
    show(&mut b, check(5, Some(RollAction::Continue)));
    assert!(b.commit(|_, _| panic!()).is_none());
    assert_eq!(
        b.status(OWNER, ticket),
        Ok(DialogueStatus::Rejected(Error::Stale))
    );
    let result = b.next(OWNER, reader).unwrap().unwrap();
    assert_eq!(result.check.as_ref().unwrap().result.unwrap().total, 6);
    assert!(
        b.submit(OWNER, request(&result, RollAction::Continue))
            .is_ok()
    );
}

#[test]
fn uncertain_roll_survives_rebinding_owner_loss_and_source_loss_in_the_same_world() {
    use RollAction::*;
    let mut b = book();
    let reader = b.watch(OWNER).unwrap();
    show(&mut b, check(3, Some(Accelerate)));
    let offered = b.next(OWNER, reader).unwrap().unwrap();
    let ticket = b.submit(OWNER, request(&offered, Accelerate)).unwrap();
    let work = b.commit(|_, _| Ok(())).unwrap();
    work.receipt.set(DialogueStatus::Unknown).unwrap();
    assert_eq!(b.status(OWNER, ticket), Ok(DialogueStatus::Unknown));
    b.publish(&Err(Error::Unavailable));
    assert_eq!(b.next(OWNER, reader), Err(Error::Unavailable));
    show(&mut b, check(3, Some(Accelerate)));
    let rebound = b.next(OWNER, reader).unwrap().unwrap();
    assert_eq!(
        b.submit(OWNER, request(&rebound, Accelerate)),
        Err(Error::Stale)
    );
    b.retire(OWNER);
    b.clear(1);
    let next = b.watch(OTHER).unwrap();
    for (phase, action) in [(1, Start), (3, Accelerate)] {
        show(&mut b, check(phase, Some(action)));
        let row = b.next(OTHER, next).unwrap().unwrap();
        assert_eq!(b.submit(OTHER, request(&row, action)), Err(Error::Stale));
    }
    let mut other = check(1, Some(Start));
    other.instance += 1;
    show(&mut b, other);
    let row = b.next(OTHER, next).unwrap().unwrap();
    assert!(b.submit(OTHER, request(&row, Start)).is_ok());
    b.clear(2);
    assert!(b.policy.rolls.is_empty());
}
