//! Object flags on the controlled actor, sampled at the Story drain.
use super::*;
use gatekit_sdk::inapi::{StoryFlag, StoryFlagState, Target, format_uuid};
use std::sync::atomic::{AtomicBool, Ordering};

const CALL_TAGS: &[u8] = &[16, 5, 1, 1];
const EVENT_TAGS: &[u8] = &[16, 5, 1];
pub(super) const SHARED: &[Signature] = &[
    (482, 1, "SetFlag", CALL_TAGS),
    (483, 2, "GetFlag", &[16, 5, 1]),
    (484, 1, "ClearFlag", CALL_TAGS),
    (504, 3, "FlagSet", EVENT_TAGS),
    (505, 3, "FlagCleared", EVENT_TAGS),
];
pub(super) const NAME: Signature = (487, 2, "GetFlagName", &[16, 4]);

// The dialog instance may be nonzero for an ordinary conversation.
// Copy both identifiers before the event's argument chain expires.
pub(in crate::player::inapi) fn event(
    id: u32,
    args: usize,
) -> std::result::Result<Option<(Id, Id)>, ()> {
    if id != handle(504, 3) && id != handle(505, 3) {
        return Ok(None);
    }
    let values = event_values(EVENT_TAGS, args).ok_or(())?;
    let flag = event_uuid(&event_text(values[0]).ok_or(())?).ok_or(())?;
    let owner = event_text(values[1]).ok_or(())?;
    if owner.as_c_str() == c"NULL_00000000-0000-0000-0000-000000000000" {
        return Ok(None);
    }
    Ok(Some((flag, event_uuid(&owner).ok_or(())?)))
}

fn read(m: &Methods, flag: &CStr, actor: &CStr) -> Result<bool> {
    query(
        m,
        483,
        &[Input::Text(flag), Input::Text(actor)],
        |n| match n.value as u32 {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("invalid flag value"),
        },
    )
}

pub(in crate::player::inapi) fn run(
    session: &Session,
    scope: Scope,
    target: Target,
    flag: Id,
    change: Option<bool>,
    cancelled: &AtomicBool,
    valid: impl Fn() -> bool,
) -> std::result::Result<StoryFlagState, Error> {
    use Input::*;
    if !(StoryFlag { target, uuid: flag }).valid() {
        return Err(Error::Invalid);
    }
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    let actor = CString::new(target.uuid()).map_err(|_| Error::Invalid)?;
    let key = CString::new(format_uuid(flag)).map_err(|_| Error::Invalid)?;
    control(&m, &actor, &target.uuid())?;
    // A missing definition cannot establish a false object flag.
    let name = query(&m, NAME.0, &[Text(&key)], text).map_err(|_| Error::Unavailable)?;
    if name.to_bytes().is_empty() {
        return Err(Error::Unavailable);
    }
    let mut set = read(&m, &key, &actor).map_err(|_| Error::Unavailable)?;
    if let Some(want) = change {
        if set == want {
            return Err(Error::Changed);
        }
        let ord = if want { 482 } else { 484 };
        let call = cower::command(session, scope, ord, 4).map_err(|_| Error::Unavailable)?;
        if !valid() || cancelled.load(Ordering::Acquire) {
            return Err(Error::Stale);
        }
        // Outside a dialog, send the normal event when the value changes.
        Arguments::new(&m)
            .invoke(
                call,
                handle(ord, 1),
                CALL_TAGS,
                &[Text(&key), Text(&actor), Integer(0), Integer(1)],
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        if !valid() {
            return Err(Error::OutcomeUnknown);
        }
        set = read(&m, &key, &actor).map_err(|_| Error::OutcomeUnknown)?;
        if set != want {
            return Err(Error::OutcomeUnknown);
        }
    }
    Ok(StoryFlagState {
        set: u32::from(set),
        request: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Box<[Node; 3]> {
        let mut nodes = Box::new([Node::default(); 3]);
        for (i, tag) in EVENT_TAGS.iter().copied().enumerate() {
            nodes[i].tag = u16::from(tag);
            nodes[i].external = u8::from(tag != 1);
            if i > 0 {
                nodes[i - 1].next = ptr::from_mut(&mut nodes[i]);
            }
        }
        nodes[0].value = c"Flag_01020304-0506-0708-090a-0b0c0d0e0f10".as_ptr() as u64;
        nodes[1].value = c"Hero_11223344-5566-7788-99AA-BBCCDDEEFF00".as_ptr() as u64;
        nodes[2].value = 3;
        nodes
    }

    #[test]
    fn events_keep_actor_and_flag_in_network_order_and_ignore_global_scope() {
        let mut nodes = args();
        let at = nodes.as_ptr() as usize;
        for ord in [504, 505] {
            assert_eq!(
                event(handle(ord, 3), at),
                Ok(Some((
                    0x01020304_0506_0708_090a_0b0c0d0e0f10_u128.to_be_bytes(),
                    0x11223344_5566_7788_99aa_bbccddeeff00_u128.to_be_bytes(),
                )))
            );
            assert_eq!(event(handle(ord, 1), at), Ok(None));
        }
        nodes[1].value = c"NULL_00000000-0000-0000-0000-000000000000".as_ptr() as u64;
        assert_eq!(event(handle(504, 3), at), Ok(None));
        assert_eq!(event(handle(506, 3), 0), Ok(None));
    }

    #[test]
    fn malformed_notifications_do_not_claim_a_change() {
        let mut nodes = args();
        let at = nodes.as_ptr() as usize;
        let check = || assert_eq!(event(handle(505, 3), at), Err(()));
        nodes[2].next = nodes.as_mut_ptr();
        check();
        nodes[2].next = ptr::null_mut();
        nodes[1].tag = 6;
        check();
        nodes[1].tag = 5;
        nodes[0].value = c"Flag_deadbeef".as_ptr() as u64;
        check();
        nodes[0].next = ptr::null_mut();
        check();
    }
}
