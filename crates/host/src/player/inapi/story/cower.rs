//! DefaultCharacter's CombatCower state is bracketed by an object flag.
//! The status is a separate side effect, never a substitute for that flag.
use super::*;
use gatekit_sdk::inapi::{CowerState, Target};

pub(super) const ROWS: &[Signature] = &[
    (29, 2, "IsDead", &[6, 1]),
    (104, 2, "IsPartyMember", &[6, 1, 1]),
    (172, 2, "IsPlayer", &[6, 1]),
    (553, 2, "IsCharacter", &[5, 1]),
    (555, 2, "IsOnStage", &[5, 1]),
    (774, 2, "HasActiveStatus", &[5, 4, 1]),
    (1007, 2, "AnubisGetIsEnabled", &[5, 1]),
    (1009, 2, "GetAnubisConfig", &[5, 4]),
];

const ACTIVE: &CStr = c"cf16110e-3767-4585-8028-83cb9857adcd";
const BLOCK: &CStr = c"8180293e-4d0d-4e9b-9dfc-b195d4c67ddb";
const STATUS: &CStr = c"ANIM_COWER";

pub(in crate::player::inapi) fn relevant(id: u32, at: usize) -> bool {
    let flag = id == handle(504, 3) || id == handle(505, 3);
    if !flag && id != handle(1088, 3) && id != handle(1089, 3) {
        return false;
    }
    let name = || {
        let node = if flag { at } else { Local.pointer(at, 0)? };
        let value = usize::from_le_bytes(Local.read(node.checked_add(8)?)?);
        text(&Node {
            value: value as u64,
            ..Default::default()
        })
        .ok()
    };
    // A wake is only a hint. Even an unreadable event must invalidate
    // the sample. Re-read the selected actor on the owner thread.
    name().is_none_or(|s| {
        if flag {
            [ACTIVE, BLOCK]
                .iter()
                .any(|id| s.to_bytes().ends_with(id.to_bytes()))
        } else {
            s.as_c_str() == STATUS
        }
    })
}

pub(super) fn command(session: &Session, scope: Scope, ord: u32, arity: u32) -> Result<Query> {
    let (offset, table, method) = match session.image.name {
        "bg3.exe" => (0x3824780, 0x5789928, 0x2ab0650),
        "bg3_dx11.exe" => (0x3824850, 0x5774ce0, 0x2ab0740),
        _ => return Err("unsupported image"),
    };
    let b = session.base;
    let entry = Local
        .pointer(scope.registry, 0x20)
        .and_then(|p| Local.pointer(p, 8 * ord as usize))
        .ok_or("missing DIV binding")?;
    let address = b + offset;
    let code = Local.read::<30>(address).ok_or("missing call")?;
    if Local.word(scope.registry, 0x2c) != Some(1303)
        || Local.word(entry, 0x18) != Some(arity)
        || Local.word(entry, 0x28) != Some(handle(ord, 1))
        || Local.pointer(entry, 0) != Some(b + table)
        || Local.pointer(b + table, 8) != Some(b + method)
        || Local.pointer(session.osiris, 0x88c78) != Some(address)
        || code[..10] != [0x40, 0x53, 0x55, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0x2d]
        || address
            .checked_add_signed(14 + i32::from_le_bytes(code[10..14].try_into().unwrap()) as isize)
            != Some(b + session.image.adapter)
        || code[14..]
            != [
                0x48, 0x8b, 0xda, 0x48, 0x85, 0xed, 0x0f, 0x84, 0xe6, 0, 0, 0, 0x48, 0x8b, 0x45, 8,
            ]
    {
        return Err("unexpected DIV call binding");
    }
    // SAFETY: pinned executable, callback slot and DIV descriptor ABI.
    Ok(unsafe { std::mem::transmute::<usize, Query>(address) })
}

fn inspect(m: &Methods, id: &CStr) -> Result<CowerState> {
    use Input::*;
    let npc = Text(id);
    let bit = |ord, inputs: &[Input]| {
        query(m, ord, inputs, |n| match n.value as u32 {
            v @ 0..=1 => Ok(v),
            _ => Err("invalid boolean"),
        })
    };
    if bit(728, &[])? != 1
        || bit(553, &[npc])? != 1
        || bit(555, &[npc])? != 1
        || bit(29, &[npc])? != 0
        || bit(172, &[npc])? != 0
        || bit(104, &[npc, Integer(1)])? != 0
        || bit(695, &[npc])? != 0
        || bit(1007, &[npc])? != 1
        || query(m, 1009, &[npc], text)?.as_c_str() != c"DefaultCharacter"
    {
        return Err("outside CombatCower scope");
    }
    Ok(CowerState {
        cowering: bit(483, &[Text(ACTIVE), npc])?,
        no_cower: bit(483, &[Text(BLOCK), npc])?,
        status: bit(774, &[npc, Text(STATUS)])?,
        request: 0,
    })
}

pub(in crate::player::inapi) fn run(
    session: &Session,
    selected: Scope,
    target: Target,
    change: Option<(bool, CowerState)>,
    cancelled: &std::sync::atomic::AtomicBool,
    valid: impl Fn() -> bool,
) -> std::result::Result<CowerState, Error> {
    use Input::*;
    let id = CString::new(target.uuid()).map_err(|_| Error::Invalid)?;
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    let mut state = inspect(&m, &id).map_err(|_| Error::Unavailable)?;
    if let Some((suppress, expected)) = change {
        if (suppress && state != expected) || state.no_cower == u32::from(suppress) {
            return Err(Error::Changed);
        }
        let ord = if suppress { 482 } else { 484 };
        let call = command(session, selected, ord, 4).map_err(|_| Error::Unavailable)?;
        if !valid() || cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Stale);
        }
        // No dialog instance. Request normal flag change notification.
        Arguments::new(&m)
            .invoke(
                call,
                handle(ord, 1),
                &[16, 5, 1, 1],
                &[Text(BLOCK), Text(&id), Integer(0), Integer(1)],
            )
            .map_err(|_| Error::OutcomeUnknown)?;
        if !valid() {
            return Err(Error::OutcomeUnknown);
        }
        state = inspect(&m, &id).map_err(|_| Error::OutcomeUnknown)?;
        if state.no_cower != u32::from(suppress) {
            return Err(Error::OutcomeUnknown);
        }
    }
    Ok(state)
}
