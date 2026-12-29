//! Built-in game transport for one Wasm future. Its worker owns the
//! sequential reader and action receiver. Engine callbacks only signal it.
use crate::player::inapi::{self, events::Signal};
use Resume::Inapi as reply;
use gatekit_sdk::{
    self as sdk,
    inapi::{
        Controlled, Error, HealthUpdate, ReactionCursor, ReactionSubscription, Target, encode,
        encode_health_update, encode_reaction_update,
    },
};
use gatekit_session::inspector::Wake;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::Acquire},
    },
    time::Instant,
};

mod actions;
mod input;
#[cfg(test)]
pub(super) mod tests;

pub(super) const IMMEDIATE: usize = 16;
pub(super) type Selection = Result<Controlled, Error>;

// Variable-length nearby results fit the guest buffer as SDK records.
// Decimal JSON arrays can exceed that buffer even within the row limit.
#[derive(Debug, PartialEq)]
pub(super) enum Resume {
    Event(Value),
    Inapi(u32, Vec<u8>),
}

impl Resume {
    pub(super) fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Event(row) => row.to_string().into_bytes(),
            Self::Inapi(key, payload) => {
                let mut frame = Vec::with_capacity(5 + payload.len());
                frame.push(0);
                frame.extend(key.to_le_bytes());
                frame.extend_from_slice(payload);
                frame
            }
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct Cost {
    pub(super) reads: u64,
    read_ns: u64,
    pub(super) registrations: u64,
    register_ns: u64,
    pub(super) updates: u64,
    pub(super) wakes: u64,
    pub(super) delivery_ns: u64,
    pub(super) submissions: u64,
    submit_ns: u64,
    pub(super) waits: u64,
    ready_ns: u64,
}

#[derive(Serialize)]
pub(super) struct Game {
    #[serde(serialize_with = "serialize_world")]
    pub(super) world: u64,
    pub(super) event: String,
    pub(super) position: Option<String>,
    pub(super) gaps: u64,
    #[serde(flatten)]
    pub(super) cost: Cost,
    #[serde(skip)]
    reader_owner: String,
    #[serde(skip)]
    action_owner: String,
    #[serde(skip)]
    input: input::Client,
    #[serde(skip)]
    pub(super) remaining: usize,
    #[serde(skip)]
    pub(super) reader: Option<Reader>,
    #[serde(skip)]
    action: Option<actions::Pending>,
    #[serde(skip)]
    delivery: Option<Instant>,
}

fn serialize_world<S: serde::Serializer>(world: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(world)
}

impl Game {
    pub(super) fn package(id: &str, generation: u64, world: u64) -> Self {
        let owner = format!("wasm:{id}:{generation}");
        Self::new(owner.clone(), owner, world)
    }

    pub(super) fn console(id: u64, generation: u64, world: u64) -> Self {
        // Console clients can reconnect and recover actions across task
        // generations. Reader lifetimes remain local to each future.
        Self::new(
            format!("console:task:{id}:{generation}"),
            String::new(),
            world,
        )
    }

    fn new(reader_owner: String, action_owner: String, world: u64) -> Self {
        Self {
            reader_owner,
            action_owner,
            input: input::Client::default(),
            world,
            remaining: 0,
            event: String::new(),
            position: None,
            gaps: 0,
            cost: Cost::default(),
            reader: None,
            action: None,
            delivery: None,
        }
    }

    pub(super) fn clear(&mut self) {
        self.reader = None;
        self.action = None;
    }

    /// A change of non-input subscription only clears the pending receiver.
    /// Leaving this scope also withdraws held input and device ownership.
    pub(super) fn retire(&mut self) {
        self.clear();
        self.input.release();
    }

    pub(super) fn watching(&self) -> bool {
        self.reader.is_some() || self.action.is_some()
    }

    pub(super) fn awaiting_action(&self) -> bool {
        self.action.is_some()
    }

    pub(super) fn renew(&mut self) {
        self.remaining = IMMEDIATE;
    }

