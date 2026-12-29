//! Observations at a validated Steam 27290467 Story boundary.
use super::*;
use crate::player::inapi as api;
use api::{Source, client};
use gatekit_sdk::inapi::{ActiveStatus, StatusReply, StatusRequest, Target};
use std::result::Result as Checked;

const APPLY: Signature = (769, 1, "ApplyStatus", &[5, 4, 3, 1, 5]);
const REMOVE: Signature = (770, 1, "RemoveStatus", &[5, 4, 5]);
pub(super) const ROWS: &[Signature] = &[
    (29, 2, "IsDead", &[6, 1]),
    (73, 2, "GetAbility", &[6, 4, 1]),
    (555, 2, "IsOnStage", &[5, 1]),
    APPLY,
    REMOVE,
    (774, 2, "HasActiveStatus", &[5, 4, 1]),
    (779, 2, "GetStatusType", &[4, 4]),
    (1262, 2, "IsSpeakerReserved", &[5, 1]),
];

fn active(target: Target, actor: u64) -> Checked<StatusReply, Error> {
    let (_, reply, _, _) = api::observe(Some(target.world), |m, p, _| {
        let w = client::World::server(m, p.base, p.server())?;
        let dx = p.party == api::DX11;
        let column = |entity: &client::Entity,
                      vk: usize,
                      d: usize,
                      id: usize,
                      size: usize|
         -> client::Result<Vec<u8>> {
            let k = w.kind(if dx { d } else { vk })?;
            if (k.id, k.stride, k.size) != (id, size, size) {
                return Err(Error::Unavailable.into());
            }
            let addr = w.column(entity, k)?.ok_or(Error::Unavailable)?;
            m.at(addr, 0, size)
        };
        let owner = w.entity(actor)?;
        let container = || column(&owner, 0x6307eb0, 0x607e700, 1118, 64);
        let data = container()?;
        client::Map::new(&data, 4096)?;
        let (keys, n) = client::array(&data, 32, 4096)?;
        let mut reply = StatusReply::default();
        if n > reply.statuses.len() {
            return Err(Error::Capacity.into());
        }
        if n != 0 {
            let values = u64::from_le_bytes(data[48..56].try_into()?);
            let handles = m.at(keys, 0, n * 8)?;
            let defs = m.at(values, 0, n * 4)?;
            for i in 0..n {
                let h = u64::from_le_bytes(handles[i * 8..][..8].try_into()?);
                let key = &defs[i * 4..][..4];
                let status = w.entity(h)?;
                let detail = column(&status, 0x635c7f8, 0x60d3048, 1710, 40)?;
                let owns = column(&status, 0x635c7d8, 0x60d3028, 1706, 8)?;
                let source = column(&status, 0x635c738, 0x60d2f88, 1700, 24)?;
                if detail[..8] != h.to_le_bytes()
                    || &detail[16..20] != key
                    || owns != actor.to_le_bytes()
                    || reply.statuses[..i].iter().any(|v| v.instance == h)
                {
                    return Err(Error::Changed.into());
                }
                let name = api::stats::text(m, p.base, dx, u32::from_le_bytes(key.try_into()?))?;
                let mut item = ActiveStatus {
                    instance: h,
                    cause: api::canonical(source[..16].try_into()?),
                    ..Default::default()
                };
                item.name
                    .get_mut(..name.len())
                    .ok_or(Error::Capacity)?
                    .copy_from_slice(&name);
                if item.name().map(str::as_bytes) != Some(name.as_slice()) {
                    return Err(Error::Unavailable.into());
                }
                reply.statuses[i] = item;
            }
            if m.at(keys, 0, n * 8)? != handles || m.at(values, 0, n * 4)? != defs {
                return Err(Error::Changed.into());
            }
        }
        if container()? != data || w.anchor != client::World::server(m, p.base, p.server())?.anchor
        {
            return Err(Error::Changed.into());
        }
        reply.count = n as u8;
        Ok(reply)
    })?;
    Ok(reply)
}

