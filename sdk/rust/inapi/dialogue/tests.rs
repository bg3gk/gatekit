use super::*;

fn sample() -> Dialogue {
    Dialogue {
        revision: (1 << 53) + 3,
        actor: Target {
            world: 1,
            uuid: [7; 16],
            instance: u64::MAX,
        },
        player: 19,
        instance: 3,
        node: [8; 16],
        show_answers: true,
        can_skip: false,
        modal: false,
        roll: false,
        check: None,
        text: "¿Qué?".into(),
        answers: vec![DialogueAnswer {
            index: 1,
            node: [9; 16],
            enabled: true,
            text: "Sí".into(),
        }],
    }
}

#[test]
fn observations_distinguish_absence_failure_and_malformed_data() {
    let valid = encode_dialogue(Ok(Some(sample())));
    assert_eq!(wire::decode(&valid), Ok(Some(sample())));
    for n in 0..valid.len() {
        assert!(wire::decode(&valid[..n]).is_err());
    }
    let mut extra = valid.clone();
    extra.push(0);
    assert!(wire::decode(&extra).is_err());
    let mut invalid = valid;
    *invalid.last_mut().unwrap() = 255;
    assert!(wire::decode(&invalid).is_err());
    assert_eq!(wire::decode(&encode_dialogue(Ok(None))), Ok(None));
    assert_eq!(
        wire::decode(&encode_dialogue(Err(Error::Busy))),
        Err(Error::Busy)
    );
}

#[test]
fn contradictory_or_unbounded_samples_fail_as_a_unit() {
    let mut state = sample();
    state.can_skip = true;
    assert_eq!(state.validate(), Err(Error::Unavailable));
    state.show_answers = false;
    state.roll = true;
    assert_eq!(state.validate(), Err(Error::Unavailable));
    state.roll = false;
    state.modal = true;
    assert_eq!(state.validate(), Err(Error::Unavailable));
    state.modal = false;
    state.text = "x".repeat(DIALOGUE_MAX_BYTES);
    assert_eq!(
        wire::decode(&encode_dialogue(Ok(Some(state)))),
        Err(Error::Capacity)
    );
}

#[test]
fn invalid_answer_never_becomes_a_skip() {
    use DialogueCommand::*;
    use RollAction::*;
    for command in [
        Skip,
        Answer([8; 16]),
        Roll(Tutorial),
        Roll(Start),
        Roll(Accelerate),
        Roll(Continue),
    ] {
        let action = DialogueAction {
            revision: u64::MAX,
            command,
        };
        let bytes = action.bytes().unwrap();
        assert_eq!(DialogueAction::decode(&bytes), Some(action));
        assert_eq!(DialogueAction::decode(&bytes[..24]), None);
        let mut invalid = bytes;
        invalid[8] = 255;
        assert_eq!(DialogueAction::decode(&invalid), None);
        invalid[8] = if matches!(command, Answer(_)) { 0 } else { 5 };
        assert_eq!(DialogueAction::decode(&invalid), None);
        invalid[8] = Start as u8;
        invalid[9] = 1;
        assert_eq!(DialogueAction::decode(&invalid), None);
    }
    assert_eq!(
        DialogueAction {
            revision: 9,
            command: Answer([0; 16])
        }
        .bytes(),
        Err(Error::Invalid)
    );
    assert_eq!(DialogueAction::decode(&[0; DialogueAction::SIZE]), None);
}

fn roll(action: Option<RollAction>, result: Option<RollResult>) -> Dialogue {
    Dialogue {
        roll: true,
        modal: action == Some(RollAction::Tutorial),
        check: Some(ActiveRoll {
            phase: action.map_or(1, RollAction::phase),
            difficulty: 10,
            skill: "Investigación".into(),
            ability: "Inteligencia".into(),
            skipped: false,
            action,
            result,
        }),
        ..sample()
    }
}