    pub(super) fn charge(&mut self) -> Result<(), String> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("Immediate InAPI request limit exceeded")?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Source {
    Health(ReactionCursor),
    AwaitSnapshot(ReactionSubscription),
    Combat(ReactionCursor),
}

impl Source {
    fn next(self) -> u32 {
        match self {
            Self::Health(_) => sdk::INAPI_HEALTH_NEXT,
            Self::AwaitSnapshot(_) => sdk::INAPI_COMBAT_SUBSCRIBE,
            Self::Combat(_) => sdk::INAPI_COMBAT_NEXT,
        }
    }
}

pub(super) struct Reader {
    pub(super) source: Source,
    pub(super) owner: String,
    ready: Arc<AtomicBool>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        // One owner per task generation. The worker can drain a reader
        // even when a native callback currently holds the history lock.
        match self.source {
            Source::Health(_) => inapi::health_disconnect(&self.owner),
            Source::Combat(_) | Source::AwaitSnapshot(_) => inapi::reaction_disconnect(&self.owner),
        }
    }
}

pub(super) fn target(bytes: &[u8], world: u64) -> Result<Target, Error> {
    let t = Target::decode(bytes).ok_or(Error::Invalid)?;
    if t.world == 0 || t.instance == 0 || t.uuid == [0; 16] {
        return Err(Error::Invalid);
    }
    if t.world != world {
        return Err(Error::Stale);
    }
    Ok(t)
}

impl Game {
    pub(super) fn selection(&mut self) -> Selection {
        if self.world == 0 {
            return Err(Error::NoWorld);
        }
        let start = Instant::now();
        let result = inapi::controlled();
        let cost = &mut self.cost;
        cost.reads += 1;
        cost.read_ns += start.elapsed().as_nanos() as u64;
        result.and_then(|s| (s.world == self.world).then_some(s).ok_or(Error::Stale))
    }

    pub(super) fn register(
        &mut self,
        bytes: &[u8],
        subscribe: impl FnOnce(&str, Target) -> Result<HealthUpdate, Error>,
    ) -> Result<HealthUpdate, Error> {
        let world = self.world;
        self.listen(|owner| {
            let update = subscribe(owner, target(bytes, world)?)?;
            Ok((update, Source::Health(update.cursor), update.follows(None)))
        })
    }

    pub(super) fn begin_combat(
        &mut self,
        wake: &Wake,
        begin: impl FnOnce(&str) -> Result<ReactionSubscription, Error>,
    ) -> Option<Vec<u8>> {
        match self.arm_snapshot(wake, begin) {
            Ok(false) => None,
            Ok(true) => Some(self.update()),
            Err(error) => Some(self.reader_error(error)),
        }
    }

    fn arm_snapshot(
        &mut self,
        wake: &Wake,
        begin: impl FnOnce(&str) -> Result<ReactionSubscription, Error>,
    ) -> Result<bool, Error> {
        let id = self.listen(|owner| {
            let id = begin(owner)?;
            Ok((id, Source::AwaitSnapshot(id), id.valid()))
        })?;
        // The reader already owns its first publication. Arm atomically
        // with the check so a publication during enrollment cannot be lost.
        let reader = self.reader.as_ref().ok_or(Error::Stale)?;
        let signal = Signal::Inspector(wake.clone(), reader.ready.clone());
        let start = Instant::now();
        let result = inapi::reaction::arm_initial(&reader.owner, id, signal);
        self.cost.register_ns += start.elapsed().as_nanos() as u64;
        result
    }

    fn listen<T>(
        &mut self,
        subscribe: impl FnOnce(&str) -> Result<(T, Source, bool), Error>,
    ) -> Result<T, Error> {
        self.clear();
        self.position = None;
        let owner = self.reader_owner.clone();
        let start = Instant::now();
        let result = subscribe(&owner);
        let cost = &mut self.cost;
        cost.registrations += 1;
        cost.register_ns += start.elapsed().as_nanos() as u64;
        let (update, source, valid) = result?;
        let reader = Reader {
            source,
            owner,
            ready: Arc::default(),
        };
        let (world, position) = match source {
            Source::Health(c) | Source::Combat(c) => (c.world, Some(c.position)),
            Source::AwaitSnapshot(id) => (id.world, None),
        };
        if !valid || world != self.world {
            return Err(Error::Stale);
        }
        self.reader = Some(reader);
        self.event = if position.is_some() {
            "Snapshot"
        } else {
            "AwaitSnapshot"
        }
        .into();
        self.position = position.map(|p| p.to_string());
        Ok(update)
    }

    fn unsubscribe(&mut self, key: u32, bytes: &[u8]) -> Result<ReactionSubscription, Error> {
        let id = ReactionSubscription::decode(bytes).ok_or(Error::Invalid)?;
        let reader = self.reader.as_ref().ok_or(Error::Stale)?;
        let released = match (key, reader.source) {
            (sdk::INAPI_COMBAT_UNSUBSCRIBE, Source::Combat(c)) if id == c.subscription() => {
                inapi::reaction::tool_unsubscribe(&reader.owner, id)?
            }
            (sdk::INAPI_HEALTH_UNSUBSCRIBE, Source::Health(c)) if id == c.subscription() => {
                inapi::health::worker_unsubscribe(&reader.owner, id)?
            }
            _ => return Err(Error::Stale),
        };
        self.reader = None;
        Ok(released)
    }

