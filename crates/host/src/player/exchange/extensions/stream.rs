//! Event histories live in the existing export slots. Only the owner thread
//! may open a stream, run a Query or append a fact. Workers consume
//! shared entries without reacquiring a journal or registry lock.
//! Neither path calls user code while borrowing the journal.
use super::*;
pub(super) mod summary;
use crate::player::inapi::events::Signal;
use crossbeam_queue::ArrayQueue;
use gatekit_session::inspector::Wake;
use sdk::inapi::ReactionCursor;
use std::{
    collections::VecDeque,
    sync::{
        Weak,
        atomic::{AtomicBool, AtomicU8},
    },
};
pub(super) use summary::validate_section;
pub(in crate::player) use summary::{section_page, summary_sections};

const HISTORY: usize = 64;
pub(super) const OPEN: u64 = u64::MAX;
#[cfg(test)]
mod tests;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ExtensionSample {
    pub cursor: u64,
    pub call_id: u64,
    pub fact: Vec<u8>,
    pub state: Vec<u8>,
}

impl ExtensionSample {
    pub(super) fn encode(self) -> Vec<u8> {
        let mut reply = self.cursor.to_le_bytes().to_vec();
        reply.extend(self.call_id.to_le_bytes());
        reply.extend(self.fact);
        reply.extend(self.state);
        reply
    }
}

struct Entry {
    key: Box<[u8]>,
    call: u64,
    fact: Box<[u8]>,
    state: Box<[u8]>,
}

impl Entry {
    fn sample(&self, cursor: u64, watch: bool) -> ExtensionSample {
        ExtensionSample {
            cursor,
            call_id: self.call,
            fact: self.fact.to_vec(),
            state: if watch {
                self.state.to_vec()
            } else {
                Vec::new()
            },
        }
    }
}

// The inspector runs concurrently with native calls. An armed client must
// never take the registry or source lock on every wake: that would cause
// unrelated Busy failures on the producer thread. Queue only shared entries,
// bound the backlog and release the connection by dropping the last reader.
pub(crate) struct ExtensionFeed {
    key: Box<[u8]>,
    queue: ArrayQueue<(u64, Arc<Entry>)>,
    terminal: AtomicU8,
    ready: Arc<AtomicBool>,
    wake: Wake,
}

impl ExtensionFeed {
    fn notify(&self) {
        if !self.ready.swap(true, Ordering::AcqRel) {
            self.wake.notify();
        }
    }
    fn send(&self, cursor: u64, entry: &Arc<Entry>) -> bool {
        if entry.key != self.key {
            return true;
        }
        if self.queue.push((cursor, entry.clone())).is_err() {
            self.terminal.store(Error::Changed as u8, Ordering::Release);
            self.notify();
            return false;
        }
        self.notify();
        true
    }
    pub(crate) fn rearm(&self) {
        if self.terminal.load(Ordering::Acquire) != 0 || !self.queue.is_empty() {
            self.notify();
        }
    }
    pub(crate) fn read(
        &self,
        after: u64,
        watch: bool,
    ) -> std::result::Result<ExtensionSample, String> {
        let status = self.terminal.load(Ordering::Acquire);
        if let Some(error) = Error::from_status(status) {
            return Err(diagnostic(error));
        }
        // Two concurrent notifications may coalesce before the worker
        // consumes the first entry. An empty wake has no factual meaning.
        Ok(self.queue.pop().map_or_else(
            || ExtensionSample {
                cursor: after,
                ..Default::default()
            },
            |(position, entry)| entry.sample(position, watch),
        ))
    }
}

#[derive(Default)]
pub(super) struct Journal {
    world: u64,
    tail: u64,
    published: Option<std::time::Instant>,
    entries: VecDeque<Arc<Entry>>,
    waits: Vec<Wait>,
    feeds: Vec<Weak<ExtensionFeed>>,
}