// Read the current server state, including actor identity and each instance's reported source.
// A missing application is different from a missing status container.
fn inspect(
    m: &Methods,
    target: Target,
    server_handle: u64,
    id: &CStr,
) -> Checked<StatusReply, Error> {
    let mut result = active(target, server_handle)?;
    result.intelligence = query(
        m,
        73,
        &[Input::Text(id), Input::Text(c"Intelligence")],
        |v| Ok(v.value as i32),
    )
    .map_err(|_| Error::Unavailable)?;
    if !(0..=30).contains(&result.intelligence) {
        return Err(Error::Changed);
    }
    Ok(result)
}

mod definition;
mod save;
use std::sync::{
    OnceLock,
    atomic::{AtomicU8, AtomicU64, Ordering::*},
};

struct Provider {
    definition: definition::Definition,
    target: Target,
    actor: u64,
    package: String,
    revision: u64,
    name: String,
    ownership: Ownership,
}

static PROVIDER: OnceLock<Provider> = OnceLock::new();
const IDLE: u8 = 0;
const SUBMITTED: u8 = 1;
const APPLIED: u8 = 2;
const REMOVING: u8 = 3;
const LOST: u8 = 4;
const FOREIGN: u8 = 5;

#[derive(Default)]
struct Ownership {
    phase: AtomicU8,
    instance: AtomicU64,
}

impl Ownership {
    fn begin(&self) -> Checked<(), Error> {
        self.phase
            .compare_exchange(IDLE, SUBMITTED, AcqRel, Acquire)
            .map_err(|_| Error::Busy)?;
        self.instance.store(0, Release);
        Ok(())
    }
    fn notify(&self, applied: bool, own_cause: bool) {
        let phase = self.phase.load(Acquire);
        if phase == LOST {
            return;
        }
        let next = match (phase, applied, own_cause) {
            (IDLE, true, _) => FOREIGN,
            (SUBMITTED, true, true) => APPLIED,
            (APPLIED | REMOVING | FOREIGN, false, _) => {
                self.instance.store(0, Release);
                IDLE
            }
            _ => LOST,
        };
        // Retirement may have revoked the actor while decoding this event.
        let _ = self.phase.compare_exchange(phase, next, AcqRel, Acquire);
    }
    fn bind(&self, h: u64) -> Checked<(), Error> {
        if h == 0 || self.phase.load(Acquire) != APPLIED {
            return Err(Error::Stale);
        }
        self.instance
            .compare_exchange(0, h, AcqRel, Acquire)
            .map(|_| ())
            .map_err(|_| Error::Changed)
    }
    fn observe(&self, h: u64) -> Checked<(), Error> {
        if self.phase.load(Acquire) == APPLIED && self.instance.load(Acquire) != h {
            self.phase.store(LOST, Release);
            return Err(Error::Changed);
        }
        Ok(())
    }
    fn release(&self, h: u64) -> Checked<(), Error> {
        if h == 0 || self.instance.load(Acquire) != h {
            return Err(Error::Stale);
        }
        self.phase
            .compare_exchange(APPLIED, REMOVING, AcqRel, Acquire)
            .map_err(|_| Error::Conflict)?;
        Ok(())
    }
}

// This listener also runs when the client has no subscription. A notification
// can invalidate ownership but can never grant removal by itself.
pub(in crate::player::inapi) fn event(id: u32, args: usize, valid: impl FnOnce() -> bool) {
    let Some(p) = PROVIDER.get() else { return };
    if !status_change::relevant(id) {
        return;
    }
    if !valid() {
        p.ownership.phase.store(LOST, Release);
        return;
    }
    match status_change::event(id, args, p.target.uuid) {
        Ok(Some(row)) if row.name() == Some(p.name.as_str()) => {
            let applied = row.applied == 1;
            p.ownership.notify(applied, row.cause == p.target.uuid);
            if !applied {
                save::disarm();
            } else if p.ownership.phase.load(Acquire) == APPLIED {
                // Do not wait for the guest to request a snapshot. Bind the
                // unique server entity while the Story notification is live.
                let result = bind(p);
                if result.is_err() {
                    p.ownership.phase.store(LOST, Release);
                }
            }
        }
        Err(_) => p.ownership.phase.store(LOST, Release),
        _ => {}
    }
}

