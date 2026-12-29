use super::*;

fn editor() -> Creation {
    Creation {
        revision: u64::MAX,
        player: 1,
        page: CreationPage::CharacterCreation,
        group: CreationGroup::Appearance,
        modal: None,
        selected: Some("Female".into()),
        displayed: Some("Féminin".into()),
        available: vec!["NextIdentity".into(), "PrevIdentity".into()],
    }
}

#[test]
fn menu_modal_and_missing_surface_are_distinct() {
    let menu = Creation {
        revision: 1,
        player: 0,
        page: CreationPage::MainMenu,
        group: CreationGroup::Menu,
        modal: None,
        selected: None,
        displayed: None,
        available: vec![],
    };
    let blocked = Creation {
        modal: Some("Dialog_box".into()),
        available: vec![],
        ..editor()
    };
    for state in [Some(menu), Some(editor()), Some(blocked), None] {
        let bytes = encode_creation(Ok(state.clone()));
        assert_eq!(wire::decode(&bytes), Ok(state));
        for n in 0..bytes.len() {
            assert!(wire::decode(&bytes[..n]).is_err());
        }
    }
    for error in [Error::Busy, Error::Stale, Error::Changed] {
        assert_eq!(wire::decode(&encode_creation(Err(error))), Err(error));
    }
}

#[test]
fn reject_ambiguous_commands_invalid_groups_and_blocked_actions() {
    let mut state = editor();
    state.group = CreationGroup::Menu;
    assert_eq!(state.validate(), Err(Error::Unavailable));
    state.group = CreationGroup::Gameplay;
    state.available.push("NextIdentity".into());
    assert_eq!(state.validate(), Err(Error::Ambiguous));
    state.available.pop();
    state.modal = Some("Dialog_box".into());
    assert_eq!(state.validate(), Err(Error::Unavailable));
    state.available.clear();
    state.modal = Some(String::new());
    assert_eq!(state.validate(), Err(Error::Unavailable));
}

#[test]
fn malformed_and_oversized_observations_do_not_return_partial_state() {
    let mut bytes = encode_creation(Ok(Some(editor())));
    bytes.push(0);
    assert!(wire::decode(&bytes).is_err());
    bytes.pop();
    for offset in [14, 15, 16, bytes.len() - 1] {
        let saved = bytes[offset];
        bytes[offset] = 0xff;
        assert!(wire::decode(&bytes).is_err());
        bytes[offset] = saved;
    }
    let mut state = editor();
    state.displayed = Some("é".repeat(128));
    assert_eq!(state.validate(), Err(Error::Capacity));
    state.displayed = None;
    state.available = (0..80).map(|i| format!("{i:0255}")).collect();
    assert_eq!(state.validate(), Err(Error::Capacity));
}

#[test]
fn selection_requires_an_exact_revision_and_canonical_option_bytes() {
    let mut action = CreationAction {
        revision: u64::MAX,
        player: 1,
        option: "NextIdentity".into(),
    };
    let bytes = action.bytes().unwrap();
    assert_eq!(CreationAction::decode(&bytes), Some(action.clone()));
    assert_eq!(CreationAction::decode(&bytes[1..]), None);
    for offset in [12, 13, bytes.len() - 1] {
        let mut invalid = bytes;
        invalid[offset] = 0xff;
        assert_eq!(CreationAction::decode(&invalid), None);
    }
    for option in [String::new(), "Next\0Identity".into(), "é".repeat(128)] {
        action.option = option;
        assert_eq!(action.bytes(), Err(Error::Invalid));
    }
    action.option = "x".repeat(255);
    assert_eq!(
        CreationAction::decode(&action.bytes().unwrap()),
        Some(action.clone())
    );
    action.revision = 0;
    assert_eq!(action.bytes(), Err(Error::Invalid));
}

#[test]
fn dispatch_does_not_report_a_selection() {
    use CreationStatus::*;
    for status in [Pending, Dispatched, Rejected(Error::Stale), Unknown] {
        assert_eq!(
            decode_status(&encode_creation_status(Ok(status))),
            Ok(status)
        );
    }
    assert_eq!(decode_status(&[0, 2, 0]), Err(Error::Unavailable));
    assert_eq!(decode_status(&[0, 1, 1]), Err(Error::Unavailable));
}
