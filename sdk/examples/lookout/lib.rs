//! Two independent listeners. Each follows the character controlled at
//! startup, even if the player later takes control of another character.
#[path = "../reputation/contracts.rs"]
pub mod contracts;

use contracts::{SCORE, WRITTEN, score, written};
use gatekit_sdk::{
    extension,
    extensions::{
        Contract,
        consumer::{Listener, cancel},
        provider::{Context, Provider},
    },
    inapi::{Error, ReactionCursor},
    service,
};
use std::cell::RefCell;

service! {
    pub mod follow {
        operation: "gatekit/lookout/follow",
        generation: 1, side: "client", phase: "action",
        description: "Follow the controlled character's writes (1) or crossings of 20 points (2). Stop writes (3) or crossings (4). Starting again resets that reader.",
        request Request { mode: u8 },
        response Reader { id: u64, source: u64, position: u64, uuid: [u8; 16], instance: u64 }
    }
}

service! {
    pub mod status {
        operation: "gatekit/lookout/status",
        generation: 1, side: "client", phase: "query",
        description: "Read the Lantern Guild listeners (faction 1). Zero task IDs mean stopped. Error 4 means stale source, 5 means lost history. Restart to get a new baseline.",
        request Request { faction: u8 },
        response Report {
            build: u8, world: u64, event: u64, watch: u64, event_error: u8, watch_error: u8,
            facts: u64, position: u64, call: u64, key: u64, ticket: u64, before: i32, value: i32,
            revision: u64, observed: i32, observed_revision: u64,
            initial: i32, initial_revision: u64, entries: u64, exits: u64,
            crossing: i32, crossing_revision: u64, crossing_call: u64
        }
    }
}