struct Wait {
    signal: Signal,
    filter: Option<(u64, Arc<[u8]>)>,
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.wake(None);
        for feed in self.feeds.iter().filter_map(Weak::upgrade) {
            feed.terminal.store(Error::Stale as u8, Ordering::Release);
            feed.notify();
        }
    }
}

impl Journal {
    #[cfg(test)]
    pub(super) fn exhaust(&mut self) {
        self.tail = OPEN - 1;
    }

    pub(super) fn connect(
        &mut self,
        after: u64,
        key: &[u8],
        ready: Arc<AtomicBool>,
        wake: Wake,
    ) -> Result<Arc<ExtensionFeed>> {
        let first = self.first(after)?;
        self.feeds.retain(|r| r.strong_count() != 0);
        // Two streams each for Console and the developer, plus bounded
        // process tasks. A replacement prepares with its own reader.
        if self.feeds.len() >= 4 + crate::player::developer::TASK_READERS {
            return Err(Error::Capacity);
        }
        let feed = Arc::new(ExtensionFeed {
            key: key.into(),
            queue: ArrayQueue::new(HISTORY),
            terminal: AtomicU8::new(0),
            ready,
            wake,
        });
        for (offset, entry) in self.entries.iter().skip(first).enumerate() {
            feed.send(after + offset as u64 + 1, entry);
        }
        self.feeds.push(Arc::downgrade(&feed));
        Ok(feed)
    }

    fn wake(&mut self, key: Option<&[u8]>) {
        for wait in self.waits.extract_if(.., |w| {
            let (Some(key), Some((after, filter))) = (key, &w.filter) else {
                return true;
            };
            // A gap in the shared history also ends a keyed wait.
            filter.as_ref() == key || self.tail - after > HISTORY as u64
        }) {
            wait.signal.notify();
        }
    }

    fn append(&mut self, entry: Entry) -> Result<()> {
        if self.tail == OPEN - 1 {
            return Err(Error::Capacity);
        }
        if self.entries.len() == HISTORY {
            self.entries.pop_front();
        }
        let entry = Arc::new(entry);
        self.tail += 1;
        self.entries.push_back(entry.clone());
        self.feeds
            .retain(|r| r.upgrade().is_some_and(|feed| feed.send(self.tail, &entry)));
        self.wake(Some(&entry.key));
        Ok(())
    }

    fn first(&self, after: u64) -> Result<usize> {
        let unread = self.tail.checked_sub(after).ok_or(Error::Invalid)?;
        if unread > self.entries.len() as u64 {
            return Err(Error::Changed);
        }
        Ok(self.entries.len() - unread as usize)
    }

    fn next(&self, key: &[u8], watch: bool, after: u64) -> Result<ExtensionSample> {
        if after != OPEN {
            let first = self.first(after)?;
            for (offset, entry) in self.entries.iter().skip(first).enumerate() {
                if entry.key.as_ref() == key {
                    return Ok(entry.sample(after + offset as u64 + 1, watch));
                }
            }
        }
        Ok(ExtensionSample {
            cursor: self.tail,
            ..Default::default()
        })
    }

    pub(super) fn arm(&mut self, after: u64, signal: Signal) -> Result<bool> {
        self.arm_filtered(after, signal, None)
    }

    pub(super) fn arm_filtered(
        &mut self,
        after: u64,
        signal: Signal,
        key: Option<Arc<[u8]>>,
    ) -> Result<bool> {
        if after > self.tail {
            return Err(Error::Invalid);
        }
        if after != self.tail
            && key.as_ref().is_none_or(|filter| match self.first(after) {
                Ok(start) => self
                    .entries
                    .iter()
                    .skip(start)
                    .any(|e| e.key.as_ref() == filter.as_ref()),
                Err(_) => true,
            })
        {
            return Ok(true);
        }
        // Native cancellation drops the last strong reference in Delivery.
        self.waits.retain(|w| match &w.signal {
            Signal::Inspector(_, flag) => Arc::strong_count(flag) > 1,
            Signal::Native(wait) => wait.strong_count() != 0,
        });
        if self.waits.len() >= 512 {
            return Err(Error::Capacity);
        }
        self.waits.push(Wait {
            signal,
            filter: key.map(|key| (after, key)),
        });
        Ok(false)
    }
}

