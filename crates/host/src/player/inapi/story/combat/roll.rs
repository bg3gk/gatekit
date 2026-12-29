//! Steam 27290467. Resolve the critical threshold at the server's call from
//! ResolveAttackRollAgainstDC to RollDiceWithBoostsAgainstDC. The game owns
//! the draw, result record, verdict, damage and all later Story events.
use super::super::{
    image::Session,
    memory::{Local, Memory},
    thread,
};
use crate::player::{
    CLOSED, LIVE,
    exchange::extensions::decide,
    inapi::{events::attack, routing},
    visitor::call,
};
use gatekit_sdk::{
    bindings as abi,
    extensions::{Contribution, Proposal},
    inapi::{AttackRoll, Error},
};
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering::*},
    },
    time::Instant,
};

const KEY: u64 = u64::from_le_bytes(*b"GKATTACK");
const ORIGINAL: [u8; 5] = [0xe8, 0x75, 0xe9, 0xfe, 0xff];
static SITE: OnceLock<Site> = OnceLock::new();
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static RESERVED: AtomicBool = AtomicBool::new(false);
static REVOKED: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<State> = Mutex::new(State {
    armed: None,
    uncertain: false,
});

struct Site {
    call: usize,
    original: usize,
    relay: OnceLock<Option<usize>>,
}

impl Site {
    fn pristine(&self) -> bool {
        Local.read(self.call) == Some(ORIGINAL)
    }

    fn change(&self, action: u32) -> i32 {
        call::exchange(
            self.call,
            self.original,
            intercept as *const () as usize,
            &self.relay,
            [0xc6, 0x45],
            action,
        )
    }

    fn restore(&self) -> bool {
        self.change(abi::DETACH) == abi::OK
            && self.change(abi::VERIFY_GONE) == abi::OK
            && self.pristine()
    }
}

struct State {
    armed: Option<Trial>,
    uncertain: bool,
}

// A cancellation can race a borrowed sample. Never wait for the reader.
// Every holder checks again *after* dropping its lock. The retiring caller
// does the same, covering the gap between try_lock and publishing revocation.
struct DrainRelease;

impl Drop for DrainRelease {
    fn drop(&mut self) {
        if REVOKED.load(Acquire) != 0
            && let Ok(mut state) = STATE.try_lock()
        {
            let id = REVOKED.swap(0, AcqRel);
            if state.armed.take_if(|t| t.id == id).is_some()
                && !SITE.get().is_some_and(Site::restore)
            {
                state.uncertain = true;
            }
        }
    }
}

struct Trial {
    id: u64,
    thread: u32,
    world: u64,
    pair: [u64; 2],
    rules: Vec<Contribution>,
    report: AttackRoll,
    pending: bool,
}

// Keep one exclusive physical reservation for the resident adapter. The
// actual call is redirected only between dispatch and observation/revocation.
// Late entries can always forward through the original process-lifetime site.
unsafe extern "C" fn reservation(key: u64, generation: u64, action: u32) -> i32 {
    if key != KEY || generation != 0 {
        return abi::REJECTED;
    }
    let Some(site) = SITE.get() else {
        return abi::REJECTED;
    };
    if action == abi::DETACH {
        RESERVED.store(false, Release);
        ACTIVE.store(0, Release);
    }
    let _drain = DrainRelease;
    let Ok(mut state) = STATE.try_lock() else {
        return abi::UNCERTAIN;
    };
    match action {
        abi::ATTACH if !state.uncertain && state.armed.is_none() && site.pristine() => {
            RESERVED.store(true, Release);
            abi::OK
        }
        abi::VERIFY if RESERVED.load(Acquire) && !state.uncertain => {
            if state.armed.is_some() {
                site.change(action)
            } else if site.pristine() {
                abi::OK
            } else {
                abi::UNCERTAIN
            }
        }
        abi::DETACH => {
            if state.armed.take().is_some() && !site.restore() {
                state.uncertain = true;
            }
            if state.uncertain {
                abi::UNCERTAIN
            } else {
                abi::OK
            }
        }
        abi::VERIFY_GONE if !state.uncertain && state.armed.is_none() && site.pristine() => abi::OK,
        _ => abi::REJECTED,
    }
}

fn addresses(image: &str) -> Option<(u32, usize)> {
    match image {
        "bg3.exe" => Some((0x106df66, 0x105c8e0)),
        "bg3_dx11.exe" => Some((0x106cef6, 0x105b870)),
        _ => None,
    }
}

fn reserve(session: &Session) -> Result<&'static Site, Error> {
    let (offset, target) = addresses(session.image.name).ok_or(Error::Unavailable)?;
    let site = SITE.get_or_init(|| Site {
        call: session.base + offset as usize,
        original: session.base + target,
        relay: OnceLock::new(),
    });
    if site.call != session.base + offset as usize || site.original != session.base + target {
        return Err(Error::Stale);
    }
    if !RESERVED.load(Acquire) {
        let claim = abi::Binding::module(
            KEY,
            "inapi.attack-roll",
            session.digest,
            offset,
            5,
            "x64-direct-call",
            reservation,
        )
        .exclusive();
        routing::binding_hub()
            .ok_or(Error::Unavailable)?
            .register("gatekit/inapi-attack-roll", &[claim])
            .map_err(|_| Error::Unavailable)?;
    }
    Ok(site)
}

