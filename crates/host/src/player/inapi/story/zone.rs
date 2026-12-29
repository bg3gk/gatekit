//! Story trigger membership and a single scripted walk on the server drain.
use super::*;
use gatekit_sdk::inapi::{Target, format_uuid};

type Point = [f32; 3];
type Checked<T> = std::result::Result<T, Error>;
const WALK: Signature = (47, 1, "CharacterMoveToPosition", &[6, 3, 3, 3, 4, 4, 1]);
const POSITION: Signature = (543, 2, "GetPosition", &[5, 3, 3, 3]);
const FIND: Signature = (573, 2, "FindValidPosition", &[3, 3, 3, 3, 5, 1, 3, 3, 3]);
const PREFIX: &str = "GateKitWalk_";
pub(super) const ROWS: &[Signature] = &[
    (29, 2, "IsDead", &[6, 1]),
    WALK,
    (71, 2, "CanMove", &[6, 1]),
    (72, 2, "IsMovementBlocked", &[6, 1]),
    (104, 2, "IsPartyMember", &[6, 1, 1]),
    (120, 2, "IsInDangerousSurfaceFor", &[3, 3, 3, 6, 3, 1, 1]),
    (172, 2, "IsPlayer", &[6, 1]),
    (226, 3, "Teleported", &[6, 6, 3, 3, 3, 3, 3, 3, 4]),
    (251, 3, "CharacterMoveToCancelled", &[6, 1]),
    (266, 3, "EnteredTrigger", &[6, 8]),
    (267, 3, "LeftTrigger", &[6, 8]),
    (299, 3, "GainedControl", &[6]),
    POSITION,
    (571, 2, "IsInTrigger", &[5, 8, 1]),
    (572, 2, "PositionIsInTrigger", &[3, 3, 3, 8, 1]),
    FIND,
    (923, 2, "IsInForceTurnBasedMode", &[6, 1]),
    (1077, 3, "EntityEvent", &[5, 4]),
    (1262, 2, "IsSpeakerReserved", &[5, 1]),
];

pub(in crate::player::inapi) fn relevant(id: u32) -> bool {
    ROWS.iter()
        .any(|&(ord, kind, _, _)| kind == 3 && id == handle(ord, kind))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::player::inapi) enum Observed {
    Crossing(Id, Id, bool),
    Teleported(Id),
    Cancelled(Id, u32),
    Arrived(Id, u64),
}

pub(in crate::player::inapi) fn event(
    id: u32,
    args: usize,
) -> std::result::Result<Option<Observed>, ()> {
    if !relevant(id) {
        return Ok(None);
    }
    let ord = (id & 0x7fff_ffff) >> 3;
    let tags = ROWS.iter().find(|s| s.0 == ord).ok_or(())?.3;
    let values = event_values(tags, args).ok_or(())?;
    let uuid = |i: usize| event_uuid(&event_text(values[i]).ok_or(())?).ok_or(());
    Ok(Some(match ord {
        226 => Observed::Teleported(uuid(0)?),
        251 => Observed::Cancelled(uuid(0)?, values[1] as u32),
        266 | 267 => Observed::Crossing(uuid(0)?, uuid(1)?, ord == 266),
        1077 => {
            let marker = event_text(values[1]).ok_or(())?;
            let Some(number) = marker.to_str().map_err(|_| ())?.strip_prefix(PREFIX) else {
                return Ok(None);
            };
            let request = number.parse::<u64>().map_err(|_| ())?;
            if request == 0 || number != request.to_string() {
                return Err(());
            }
            Observed::Arrived(uuid(0)?, request)
        }
        _ => return Err(()),
    }))
}

fn point(m: &Methods, signature: Signature, inputs: &[Input]) -> Checked<Point> {
    let (ord, kind, _, tags) = signature;
    let mut args = Arguments::new(m);
    let nodes = args
        .invoke(m.query, handle(ord, kind), tags, inputs)
        .map_err(|_| Error::Unavailable)?;
    let [x, y, z] = &nodes[inputs.len()..] else {
        return Err(Error::Unavailable);
    };
    let p = [x, y, z].map(|n| f32::from_bits(n.value as u32));
    p.into_iter()
        .all(f32::is_finite)
        .then_some(p)
        .ok_or(Error::Unavailable)
}