fn bind(p: &Provider) -> Checked<(), Error> {
    let reply = active(p.target, p.actor)?;
    let row = selected(&reply, &p.name)?.ok_or(Error::Changed)?;
    if row.cause != p.target.uuid {
        return Err(Error::Changed);
    }
    save::arm(p.definition.key, p.actor, row.instance).map_err(|_| Error::OutcomeUnknown)?;
    p.ownership.bind(row.instance)
}

pub(in crate::player::inapi) fn retire(world: u64) {
    if let Some(p) = PROVIDER.get().filter(|p| p.target.world <= world) {
        p.ownership.phase.store(LOST, Release);
        save::disarm();
    }
}

fn selected<'a>(reply: &'a StatusReply, name: &str) -> Checked<Option<&'a ActiveStatus>, Error> {
    let mut rows = reply
        .active()
        .ok_or(Error::Capacity)?
        .iter()
        .filter(|s| s.name() == Some(name));
    let first = rows.next();
    if rows.next().is_some() {
        return Err(Error::Ambiguous);
    }
    Ok(first)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::player::inapi) fn execute(
    session: &Session,
    scope: Scope,
    target: Target,
    server_handle: u64,
    op: StatusRequest,
    owner: &str,
    revision: u64,
    valid: impl Fn() -> bool,
    start: impl Fn() -> Checked<(), Error>,
) -> Checked<StatusReply, Error> {
    if !op.valid() || owner.is_empty() || revision == 0 {
        return Err(Error::Invalid);
    }
    let name = op.name().ok_or(Error::Invalid)?;
    let m = &Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    let uuid = target.uuid();
    let id = CString::new(uuid.as_str()).map_err(|_| Error::Invalid)?;
    let label = CString::new(name).map_err(|_| Error::Invalid)?;
    let check = || valid() && super::scope(session, scope.owner) == Ok(scope);
    control(m, &id, &uuid)?;
    if !check() {
        return Err(Error::Stale);
    }
    let mut reply = inspect(m, target, server_handle, &id)?;
    let prior = selected(&reply, name)?.copied();
    use Input::*;
    let actor = Text(&id);
    let status = Text(&label);
    let q = |ord, args: &[Input]| {
        query(m, ord, args, |v| Ok(v.value as u32)).map_err(|_| Error::Unavailable)
    };
    if op.action != 0
        && (q(29, &[actor])? != 0
            || q(555, &[actor])? != 1
            || q(695, &[actor])? != 0
            || q(1262, &[actor])? != 0)
    {
        return Err(Error::Busy);
    }
    if op.action == 1 {
        if PROVIDER.get().is_some() || prior.is_some() {
            return Err(Error::Conflict);
        }
        if !check() {
            return Err(Error::Stale);
        }
        save::ensure(session).map_err(|_| Error::Unavailable)?;
        if !check() {
            return Err(Error::Stale);
        }
        start()?;
        let d = definition::create(session, name, op.intelligence)?;
        save::prepare(d.key, server_handle).map_err(|_| Error::OutcomeUnknown)?;
        PROVIDER
            .set(Provider {
                definition: d,
                target,
                actor: server_handle,
                package: owner.to_owned(),
                revision,
                name: name.to_owned(),
                ownership: Ownership::default(),
            })
            .map_err(|_| Error::OutcomeUnknown)?;
    }
    let Some(p) = PROVIDER.get().filter(|p| p.name == name) else {
        return if op.action == 0 {
            Ok(reply)
        } else {
            Err(Error::Unavailable)
        };
    };
    reply.bonus = definition::read(session, &p.definition)?;
    if op.action == 1 && reply.bonus != op.intelligence {
        return Err(Error::OutcomeUnknown);
    }
    if p.target != target
        || p.actor != server_handle
        || p.package != owner
        || p.revision != revision
    {
        return if op.action == 0 {
            Ok(reply)
        } else {
            Err(Error::Stale)
        };
    }
    if query(m, 779, &[status], text)
        .map_err(|_| Error::Unavailable)?
        .as_c_str()
        != c"BOOST"
        || q(774, &[actor, status])? != u32::from(prior.is_some())
    {
        return Err(Error::Changed);
    }
    if op.action != 3 && (!save::healthy() || p.ownership.phase.load(Acquire) == LOST) {
        return Err(Error::OutcomeUnknown);
    }
    if op.action == 0 {
        if let Some(row) = prior
            && row.cause == target.uuid
        {
            p.ownership.observe(row.instance)?;
        }
        return Ok(reply);
    }
    if op.action == 1 {
        return Ok(reply);
    }
    let (ord, _, _, tags) = if op.action == 2 { APPLY } else { REMOVE };
    let call =
        cower::command(session, scope, ord, tags.len() as u32).map_err(|_| Error::Unavailable)?;
    let apply = [actor, status, Real(120.), Integer(0), actor];
    let remove = [actor, status, actor];
    let inputs: &[Input] = if op.action == 2 {
        if prior.is_some() {
            return Err(Error::Conflict);
        }
        if reply.intelligence + i32::from(reply.bonus) > 20
            || reply.count as usize == reply.statuses.len()
        {
            return Err(Error::Capacity);
        }
        &apply
    } else {
        let current = prior.ok_or(Error::Stale)?;
        if current.instance != op.instance || current.cause != target.uuid {
            return Err(Error::Stale);
        }
        &remove
    };
    let mut error = Error::Unavailable;
    Arguments::new(m)
        .dispatch(tags, inputs, |first| {
            if !check() {
                error = Error::Stale;
                return Err("expired request");
            }
            if let Err(e) = start() {
                error = e;
                return Err("expired request");
            }
            let claim = if op.action == 2 {
                p.ownership.begin()
            } else {
                p.ownership.release(op.instance)
            };
            if let Err(e) = claim {
                error = e;
                return Err("ownership changed");
            }
            error = Error::OutcomeUnknown;
            // SAFETY: pinned DIV callback and descriptor schema, controlled live
            // target and validated Story owner. DIV returns dispatch only.
            Ok(unsafe { call(handle(ord, 1), first) })
        })
        .map_err(|_| error)?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIRST: u64 = 0x200000100002ec2;
    const REUSED: u64 = FIRST + (1 << 32);
    #[test]
    fn independent_self_application_never_authorizes_removal() {
        let state = Ownership::default();
        state.notify(true, true);
        state.observe(FIRST).unwrap();
        assert_eq!(state.bind(FIRST), Err(Error::Stale));
        assert_eq!(state.release(FIRST), Err(Error::Stale));
        assert_eq!(state.begin(), Err(Error::Busy));
        state.notify(false, false);
        state.begin().unwrap();
    }
    #[test]
    fn only_the_bound_instance_can_be_removed_once() {
        let state = Ownership::default();
        state.begin().unwrap();
        assert_eq!(state.release(FIRST), Err(Error::Stale));
        state.notify(true, true);
        assert_eq!(state.release(FIRST), Err(Error::Stale));
        state.bind(FIRST).unwrap();
        assert_eq!(state.release(REUSED), Err(Error::Stale));
        state.release(FIRST).unwrap();
        assert_eq!(state.release(FIRST), Err(Error::Conflict));
        state.notify(false, true);
        assert_eq!(state.release(FIRST), Err(Error::Stale));
        state.begin().unwrap();
    }
    #[test]
    fn a_replacement_or_delayed_event_cannot_recover_lost_ownership() {
        let state = Ownership::default();
        state.begin().unwrap();
        state.notify(true, true);
        state.bind(FIRST).unwrap();
        assert_eq!(state.observe(REUSED), Err(Error::Changed));
        state.notify(false, true);
        state.notify(true, true);
        assert!(state.release(FIRST).is_err());
        assert!(state.release(REUSED).is_err());
        assert_eq!(state.begin(), Err(Error::Busy));
    }
    #[test]
    fn notification_with_different_cause_cannot_commit() {
        let state = Ownership::default();
        state.begin().unwrap();
        state.notify(true, false);
        assert!(state.bind(FIRST).is_err());
        assert!(state.release(FIRST).is_err());
    }
}