#[test]
fn checks_keep_the_games_outcome_independent_of_total_and_skip() {
    use RollAction::*;
    for action in [None, Some(Tutorial), Some(Start), Some(Accelerate)] {
        let state = roll(action, None);
        let bytes = encode_dialogue(Ok(Some(state.clone())));
        assert_eq!(wire::decode(&bytes), Ok(Some(state)));
        for n in 0..bytes.len() {
            assert!(wire::decode(&bytes[..n]).is_err());
        }
    }
    for skipped in [true, false] {
        for (total, success) in [(i32::MIN, true), (0, false), (i32::MAX, false)] {
            let mut state = roll(Some(Continue), Some(RollResult { total, success }));
            state.check.as_mut().unwrap().skipped = skipped;
            assert_eq!(
                wire::decode(&encode_dialogue(Ok(Some(state.clone())))),
                Ok(Some(state))
            );
        }
    }
}

#[test]
fn result_notification_precedes_the_continue_button() {
    let mut state = roll(
        None,
        Some(RollResult {
            total: 7,
            success: false,
        }),
    );
    for phase in [0, 1, 2, 3, 4, 6] {
        state.check.as_mut().unwrap().phase = phase;
        assert_eq!(state.validate(), Err(Error::Unavailable));
    }
    state.check.as_mut().unwrap().phase = 5;
    let bytes = encode_dialogue(Ok(Some(state.clone())));
    assert_eq!(wire::decode(&bytes), Ok(Some(state.clone())));
    state.check.as_mut().unwrap().result = None;
    assert_eq!(state.validate(), Err(Error::Unavailable));
}

#[test]
fn checks_reject_missing_identity_and_contradictory_commands() {
    use RollAction::*;
    let result = Some(RollResult {
        total: 11,
        success: true,
    });
    let start = roll(Some(Start), None);
    for state in [
        Dialogue {
            modal: true,
            ..start.clone()
        },
        Dialogue {
            roll: false,
            ..start.clone()
        },
        Dialogue {
            node: [0; 16],
            ..start.clone()
        },
        Dialogue {
            modal: false,
            ..roll(Some(Tutorial), None)
        },
        roll(Some(Continue), None),
        roll(None, result),
        roll(Some(Accelerate), result),
        roll(Some(Start), result),
    ] {
        assert_eq!(state.validate(), Err(Error::Unavailable));
    }
    let check = start.check.as_ref().unwrap();
    let labels = check.skill.len() + check.ability.len();
    let mut bytes = encode_dialogue(Ok(Some(start)));
    let len = bytes.len() - labels;
    // Last seven fixed bytes encode action, skipped, outcome and signed total.
    for offset in [7, 6, 5, 4] {
        let original = bytes[len - offset];
        bytes[len - offset] = 255;
        assert_eq!(wire::decode(&bytes), Err(Error::Unavailable));
        bytes[len - offset] = original;
    }
    bytes.resize(DIALOGUE_MAX_BYTES + 1, 0);
    assert_eq!(wire::decode(&bytes), Err(Error::Unavailable));
}

#[test]
fn labels_use_byte_limits_and_phase_does_not_imply_availability() {
    let mut state = roll(None, None);
    let check = state.check.as_mut().unwrap();
    check.skill = "é".repeat(512);
    check.ability.clear();
    let mut bytes = encode_dialogue(Ok(Some(state.clone())));
    assert_eq!(wire::decode(&bytes), Ok(Some(state.clone())));
    *bytes.last_mut().unwrap() = 0xff;
    assert_eq!(wire::decode(&bytes), Err(Error::Unavailable));
    state.check.as_mut().unwrap().skill.push('X');
    assert_eq!(state.validate(), Err(Error::Capacity));
    state.check.as_mut().unwrap().skill.clear();
    assert_eq!(state.validate(), Err(Error::Unavailable));
    let mut wrong_phase = roll(Some(RollAction::Start), None);
    wrong_phase.check.as_mut().unwrap().phase = 3;
    assert_eq!(wrong_phase.validate(), Err(Error::Unavailable));
}

#[test]
fn dispatch_and_outcome_are_separate() {
    use DialogueStatus::*;
    for status in [Pending, Dispatched, Rejected(Error::Stale), Unknown] {
        assert_eq!(
            decode_status(&encode_dialogue_status(Ok(status))),
            Ok(status)
        );
    }
    assert_eq!(decode_status(&[0, 2, 0]), Err(Error::Unavailable));
    assert_eq!(decode_status(&[0, 1, 1]), Err(Error::Unavailable));
}