impl Registration {
    pub(super) fn access<T>(
        &self,
        session: &Session,
        world: u64,
        f: impl FnOnce(&mut Journal) -> Result<T>,
    ) -> Result<T> {
        let mut log = self
            .journal
            .as_ref()
            .ok_or(Error::Invalid)?
            .try_lock()
            .map_err(|_| Error::Busy)?;
        if world == 0
            || session.extension_world() != world
            || world < log.world
            || self.guest.as_ref().is_some_and(|p| !p.available())
        {
            return Err(Error::Stale);
        }
        if log.world != world {
            *log = Journal::default();
            log.world = world;
        }
        f(&mut log)
    }
}

pub(in crate::player) fn retire_world(session: &Session, world: u64) -> bool {
    let mut complete = session.scripts.retire_world(world);
    for ctx in session.extension_endpoints() {
        let Ok(registry) = ctx.registered.try_read() else {
            complete = false;
            continue;
        };
        for journal in registry
            .provided
            .values()
            .filter_map(Slot::extension)
            .filter_map(|r| r.journal.as_ref())
        {
            if let Ok(mut log) = journal.try_lock() {
                if log.world <= world {
                    *log = Journal::default();
                }
            } else {
                complete = false;
            }
        }
    }
    complete
}

// Keep the whole publication admitted until a read or arm has released
// the journal. Otherwise a worker could close it between lookup and arm.
pub(super) struct Source {
    _owner: Endpoint,
    registration: Arc<Registration>,
}

impl std::ops::Deref for Source {
    type Target = Registration;

    fn deref(&self) -> &Registration {
        &self.registration
    }
}

pub(super) fn source(session: &Session, schema: &Schema, token: u64) -> Result<Source> {
    if schema.phase != "event" {
        return Err(Error::Invalid);
    }
    let (owner, source) = lookup(session, schema).map_err(|e| match e {
        Error::Unavailable => Error::Stale,
        other => other,
    })?;
    if source.token != token {
        return Err(Error::Stale);
    }
    Ok(Source {
        _owner: owner,
        registration: source,
    })
}

pub(super) fn emit(
    invocation: &Invocation,
    schema: &Schema,
    token: u64,
    bytes: &[u8],
) -> Result<Vec<u8>> {
    if invocation.emitted.get() {
        return Err(Error::Conflict);
    }
    let session = invocation.session;
    if schema.phase != "event" {
        return Err(Error::Invalid);
    }
    let registration = invocation.provider.lookup(schema)?;
    if registration.token != token {
        return Err(Error::Stale);
    }
    let (key, payload) = bytes
        .split_at_checked(schema.request_size())
        .ok_or(Error::Invalid)?;
    let (fact, state) = payload
        .split_at_checked(schema.response_size())
        .ok_or(Error::Invalid)?;
    if state.len() != schema.query.as_deref().map_or(0, Schema::response_size) {
        return Err(Error::Invalid);
    }
    let section = schema.is_summary();
    if section {
        summary::validate_key(invocation.call.world, key)?;
    }
    let entry = Entry {
        key: key.into(),
        call: invocation.call.id,
        fact: fact.into(),
        state: state.into(),
    };
    // Success is the provider's commit point. No delivery acknowledgement
    // can roll this back. Failed publication permits no state change.
    registration.access(session, invocation.call.world, |log| {
        log.append(entry)?;
        if section {
            log.published = Some(std::time::Instant::now());
        }
        Ok(())
    })?;
    invocation.emitted.set(true);
    Ok(Vec::new())
}