pub(in crate::player::inapi) fn arm(
    session: &Session,
    actor: u64,
    target: u64,
    world: u64,
    id: u64,
    threshold: i32,
) -> Result<(), Error> {
    if id == 0
        || world == 0
        || actor == target
        || actor == 0
        || target == 0
        || !matches!(threshold, 0 | 2..=20)
    {
        return Err(Error::Invalid);
    }
    let rules = if threshold == 0 {
        Vec::new()
    } else {
        vec![Contribution {
            owner: "gatekit/inapi-attack-roll".into(),
            token: id,
            proposal: Proposal::Replace(threshold),
        }]
    };
    let site = reserve(session)?;
    let _drain = DrainRelease;
    let mut state = STATE.try_lock().map_err(|_| Error::Busy)?;
    if state.armed.is_some() {
        return Err(Error::Busy);
    }
    if state.uncertain || !RESERVED.load(Acquire) || CLOSED.load(Acquire) || !site.pristine() {
        return Err(Error::Unavailable);
    }
    let status = site.change(abi::ATTACH);
    if status == abi::REJECTED {
        return Err(Error::Unavailable);
    }
    if status != abi::OK
        || site.change(abi::VERIFY) != abi::OK
        || CLOSED.load(Acquire)
        || !RESERVED.load(Acquire)
    {
        state.uncertain = !site.restore() || status != abi::OK;
        return Err(if state.uncertain {
            Error::OutcomeUnknown
        } else {
            Error::Unavailable
        });
    }
    state.armed = Some(Trial {
        id,
        thread: thread(),
        world,
        pair: [actor, target],
        rules,
        report: AttackRoll::default(),
        pending: false,
    });
    ACTIVE.store(id, Release);
    Ok(())
}

pub(in crate::player::inapi) fn release(id: u64) -> Result<AttackRoll, Error> {
    let site = SITE.get().ok_or(Error::Unavailable)?;
    let _ = ACTIVE.compare_exchange(id, 0, AcqRel, Acquire);
    let _drain = DrainRelease;
    let mut state = STATE.try_lock().map_err(|_| {
        REVOKED.fetch_max(id, AcqRel);
        Error::OutcomeUnknown
    })?;
    let trial = state.armed.take_if(|t| t.id == id).ok_or(Error::Stale)?;
    if !site.restore() {
        state.uncertain = true;
        return Err(Error::OutcomeUnknown);
    }
    if trial.pending {
        return Err(Error::OutcomeUnknown);
    }
    Ok(AttackRoll {
        restored: 1,
        ..trial.report
    })
}

// The caller keeps the roller at RBP+30, the two entity references at
// RBP+A0 and RBP+100, and the roll result at RBP+210. No borrow escapes.
fn pair(memory: &impl Memory, roller: usize, result: usize) -> Option<[u64; 2]> {
    if roller == 0 || roller.checked_add(0x1e0)? != result {
        return None;
    }
    let get = |at: usize| memory.read(roller + at).map(u64::from_le_bytes);
    let actor = get(0)?;
    let world = get(8)?;
    (world != 0 && actor == get(0x70)? && world == get(0x78)? && world == get(0xd8)?)
        .then_some([actor, get(0xd0)?])
}

fn claim(
    id: u64,
    roller: usize,
    roll: usize,
    result: usize,
    dc: i32,
    reduction: i32,
) -> Option<i32> {
    let _drain = DrainRelease;
    let mut state = STATE.try_lock().ok()?;
    let t = state.armed.as_mut()?;
    if t.id != id
        || thread() != t.thread
        || !(0..=18).contains(&reduction)
        || Local.read::<1>(roll)? != [5]
        || pair(&Local, roller, result)? != t.pair
        || LIVE.get()?.client_view().ok()?.0 != t.world
        || !attack::live_roll(id)
        || CLOSED.load(Acquire)
        || !RESERVED.load(Acquire)
    {
        return None;
    }
    t.resolve(&ACTIVE, dc, reduction)
}

impl Trial {
    fn resolve(&mut self, active: &AtomicU64, dc: i32, reduction: i32) -> Option<i32> {
        active.compare_exchange(self.id, 0, AcqRel, Acquire).ok()?;
        // Argument 10 is a reduction from the die size. Resolve in the public
        // unit (natural d20 threshold) and leave every other input unchanged.
        let decision = decide(20 - reduction, false, std::mem::take(&mut self.rules));
        self.pending = true;
        self.report.original = decision.original;
        self.report.applied = decision.value;
        self.report.dc = dc;
        Some(20 - decision.value)
    }
}