fn bit(m: &Methods, ord: u32, inputs: &[Input]) -> Checked<bool> {
    query(m, ord, inputs, |n| match n.value as u32 {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("invalid boolean"),
    })
    .map_err(|_| Error::Unavailable)
}

fn contains(m: &Methods, zone: Input, [x, y, z]: Point) -> Checked<bool> {
    use Input::Real;
    bit(m, 572, &[Real(x), Real(y), Real(z), zone])
}

fn controlled(session: &Session, actor: Target) -> Checked<(Methods, CString)> {
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    let uuid = actor.uuid();
    let a = CString::new(uuid.as_str()).map_err(|_| Error::Invalid)?;
    control(&m, &a, &uuid)?;
    Ok((m, a))
}

pub(in crate::player::inapi) fn inspect(
    session: &Session,
    actor: Target,
    trigger: Id,
) -> Checked<(Point, bool)> {
    use Input::Text;
    let (m, a) = controlled(session, actor)?;
    let key = CString::new(format_uuid(trigger)).map_err(|_| Error::Invalid)?;
    let zone = Text(&key);
    // Missing or non-trigger UUIDs may produce a negative membership.
    // Require positive containment of this volume's own reference point.
    if !contains(&m, zone, point(&m, POSITION, &[zone])?)? {
        return Err(Error::Unavailable);
    }
    let here = point(&m, POSITION, &[Text(&a)])?;
    Ok((here, bit(&m, 571, &[Text(&a), zone])?))
}

// Osiris exposes only a signed INTEGER for cancellation. A MoveID alone
// cannot identify an arrival. The EntityEvent carries the full request.
pub(in crate::player::inapi) fn move_id(request: u64) -> u32 {
    (request.saturating_sub(1) % i32::MAX as u64) as u32 + 1
}

fn near([x, y, z]: Point, [u, v, w]: Point) -> bool {
    (x - u).hypot(z - w) <= 1.51 && (y - v).abs() <= 2.5
}