pub(super) fn read(
    session: &'static Session,
    caller: &str,
    origin: Option<&'static Context>,
    event: &Extension,
    key: &[u8],
    watch: bool,
    after: u64,
) -> Result<ExtensionSample> {
    if key.len() != event.schema.request_size() || (watch && event.schema.query.is_none()) {
        return Err(Error::Invalid);
    }
    let registration = source(session, &event.schema, event.token)?;
    let get = || registration.access(session, event.world, |log| log.next(key, watch, after));
    let mut sample = get()?;
    if watch && after == OPEN {
        let schema = event.schema.query.as_deref().ok_or(Error::Invalid)?;
        let (_, query) = lookup(session, schema)?;
        let reference = Extension {
            script: event.script,
            schema: schema.clone(),
            world: event.world,
            token: query.token,
        };
        sample.state = invoke(session, caller, origin, &reference, key)?;
        // The same owner serializes calls and writes. Never accept a torn
        // snapshot if an implementation changes that admission policy.
        source(session, &event.schema, event.token)?;
        if get()?.cursor != sample.cursor {
            return Err(Error::Changed);
        }
    }
    Ok(sample)
}

pub(super) fn read_native(
    session: &'static Session,
    ctx: &Context,
    schema: Schema,
    token: u64,
    bytes: &[u8],
    capacity: usize,
) -> Result<Vec<u8>> {
    let (header, key) = bytes.split_at_checked(17).ok_or(Error::Invalid)?;
    let world = u64::from_le_bytes(header[..8].try_into().unwrap());
    let after = u64::from_le_bytes(header[8..16].try_into().unwrap());
    let watch = match header[16] {
        0 => false,
        1 => true,
        _ => return Err(Error::Invalid),
    };
    let state_size = if watch {
        schema
            .query
            .as_deref()
            .ok_or(Error::Invalid)?
            .response_size()
    } else {
        0
    };
    if capacity < 16 + schema.response_size() + state_size {
        return Err(Error::Capacity);
    }
    let origin = session
        .extension_endpoints()
        .iter()
        .copied()
        .find(|c| std::ptr::eq(*c, ctx))
        .ok_or(Error::Stale)?;
    let event = Extension {
        script: None,
        world,
        token,
        schema,
    };
    let sample = read(session, &ctx.id, Some(origin), &event, key, watch, after)?;
    Ok(sample.encode())
}

pub(in crate::player) fn arm_native(
    _: &str,
    cursor: ReactionCursor,
    signal: Signal,
) -> Result<bool> {
    if cursor.session != cursor.id {
        return Err(Error::Invalid);
    }
    let session = LIVE.get().ok_or(Error::Unavailable)?;
    for endpoint in endpoints(session, cursor.world)? {
        if let Some(registration) = endpoint.inspect(|state, generation| {
            Ok(state
                .provided
                .values()
                .filter_map(Slot::extension)
                .find(|r| r.token == cursor.id && r.current(generation))
                .cloned())
        })? {
            return registration.access(session, cursor.world, |log| {
                log.arm(cursor.position, signal)
            });
        }
    }
    Err(Error::Stale)
}

fn diagnostic(error: Error) -> String {
    match error {
        Error::Changed => "gap".into(),
        Error::Stale => "stale".into(),
        other => other.to_string(),
    }
}

pub(crate) fn stream_extension(
    caller: &str,
    event: &Extension,
    key: &[u8],
    watch: bool,
    ready: Arc<AtomicBool>,
    wake: Wake,
) -> std::result::Result<(ExtensionSample, Arc<ExtensionFeed>), String> {
    if !matches!(caller, "console" | "developer") {
        return Err(diagnostic(Error::Invalid));
    }
    let session = LIVE.get().ok_or_else(|| diagnostic(Error::Unavailable))?;
    let open = || {
        let sample = read(session, caller, None, event, key, watch, OPEN)?;
        let registration = source(session, &event.schema, event.token)?;
        let feed = registration.access(session, event.world, |log| {
            log.connect(sample.cursor, key, ready, wake)
        })?;
        Ok((sample, feed))
    };
    session
        .extension_call(|| Ok(open()))
        .map_err(|e| e.to_string())?
        .map_err(diagnostic)
}
