use super::*;

#[test]
fn a_reentrant_command_check_cannot_authorize_another_selection() {
    let old = (TabIdentity::fixture(1, 2, 3), Some("ToggleInventory"));
    for replacement in [
        (TabIdentity::fixture(2, 2, 3), old.1),
        (TabIdentity::fixture(1, 4, 3), old.1),
        (TabIdentity::fixture(1, 2, 4), old.1),
        (old.0.clone(), Some("ToggleAlchemy")),
    ] {
        let result = revalidate(&old, || Ok(()), || Ok(replacement))
            .and_then(|_| commit(|| Ok(()), || panic!("unexpected dispatch")));
        assert_eq!(result, Err(Error::Changed));
    }
    assert_eq!(
        revalidate(&old, || Err(Error::Unavailable), || panic!("disabled")),
        Err(Error::Unavailable)
    );
}

#[test]
fn a_competing_tab_is_not_a_delayed_confirmation() {
    let check =
        |current, content| selection_result("ToggleInventory", current, "ToggleSpells", content);
    assert_eq!(check(None, true), Ok(false));
    assert_eq!(check(Some("ToggleInventory"), false), Ok(false));
    assert_eq!(check(Some("ToggleSpells"), false), Ok(false));
    assert_eq!(check(Some("ToggleAlchemy"), true), Err(Error::Changed));
    assert_eq!(check(Some("ToggleSpells"), true), Ok(true));
}

#[test]
fn cancelled_commit_cannot_reach_the_button() {
    assert_eq!(
        commit(|| Err(Error::Stale), || panic!("cancelled")),
        Err(Error::Stale)
    );
}

#[test]
fn receiver_can_be_removed_and_registry_reentered_during_click() {
    let live = Mutex::new(Some(Box::new(1)));
    let mut calls = 0;
    commit(
        || {
            assert!(live.try_lock().unwrap().is_some());
            Ok(())
        },
        || {
            calls += 1;
            drop(live.try_lock().unwrap().take().unwrap());
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert!(live.into_inner().unwrap().is_none());
}