    fn arm(&self, key: u32, bytes: &[u8], wake: &Wake) -> Result<bool, Error> {
        let cursor = ReactionCursor::decode(bytes).ok_or(Error::Invalid)?;
        let reader = self.reader.as_ref().ok_or(Error::Stale)?;
        if reader.source.next() != key || cursor.world != self.world {
            return Err(Error::Stale);
        }
        let signal = Signal::Inspector(wake.clone(), reader.ready.clone());
        match reader.source {
            Source::Health(c) if c == cursor => inapi::health_arm(&reader.owner, cursor, signal),
            Source::Combat(c) if c == cursor => inapi::reaction::arm(&reader.owner, cursor, signal),
            _ => Err(Error::Stale),
        }
    }

    fn advance(&mut self) -> Result<Vec<u8>, Error> {
        let reader = self.reader.as_mut().ok_or(Error::Stale)?;
        let (cursor, name, terminal, bytes) = match reader.source {
            Source::AwaitSnapshot(id) => {
                let update =
                    inapi::reaction::initial(&reader.owner, id, true)?.ok_or(Error::Unavailable)?;
                if !update.follows(None) || update.cursor.subscription() != id {
                    return Err(Error::Stale);
                }
                reader.source = Source::Combat(update.cursor);
                self.position = Some(update.cursor.position.to_string());
                self.event = "Snapshot".into();
                return Ok(encode_reaction_update(Ok(Some(update))));
            }
            Source::Health(previous) => {
                let update =
                    inapi::health::tool_next(&reader.owner, previous)?.ok_or(Error::Unavailable)?;
                if !update.follows(Some(previous)) {
                    return Err(Error::Stale);
                }
                reader.source = Source::Health(update.cursor);
                (
                    update.cursor,
                    update.event.name(),
                    update.event.current() == Ok(None),
                    encode_health_update(Ok(Some(update))),
                )
            }
            Source::Combat(previous) => {
                let update = inapi::reaction::tool_next(&reader.owner, previous)?
                    .ok_or(Error::Unavailable)?;
                if !update.follows(Some(previous)) {
                    return Err(Error::Stale);
                }
                reader.source = Source::Combat(update.cursor);
                // Ended closes one question. Later offers share this reader.
                (
                    update.cursor,
                    update.event.name(),
                    false,
                    encode_reaction_update(Ok(Some(update))),
                )
            }
        };
        self.cost.updates += 1;
        self.position = Some(cursor.position.to_string());
        self.event = name.into();
        if self.event == "Gap" {
            self.gaps = self.gaps.saturating_add(1);
        }
        if terminal {
            self.reader = None;
        }
        Ok(bytes)
    }

    fn update(&mut self) -> Vec<u8> {
        self.advance()
            .unwrap_or_else(|error| self.reader_error(error))
    }

    fn reader_error(&mut self, error: Error) -> Vec<u8> {
        self.reader = None;
        self.event = "ReaderError".into();
        vec![error as u8]
    }

    pub(super) fn notification(&mut self) -> Option<Resume> {
        if let Some(pending) = &mut self.action {
            let (published, row) = pending.take()?;
            self.cost.ready_ns += published.elapsed().as_nanos() as u64;
            self.action = None;
            self.delivery = Some(Instant::now());
            self.event = match row {
                Resume::Inapi(sdk::INAPI_UI, _) => "UiResult",
                Resume::Inapi(key, ref data) if inapi::input_operation(key) => {
                    self.input_sample(key, data);
                    "InputResult"
                }
                _ => "ActionResult",
            }
            .into();
            return Some(row);
        }
        let reader = self.reader.as_ref()?;
        if !reader.ready.swap(false, Acquire) {
            return None;
        }
        self.delivery = Some(Instant::now());
        Some(reply(reader.source.next(), self.update()))
    }

    pub(super) fn finish_delivery(&mut self) {
        if let Some(start) = self.delivery.take() {
            self.cost.wakes += 1;
            self.cost.delivery_ns += start.elapsed().as_nanos() as u64;
        }
    }

    pub(super) fn left(&mut self) -> Resume {
        self.retire();
        self.event = "WorldLeft".into();
        Resume::Event(json!({"event":"WorldLeft","world":self.world.to_string()}))
    }

    /// Session tasks may observe UI and use input only. The sources
    /// invalidate pending reads, readers and tickets on a world change.
    pub(super) fn session_request(
        &mut self,
        key: u32,
        bytes: &[u8],
        wake: &Wake,
    ) -> Result<Option<Resume>, String> {
        self.charge()?;
        let result = if inapi::input_operation(key) {
            self.input_request(key, bytes, wake)?
        } else if key == sdk::INAPI_UI {
            self.wait_ui(bytes, wake)
        } else {
            return Err("Operation requires a world task".into());
        };
        Ok(result.map(|data| reply(key, data)))
    }