const FOLLOW: Contract<follow::Request, follow::Reader> = extension!(follow, Fair, r#"{"mode":1}"#);
#[cfg(not(feature = "bad-schema"))]
const STATUS: Contract<status::Request, status::Report> =
    extension!(status, Fair, r#"{"faction":1}"#);
// A deliberately incompatible candidate for a live replacement test.
#[cfg(feature = "bad-schema")]
const STATUS: Contract<status::Request, status::Report> =
    extension!(status, Cheat, r#"{"faction":1}"#);

#[derive(Default)]
struct Writes {
    reader: Option<follow::Reader>,
    error: u8,
    count: u64,
    position: u64,
    call: u64,
    last: Option<written::Fact>,
    observed: Option<score::Score>,
}

#[derive(Default)]
struct Crossings {
    reader: Option<follow::Reader>,
    error: u8,
    initial: Option<score::Score>,
    entries: u64,
    exits: u64,
    last: Option<score::Score>,
    call: u64,
}

// Borrow these only between awaits. Provider initializes them for each world.
thread_local! {
    static WRITES: RefCell<Writes> = RefCell::default();
    static CROSSINGS: RefCell<Crossings> = RefCell::default();
}

fn status(_: &(), ctx: Context, request: status::Request) -> Result<status::Report, Error> {
    if request.faction != 1 {
        return Err(Error::Invalid);
    }
    WRITES.with_borrow(|w| {
        CROSSINGS.with_borrow(|c| {
            Ok(status::Report {
                build: if cfg!(feature = "replacement") { 2 } else { 1 },
                world: ctx.call.world,
                event: w.reader.map_or(0, |r| r.id),
                watch: c.reader.map_or(0, |r| r.id),
                event_error: w.error,
                watch_error: c.error,
                facts: w.count,
                position: w.position,
                call: w.call,
                key: w.last.map_or(0, |v| v.key),
                ticket: w.last.map_or(0, |v| v.ticket),
                before: w.last.map_or(0, |v| v.before),
                value: w.last.map_or(0, |v| v.value),
                revision: w.last.map_or(0, |v| v.revision),
                observed: w.observed.map_or(0, |q| q.value),
                observed_revision: w.observed.map_or(0, |q| q.revision),
                initial: c.initial.map_or(0, |q| q.value),
                initial_revision: c.initial.map_or(0, |q| q.revision),
                entries: c.entries,
                exits: c.exits,
                crossing: c.last.map_or(0, |q| q.value),
                crossing_revision: c.last.map_or(0, |q| q.revision),
                crossing_call: c.call,
            })
        })
    })
}

fn reader(id: u64, key: written::Target, cursor: ReactionCursor) -> follow::Reader {
    follow::Reader {
        id,
        source: cursor.session,
        position: cursor.position,
        uuid: key.uuid,
        instance: key.instance,
    }
}

type Reply = Result<follow::Reader, Error>;

async fn writes(id: u64, key: written::Target, ready: Listener<follow::Reader>) -> Reply {
    let scores = SCORE.acquire().await?;
    let mut events = WRITTEN.listen(key).await?;
    let task = reader(id, key, events.cursor());
    ready.started(task)?;
    WRITES.replace(Writes {
        reader: Some(task),
        ..Writes::default()
    });
    loop {
        let fact = events.next().await?;
        #[cfg(target_arch = "wasm32")]
        if cfg!(feature = "trap") {
            core::arch::wasm32::unreachable();
        }
        let value = fact.value;
        if value.world != fact.cursor.world
            || value.uuid != key.uuid
            || value.instance != key.instance
        {
            return Err(Error::Invalid);
        }
        WRITES.with_borrow_mut(|log| {
            log.count += 1;
            log.call = fact.call_id;
            log.position = fact.cursor.position;
            log.last = Some(value);
            log.observed = None;
        });
        // Another write may already be committed when this continuation runs.
        let current = scores
            .send(score::Target {
                uuid: key.uuid,
                instance: key.instance,
            })
            .await?;
        if current.revision < value.revision
            || (current.revision == value.revision && current.value != value.value)
        {
            return Err(Error::Changed);
        }
        WRITES.with_borrow_mut(|log| log.observed = Some(current));
    }
}

async fn crossings(id: u64, key: written::Target, ready: Listener<follow::Reader>) -> Reply {
    let mut watch = WRITTEN.observe(key, |q| q.value >= 20).await?;
    let task = reader(id, key, watch.cursor());
    ready.started(task)?;
    CROSSINGS.replace(Crossings {
        reader: Some(task),
        initial: Some(watch.initial()),
        ..Crossings::default()
    });
    loop {
        let change = watch.next().await?;
        CROSSINGS.with_borrow_mut(|log| {
            if change.entered {
                log.entries += 1;
            } else {
                log.exits += 1;
            }
            log.call = change.fact.call_id;
            log.last = Some(change.value);
        });
    }
}

async fn follow(ctx: Context, input: follow::Request, ready: Listener<follow::Reader>) -> Reply {
    let writes_mode = matches!(input.mode, 1 | 3);
    let current = if writes_mode {
        WRITES.with_borrow(|log| log.reader)
    } else {
        CROSSINGS.with_borrow(|log| log.reader)
    };
    match input.mode {
        3 | 4 => {
            let task = current.ok_or(Error::Unavailable)?;
            cancel(task.id).await?;
            if writes_mode {
                WRITES.with_borrow_mut(|log| log.reader = None);
            } else {
                CROSSINGS.with_borrow_mut(|log| log.reader = None);
            }
            return Ok(task);
        }
        1 | 2 if current.is_some() => return Err(Error::Conflict),
        1 | 2 => (),
        _ => return Err(Error::Invalid),
    }
    let target = ctx.controlled.ok_or(Error::Unavailable)?;
    let key = written::Target {
        uuid: target.uuid,
        instance: target.instance,
    };
    if writes_mode {
        writes(ctx.call.id, key, ready).await.inspect_err(|error| {
            WRITES.with_borrow_mut(|log| {
                log.reader = None;
                log.error = *error as u8;
            });
        })
    } else {
        crossings(ctx.call.id, key, ready)
            .await
            .inspect_err(|error| {
                CROSSINGS.with_borrow_mut(|log| {
                    log.reader = None;
                    log.error = *error as u8;
                });
            })
    }
}

fn publications() -> Provider<()> {
    let mut provider = Provider::new(|_| {
        WRITES.replace(Writes::default());
        CROSSINGS.replace(Crossings::default());
    });
    provider.listener(FOLLOW, follow);
    provider.query(STATUS, status);
    provider
}

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn gatekit_provider(length: i32) -> i32 {
    gatekit_sdk::wasm_provider!(length, (), publications, [follow, status], [score, written])
}

#[cfg(test)]
mod tests;
