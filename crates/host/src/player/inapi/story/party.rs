//! Story owns selection changes. Client instances are validated by the
//! roster reader and joined to the server by UUID, never by handle.
use super::*;
use gatekit_sdk::inapi::Target;
use std::result::Result;

const SELECT: u32 = 681;
const CHARACTER: &[u8] = &[6];
pub(super) const ROWS: &[Signature] = &[
    (29, 2, "IsDead", &[6, 1]),
    (104, 2, "IsPartyMember", &[6, 1, 1]),
    (105, 2, "IsInPartyWith", &[6, 6, 1]),
    (280, 3, "CharacterReservedUserIDChanged", &[6, 1, 1]),
    (288, 3, "CharacterJoinedParty", CHARACTER),
    (289, 3, "CharacterLeftParty", CHARACTER),
    (299, 3, "GainedControl", CHARACTER),
    (555, 2, "IsOnStage", &[5, 1]),
    (SELECT, 1, "MakePlayerActive", CHARACTER),
    (1262, 2, "IsSpeakerReserved", &[5, 1]),
];

pub(in crate::player::inapi) fn relevant(id: u32) -> bool {
    ROWS.iter()
        .any(|&(ord, kind, _, _)| kind == 3 && id == handle(ord, kind))
}

fn integer(m: &Methods, ord: u32, args: &[Input]) -> Result<u32, Error> {
    query(m, ord, args, |node| Ok(node.value as u32)).map_err(|_| Error::Unavailable)
}

fn identifier(target: Target) -> Result<CString, Error> {
    CString::new(target.uuid()).map_err(|_| Error::Invalid)
}

fn selected(
    m: &Methods,
    player: u32,
    members: &[Target],
    switching: bool,
) -> Result<Target, Error> {
    use Input::*;
    let first = *members.first().ok_or(Error::Invalid)?;
    if player == 0 || first.world == 0 || members.len() > 4 {
        return Err(Error::Invalid);
    }
    if integer(m, 728, &[])? != 1 {
        return Err(Error::Ambiguous);
    }
    // A local player number is not an Osiris user ID. The client has
    // already matched every member to that player in the same world.
    let anchor = identifier(first)?;
    let user = integer(m, 90, &[Text(&anchor)])?;
    if user == 0xffff0000 {
        return Err(Error::NotControlled);
    }
    let current = query(m, 91, &[Integer(user)], text).map_err(|_| Error::Unavailable)?;
    let current = guid(&current).map_err(|_| Error::Unavailable)?;
    let mut chosen = None;
    for (index, &member) in members.iter().enumerate() {
        if member.world != first.world || member.instance == 0 || member.uuid == [0; 16] {
            return Err(Error::Stale);
        }
        if members[..index]
            .iter()
            .any(|m| m.uuid == member.uuid || m.instance == member.instance)
        {
            return Err(Error::Invalid);
        }
        let id = identifier(member)?;
        let actor = Text(&id);
        let active = current.as_bytes().eq_ignore_ascii_case(id.as_bytes());
        if (index != 0
            && (integer(m, 90, &[actor])? != user
                || integer(m, 105, &[Text(&anchor), actor])? != 1))
            || integer(m, 104, &[actor, Integer(0)])? != 1
            || integer(m, 92, &[actor])? != u32::from(active)
        {
            return Err(Error::NotControlled);
        }
        if switching
            && (integer(m, 555, &[actor])? != 1
                || integer(m, 29, &[actor])? != 0
                || integer(m, 695, &[actor])? != 0
                || integer(m, 1262, &[actor])? != 0)
        {
            return Err(Error::Unavailable);
        }
        if active {
            chosen = Some(member);
        }
    }
    chosen.ok_or(Error::NotControlled)
}

pub(in crate::player::inapi) fn inspect(
    session: &Session,
    player: u32,
    members: &[Target],
) -> Result<Target, Error> {
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    selected(&m, player, members, false)
}

pub(in crate::player::inapi) fn switch(
    session: &Session,
    scope: Scope,
    player: u32,
    expected: Target,
    to: Target,
    valid: impl Fn() -> bool,
) -> Result<(), Error> {
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    if selected(&m, player, &[expected, to], true)? != expected {
        return Err(Error::NotControlled);
    }
    let target = identifier(to)?;
    let call = cower::command(session, scope, SELECT, 1).map_err(|_| Error::Unavailable)?;
    let mut failure = Error::Unavailable;
    Arguments::new(&m)
        .dispatch(CHARACTER, &[Input::Text(&target)], |first| {
            if !valid() {
                failure = Error::Stale;
                return Err("selection expired");
            }
            failure = Error::OutcomeUnknown;
            // SAFETY: the server owner checked the image, DIV entry, descriptor
            // and current binding. A return value cannot confirm client focus.
            Ok(unsafe { call(handle(SELECT, 1), first) })
        })
        .map_err(|_| failure)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_party_events_wake_the_reader() {
        for ord in [280, 288, 289, 299] {
            assert!(relevant(handle(ord, 3)));
            assert!(!relevant(handle(ord, 1)));
        }
        assert!(!relevant(handle(SELECT, 1)));
        assert!(!relevant(handle(1053, 3)));
    }
}