    pub(super) fn request(
        &mut self,
        key: u32,
        bytes: &[u8],
        initial: Option<Selection>,
        current: &AtomicU64,
        wake: &Wake,
    ) -> Result<Option<Resume>, String> {
        // A guest may forge any opcode or cursor. Never fall through to
        // unchecked service calls or another generation's reader.
        if super::CLOSED.load(Acquire) {
            return Err("Game session closing".into());
        }
        if current.load(Acquire) != self.world {
            self.charge()?;
            return Ok(Some(self.left()));
        }
        if matches!(key, sdk::INAPI_HEALTH_NEXT | sdk::INAPI_COMBAT_NEXT) {
            // Check-and-arm is atomic with publication. Buffered data and
            // failures are immediate replies. Only a parked wait can renew.
            let armed = self.arm(key, bytes, wake);
            if armed == Ok(false) {
                return Ok(None);
            }
            self.charge()?;
            let row = match armed {
                Ok(_) => reply(key, self.update()),
                Err(error) => reply(key, vec![error as u8]),
            };
            return Ok(Some(if current.load(Acquire) == self.world {
                row
            } else {
                self.left()
            }));
        }
        if inapi::input_operation(key) || key == sdk::INAPI_UI {
            let result = self.session_request(key, bytes, wake)?;
            return Ok(if current.load(Acquire) == self.world {
                result
            } else {
                Some(self.left())
            });
        }
        self.charge()?;
        let data = match key {
            sdk::inapi::INAPI_OPEN_WAIT
            | sdk::inapi::INAPI_COMBAT_WAIT
            | sdk::inapi::INAPI_UI_WAIT => {
                let Some(data) = self.wait_action(key, bytes, wake) else {
                    return Ok(None);
                };
                data
            }
            sdk::INAPI_INSPECT => {
                let input = sdk::inapi::InspectRequest::decode(bytes)
                    .ok_or("Invalid inspection payload")?;
                if !input.valid() {
                    vec![Error::Invalid as u8]
                } else if input.world != self.world {
                    vec![Error::Stale as u8]
                } else {
                    self.invoke(key, bytes)?
                }
            }
            sdk::INAPI_SUMMARY
            | sdk::INAPI_VIEW
            | sdk::INAPI_WORLD_NEARBY
            | sdk::INAPI_COMBAT_REACTIONS
            | sdk::INAPI_COMBAT_KEY
            | sdk::INAPI_COMBAT_ANSWER
            | sdk::INAPI_COMBAT_STATUS
            | sdk::INAPI_COMBAT_CANCEL
            | sdk::INAPI_UI_KEY
            | sdk::INAPI_UI_ACTIVATE
            | sdk::INAPI_UI_STATUS
            | sdk::INAPI_UI_CANCEL
            | sdk::INAPI_OPEN_KEY
            | sdk::INAPI_CHARACTER_OPEN
            | sdk::INAPI_CHARACTER_OPEN_WITH
            | sdk::INAPI_OPEN_STATUS
            | sdk::INAPI_OPEN_CANCEL => self.invoke(key, bytes)?,
            sdk::INAPI_PARTY_CONTROLLED if bytes.is_empty() => {
                encode(initial.unwrap_or_else(|| self.selection()))
            }
            sdk::INAPI_HEALTH_SUBSCRIBE => {
                encode_health_update(self.register(bytes, inapi::health_subscribe).map(Some))
            }
            sdk::INAPI_COMBAT_SUBSCRIBE if bytes.is_empty() => {
                let Some(data) =
                    self.begin_combat(wake, |owner| inapi::reaction::begin(owner, true))
                else {
                    return Ok(None);
                };
                data
            }
            sdk::INAPI_COMBAT_UNSUBSCRIBE | sdk::INAPI_HEALTH_UNSUBSCRIBE => {
                encode(self.unsubscribe(key, bytes))
            }
            _ => {
                let query = inapi::Query::character(key)
                    .filter(|q| q.input == bytes.len())
                    .ok_or("Invalid script operation or payload")?;
                if let Err(error) = target(bytes, self.world) {
                    let mut data = vec![0; query.output];
                    data[0] = error as u8;
                    data
                } else {
                    let start = Instant::now();
                    let data =
                        (query.invoke)(&self.action_owner, bytes).ok_or("Invalid InAPI target")?;
                    let cost = &mut self.cost;
                    cost.reads += 1;
                    cost.read_ns += start.elapsed().as_nanos() as u64;
                    data
                }
            }
        };
        if current.load(Acquire) != self.world {
            return Ok(Some(self.left()));
        }
        Ok(Some(reply(key, data)))
    }
}
