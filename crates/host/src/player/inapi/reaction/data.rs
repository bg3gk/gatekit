//! Steam 27290467 ECS. The action UUID crosses replicas. Handles do not.
use super::super::{
    components,
    stats::{self, Price},
    story::Name,
};
use super::*;
use client::{Entity, Map, World, array};
type Read<T> = client::Result<T>;
const POINT: Id = 0x45ff0f48_b210_4024_972f_b64a44dc6985u128.to_be_bytes();
const ATTACK: &[u8] = b"Interrupt_AttackOfOpportunity";
thread_local! {static SINGLETON:std::cell::RefCell<client::Archetypes>=Default::default();}

fn check(ok: bool) -> Read<()> {
    ok.then_some(()).ok_or(Error::Stale.into())
}
fn wide(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn uuid(b: &[u8]) -> Read<Id> {
    let id = canonical(b[..16].try_into()?);
    check(id != [0; 16])?;
    Ok(id)
}

struct View<'a, 'm> {
    w: &'a World<'m, Local>,
    dx: bool,
}

impl View<'_, '_> {
    fn kind(&self, id: usize) -> Read<Kind> {
        components::kind(self.w, self.dx, id)
    }
    // Resolve each participant once within this single ECS sample. Nothing
    // borrowed from the storage directory survives the callback.
    fn row(&self, entity: &Entity, id: usize) -> Read<Vec<u8>> {
        self.field(entity, self.kind(id)?)
    }
    fn field(&self, entity: &Entity, k: Kind) -> Read<Vec<u8>> {
        let at = self.w.column(entity, k)?.ok_or(Error::Stale)?;
        self.w.m.at(at, 0, k.size)
    }
    fn points(&self, actor: &Entity) -> Read<u32> {
        components::points(self.w, self.dx, actor, POINT)
    }
    fn member(&self, actor: &Entity, h: u64) -> Read<u32> {
        let m = self.w.m;
        let (p, n) = array(&self.row(actor, 857)?, 0, 64)?;
        check(
            n != 0
                && m.at(p, 0, n * 8)?
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .filter(|&&b| u64::from_le_bytes(b) == h)
                    .count()
                    == 1,
        )?;
        let entry = self.w.entity(h)?;
        let b = self.row(&entry, 858)?;
        check(wide(&b, 16) == actor.handle && self.w.column(&entry, self.kind(856)?)?.is_none())?;
        let index = word(&b, 0);
        check(stats::text(m, self.w.base, self.dx, index)? == ATTACK)?;
        Ok(index)
    }
    fn participants(&self, a: &Entity, target: u64) -> Read<[Id; 3]> {
        let t = self.w.entity(target)?;
        let participant = self.kind(775)?;
        let identity = self.kind(2082)?;
        let combat = wide(&self.field(a, participant)?, 0);
        check(a.handle != target && combat == wide(&self.field(&t, participant)?, 0))?;
        Ok([
            uuid(&self.field(a, identity)?)?,
            uuid(&self.field(&t, identity)?)?,
            uuid(&self.row(&self.w.entity(combat)?, 776)?)?,
        ])
    }

    fn pending(&self, world: u64) -> Read<Option<u64>> {
        let k = self.kind(1454)?;
        let [e] = SINGLETON
            .with_borrow_mut(|c| self.w.singletons([k], c, world))?
            .ok_or(Error::Unavailable)?;
        let (addr, n) = array(&self.field(&e, k)?, 0, 8)?;
        match n {
            0 => Ok(None),
            1 => Ok(Some(addr)),
            _ => Err(Error::Ambiguous.into()),
        }
    }
    fn read(
        &self,
        world: u64,
        actor: Option<Id>,
        generation: u64,
        serial: u64,
        prior: Option<Question>,
    ) -> Read<(Option<Question>, u32)> {
        let m = self.w.m;
        let pending = self.pending(world)?;
        if let Some(q) = prior {
            let actor = actor.ok_or(Error::Stale)?;
            check(
                q.generation == generation && q.offer.world == world && q.offer.reactor == actor,
            )?;
            if pending.is_none() {
                let source = self.w.entity(q.actors[0])?;
                check(uuid(&self.row(&source, 2082)?)? == actor)?;
                return Ok((None, self.points(&source)?));
            }
        }
        let Some(at) = pending else {
            return Ok((None, 0));
        };
        let event = uuid(&m.at(at, 0, 16)?)?;
        let actors = pair(m, at, 16)?;
        if let Some(old) = prior.filter(|q| q.actors[0] != actors[0]) {
            check(Some(uuid(&self.row(&self.w.entity(old.actors[0])?, 2082)?)?) == actor)?;
        }
        let source = self.w.entity(actors[0])?;
        let [reactor, provoker, combat] = self.participants(&source, actors[1])?;
        check(actor.is_none_or(|expected| reactor == expected) && m.at(at, 16 + 0x108, 1)? == [0])?;
        let map = m.at(at, 16 + 0x108 + 8 + 0x108, 60)?;
        if array(&map, 32, 64)?.1 != 1 {
            return Err(Error::Ambiguous.into());
        }
        let options = Map::new(&map, 64)?
            .one(m, 8, 48, |k| wide(k, 0) == actors[0])?
            .ok_or(Error::Stale)?;
        let bucket = m.at(options, 0, 48)?;
        let (p, n) = array(&bucket, 32, 64)?;
        if n != 1 || array(&bucket, 16, 64)?.1 != 1 {
            return Err(Error::Ambiguous.into());
        }
        let member = wide(&m.at(p, 0, 8)?, 0);
        let interrupt = self.member(&source, member)?;
        let prefs = self.row(&source, 860)?;
        let pref = Map::new(&prefs, 64)?
            .one(m, 4, 1, |k| word(k, 0) == interrupt)?
            .ok_or(Error::Unavailable)?;
        check(m.at(pref, 0, 1)? == [3])?;
        let points = self.points(&source)?;
        let prototype = stats::interrupt(m, self.w.base, self.dx, interrupt, POINT).ok();
        let (cost_state, cost) = match prototype.as_ref().map(|p| p.price) {
            Some(Price::Points(n))
                if super::super::boosts::unmodified(self.w, self.dx, actors[0])
                    .unwrap_or(false) =>
            {
                (COST_REACTION, n)
            }
            Some(Price::Unsupported) => (COST_UNSUPPORTED, 0),
            _ => (COST_UNKNOWN, 0),
        };
        let action = prototype
            .as_ref()
            .and_then(|p| p.properties.as_deref())
            .and_then(|properties| stock::action(self.w, self.dx, actors[0], properties))
            .unwrap_or([0; 128]);
        let mut q = Question {
            binding: prototype.map(|p| p.binding),
            offer: ReactionOffer {
                world,
                session: session()?,
                question: serial - 1,
                option: serial,
                player: 0,
                combat,
                event,
                reactor,
                provoker,
                available: 0,
                definition: Name::new(ATTACK).ok_or(Error::Unavailable)?.into_array(),
                action,
                cost_state,
                cost,
                accept_reason: ANSWER_UNAVAILABLE,
                decline_reason: ANSWER_UNAVAILABLE,
                points,
            },
            generation,
            actors,
            member,
            interrupt,
            shared: 0,
            choice: 0,
            controlled: 0,
        };
        if let Some(old) = prior {
            if old.offer.event == event {
                q.offer.question = old.offer.question;
            }
            q.offer.player = old.offer.player;
            q.offer.available = old.offer.available;
            q.offer.accept_reason = old.offer.accept_reason;
            q.offer.decline_reason = old.offer.decline_reason;
            q.shared = old.shared;
            q.choice = old.choice;
            q.controlled = old.controlled;
            if q != old {
                // Publish the replacement only after a fresh client join.
                q.shared = 0;
                q.choice = 0;
                q.controlled = 0;
                q.offer.player = 0;
                q.offer.available = 0;
                q.offer.accept_reason = ANSWER_UNAVAILABLE;
                q.offer.decline_reason = ANSWER_UNAVAILABLE;
            }
        }
        check(uuid(&m.at(at, 0, 16)?)? == event)?;
        Ok((Some(q), points))
    }
}
fn pair(m: &Local, at: u64, offset: usize) -> Read<[u64; 2]> {
    let b = m.at(at, offset + 0xa8, 0x59)?;
    check(b[0] == 4 && b[0x58] == 0)?;
    Ok([wide(&b, 8), wide(&b, 24)])
}

pub(super) fn server(
    actor: Option<Id>,
    generation: u64,
    serial: u64,
    prior: Option<Question>,
) -> Result<(u64, Option<Question>, u32), Error> {
    let (world, result, _, _) = observe(prior.map(|q| q.offer.world), |source, proof, world| {
        let w = World::server(source, proof.base, proof.server())?;
        let v = View {
            w: &w,
            dx: proof.party == DX11,
        };
        let value = v.read(world, actor, generation, serial, prior)?;
        unchanged(
            w.anchor,
            World::server(source, proof.base, proof.server())?.anchor,
        )?;
        Ok(value)
    })?;
    Ok((world, result.0, result.1))
}

pub(super) fn join(
    q: Question,
    shared: u64,
    choice: u64,
    source: u64,
    player: usize,
) -> Result<Question, Error> {
    let (_, value, _, _) = observe(Some(q.offer.world), |m, p, g| {
        in_world(m, p, |w| {
            let (a, local, actor) = selection(w, p, g)?;
            check(a.instance == source && a.uuid == q.offer.reactor && local == player as u64)?;
            let v = View {
                w,
                dx: p.party == DX11,
            };
            let row = v.row(&w.entity(shared)?, 855)?;
            let actors = [wide(&row, 0xb0), wide(&row, 0xc0)];
            check(
                row[0xa8] == 4
                    && row[0x100] == 0
                    && actors[0] == source
                    && uuid(&row[0x118..])? == q.offer.event,
            )?;
            let (items, n) = array(&row, 0x108, 32)?;
            if n != 1 {
                return Err(Error::Ambiguous.into());
            }
            let action = m.at(items, 0, 16)?;
            check(wide(&action, 0) == source && wide(&action, 8) == choice)?;
            check(v.member(&actor, choice)? == q.interrupt)?;
            check(
                v.participants(&actor, actors[1])?
                    == [q.offer.reactor, q.offer.provoker, q.offer.combat],
            )?;
            let mut next = q;
            next.offer.player = a.player;
            next.controlled = source;
            next.choice = choice;
            next.shared = shared;
            if q.shared != 0 {
                unchanged(q, next)?;
            }
            Ok(next)
        })
    })?;
    Ok(value)
}