fn sample(memory: &impl Memory, result: usize, total: i32) -> Option<(i32, i32, u32)> {
    if memory.word(result, 0)? as i32 != total {
        return None;
    }
    // Only the threshold is optional. Never read its payload when absent.
    let threshold = match memory.read::<1>(result.checked_add(20)?)? {
        [0] => 0,
        [1] => match memory.word(result, 16)? as i32 {
            t @ 2..=20 => t,
            _ => return None,
        },
        _ => return None,
    };
    let natural = memory.word(result, 4)? as i32;
    let critical = memory.read::<1>(result + 12)?[0] as u32;
    ((1..=20).contains(&natural) && critical <= 2).then_some((threshold, natural, critical))
}

type Original = unsafe extern "system" fn(
    usize,
    usize,
    u64,
    usize,
    usize,
    usize,
    i32,
    u8,
    usize,
    i32,
    u8,
    usize,
) -> i32;

unsafe extern "system" fn intercept(
    manager: usize,
    env: usize,
    key: u64,
    roller: usize,
    view: usize,
    roll: usize,
    dc: i32,
    side: u8,
    flags: usize,
    reduction: i32,
    maximize: u8,
    result: usize,
) -> i32 {
    // SITE is immutable and initialized before a relay can be published.
    let original: Original = unsafe { std::mem::transmute(SITE.get().unwrap().original) };
    let id = ACTIVE.load(Acquire);
    let start = Instant::now();
    let adjusted = if id != 0 && key == 2 && side == 1 && maximize == 0 {
        claim(id, roller, roll, result, dc, reduction)
    } else {
        None
    };
    let before = start.elapsed();
    let total = unsafe {
        original(
            manager,
            env,
            key,
            roller,
            view,
            roll,
            dc,
            side,
            flags,
            adjusted.unwrap_or(reduction),
            maximize,
            result,
        )
    };
    if adjusted.is_some() {
        let after = Instant::now();
        let _drain = DrainRelease;
        if let Ok(mut state) = STATE.try_lock()
            && let Some(t) = state.armed.as_mut().filter(|t| t.id == id && t.pending)
        {
            if let Some((threshold, natural, critical)) = sample(&Local, result, total) {
                t.report.threshold = threshold;
                t.report.natural = natural;
                t.report.total = total;
                t.report.critical = critical;
            }
            t.report.elapsed_ns = (before + after.elapsed()).as_nanos() as u64;
            t.pending = false;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_call_sites_match_the_recorded_displacement() {
        let displacement = i32::from_le_bytes(ORIGINAL[1..].try_into().unwrap());
        for image in ["bg3.exe", "bg3_dx11.exe"] {
            let (site, destination) = addresses(image).unwrap();
            assert_eq!(
                (site + 5).checked_add_signed(displacement),
                Some(destination as u32)
            );
        }
        assert!(addresses("different.exe").is_none());
    }

    #[test]
    fn rule_is_scoped_once_and_conflict_keeps_the_game_threshold() {
        let offer = |threshold| Contribution {
            owner: format!("test/{threshold}"),
            token: 7,
            proposal: Proposal::Replace(threshold),
        };
        for (rules, expected) in [
            (vec![], 1),
            (vec![offer(2)], 18),
            (vec![offer(2), offer(4)], 1),
            (vec![offer(4), offer(2)], 1),
        ] {
            let mut trial = Trial {
                id: 7,
                thread: 5,
                world: 1,
                pair: [10, 11],
                rules,
                report: AttackRoll::default(),
                pending: false,
            };
            let active = AtomicU64::new(8);
            assert_eq!(trial.resolve(&active, 13, 1), None);
            assert_eq!(active.load(Acquire), 8);
            active.store(7, Release);
            assert_eq!(trial.resolve(&active, 13, 1), Some(expected));
            assert_eq!(trial.report.original, 19);
            assert_eq!(trial.report.applied, 20 - expected);
            assert_eq!(trial.report.dc, 13);
            assert_eq!(trial.resolve(&active, 13, 1), None);
        }
    }

    #[test]
    fn exact_pair_and_return_record_are_independent() {
        let mut stack = [0u64; 64];
        stack[0] = 41;
        stack[1] = 32;
        stack[0x70 / 8] = 41;
        stack[0x78 / 8] = 32;
        stack[0xd0 / 8] = 42;
        stack[0xd8 / 8] = 32;
        let base = stack.as_ptr() as usize;
        let result = base + 0x1e0;
        assert_eq!(pair(&Local, base, result), Some([41, 42]));
        assert_eq!(pair(&Local, base, result - 8), None);
        stack[0xd8 / 8] = 64;
        assert_eq!(pair(&Local, base, result), None);
        stack[60] = (13 << 32) | 18;
        stack[61] = 1 << 32;
        stack[62] = 0xa3439bd1;
        assert_eq!(sample(&Local, result, 18), Some((0, 13, 1)));
        stack[62] = 1 << 32;
        assert_eq!(sample(&Local, result, 18), None);
        stack[62] |= 2;
        assert_eq!(sample(&Local, result, 17), None);
        assert_eq!(sample(&Local, result, 18), Some((2, 13, 1)));
        std::hint::black_box(stack);
    }
}
