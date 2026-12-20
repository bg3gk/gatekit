//! Open the journal in the add-on group of the offline menu fixture.
use gatekit_host::ui::{Expected, Failure, PackageResult, Selector, Snapshot, State};

pub fn open_journal(menu: &Snapshot) -> Result<PackageResult, Failure> {
    let group = menu.query(&Selector {
        role: Some("Group".into()),
        key: Some("mod.tools".into()),
        ..Default::default()
    })?;
    let target = menu.query(&Selector {
        role: Some("Button".into()),
        parent: Some(group.id()),
        key: Some("mod.journal".into()),
        ..Default::default()
    })?;
    let button = menu.inspect(&target)?;
    if button.visible != Some(true) || button.enabled != Some(true) {
        return Err(Failure::Disabled);
    }
    Ok(PackageResult::Intent {
        target,
        action: "activate".into(),
        expected: Expected {
            selector: Selector {
                role: Some("Panel".into()),
                key: Some("mod.journal.panel".into()),
                ..Default::default()
            },
            state: State::Present,
        },
        frames: 4,
    })
}