#[allow(clippy::too_many_arguments)]
pub(in crate::player::inapi) fn walk(
    session: &Session,
    scope: Scope,
    actor: Target,
    dest: Point,
    trigger: Id,
    inside: bool,
    request: u64,
    valid: impl Fn() -> bool,
) -> Checked<()> {
    use Input::*;
    if request == 0 || !dest.into_iter().all(f32::is_finite) {
        return Err(Error::Invalid);
    }
    let (m, a) = controlled(session, actor)?;
    let key = CString::new(format_uuid(trigger)).map_err(|_| Error::Invalid)?;
    let who = Text(&a);
    let zone = Text(&key);
    if !bit(&m, 172, &[who])?
        || !bit(&m, 104, &[who, Integer(0)])?
        || bit(&m, 29, &[who])?
        || bit(&m, 695, &[who])?
        || bit(&m, 923, &[who])?
        || bit(&m, 1262, &[who])?
        || !bit(&m, 71, &[who])?
        || bit(&m, 72, &[who])?
    {
        return Err(Error::Unavailable);
    }
    if bit(&m, 571, &[who, zone])? != inside {
        return Err(Error::Changed);
    }
    let [x, y, z] = dest;
    let found = point(
        &m,
        FIND,
        &[Real(x), Real(y), Real(z), Real(1.5), who, Integer(1)],
    )?;
    let [x, y, z] = found;
    // A fit on the AI grid does not prove path continuity. Check both
    // sides before dispatch and leave the observed crossing to the Watch.
    if !near(dest, found)
        || contains(&m, zone, dest)? == inside
        || contains(&m, zone, found)? == inside
        || bit(
            &m,
            120,
            &[Real(x), Real(y), Real(z), who, Real(0.5), Integer(1)],
        )?
    {
        return Err(Error::Invalid);
    }
    let marker = CString::new(format!("{PREFIX}{request}")).map_err(|_| Error::Invalid)?;
    let (ord, kind, _, tags) = WALK;
    let call =
        cower::command(session, scope, ord, tags.len() as u32).map_err(|_| Error::Unavailable)?;
    let mut failure = Error::Unavailable;
    Arguments::new(&m)
        .dispatch(
            tags,
            &[
                who,
                Real(x),
                Real(y),
                Real(z),
                Text(c"Walk"),
                Text(&marker),
                Integer(move_id(request)),
            ],
            |first| {
                if !valid() {
                    failure = Error::Stale;
                    return Err("walk expired");
                }
                failure = Error::OutcomeUnknown;
                // SAFETY: command validated the DIV callback and exact row on
                // the server owner. The argument chain lives through the call.
                Ok(unsafe { call(handle(ord, kind), first) })
            },
        )
        .map_err(|_| failure)?;
    if !valid() {
        return Err(Error::OutcomeUnknown);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Observed::*;

    const ACTOR: Id = 0x01020304_0506_0708_090a_0b0c0d0e0f10_u128.to_be_bytes();
    const ZONE: Id = 0x11223344_5566_7788_99aa_bbccddeeff00_u128.to_be_bytes();

    fn args(ord: u32) -> Box<[Node]> {
        let tags = ROWS.iter().find(|row| row.0 == ord).unwrap().3;
        let mut nodes = vec![Node::default(); tags.len()].into_boxed_slice();
        for (i, &tag) in tags.iter().enumerate() {
            nodes[i].tag = tag.into();
            nodes[i].external = u8::from(tag >= 4);
            if i > 0 {
                nodes[i - 1].next = ptr::from_mut(&mut nodes[i]);
            }
        }
        nodes[0].value = c"Hero_01020304-0506-0708-090a-0b0c0d0e0f10".as_ptr() as u64;
        nodes
    }

    #[test]
    fn crossing_keeps_both_uuids_and_the_direction() {
        let mut nodes = args(266);
        let at = nodes.as_ptr() as usize;
        nodes[1].value = c"Zone_11223344-5566-7788-99AA-BBCCDDEEFF00".as_ptr() as u64;
        for (ord, inside) in [(266, true), (267, false)] {
            assert_eq!(
                event(handle(ord, 3), at),
                Ok(Some(Crossing(ACTOR, ZONE, inside)))
            );
            assert_eq!(event(handle(ord, 2), at), Ok(None));
        }
        nodes[1].tag = 6;
        assert_eq!(event(handle(266, 3), at), Err(()));
        nodes[1].tag = 8;
        nodes[1].next = nodes.as_mut_ptr();
        assert_eq!(event(handle(267, 3), at), Err(()));
    }

    #[test]
    fn markers_are_distinct_from_crossings_and_keep_the_full_request() {
        let mut nodes = args(1077);
        let at = nodes.as_ptr() as usize;
        let mut marker = |s: &CStr| {
            nodes[1].value = s.as_ptr() as u64;
            event(handle(1077, 3), at)
        };
        assert_eq!(marker(c"OrdinaryEvent"), Ok(None));
        assert_eq!(marker(c"GateKitWalk_012"), Err(()));
        assert_eq!(marker(c"GateKitWalk_0"), Err(()));
        assert_eq!(
            marker(c"GateKitWalk_9007199254740993"),
            Ok(Some(Arrived(ACTOR, 9007199254740993)))
        );
        let mut nodes = args(251);
        nodes[1].value = u64::from(move_id(9007199254740993));
        assert_eq!(
            event(handle(251, 3), nodes.as_ptr() as usize),
            Ok(Some(Cancelled(ACTOR, move_id(9007199254740993))))
        );
        let nodes = args(226);
        assert_eq!(
            event(handle(226, 3), nodes.as_ptr() as usize),
            Ok(Some(Teleported(ACTOR)))
        );
    }

    #[test]
    fn grid_adjustment_is_bounded_horizontally_and_vertically() {
        assert!(near([0.; 3], [1.5, 2.5, 0.]));
        assert!(!near([0.; 3], [1.5, 0., 1.5]));
        assert!(!near([0.; 3], [0., -2.6, 0.]));
        assert!(!near([0.; 3], [f32::NAN, 0., 0.]));
    }
}
