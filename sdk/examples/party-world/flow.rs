//! Two independent readers. Only registration, a selector or a Host wake polls a task.
use gatekit_sdk::{
    Client,
    inapi::{Error, ReactionCursor, ZoneKey, format_uuid},
};
use std::{
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Instant,
};

const MOVEMENT_TUTORIAL: [u8; 16] = 0xb0b8d325_fcbd_4a46_aa1d_181e44d47766u128.to_be_bytes();
const INSIDE: [f32; 3] = [53.561577, 18.058441, -426.28915];
const OUTSIDE: [f32; 3] = [49.877068, 17.213867, -425.50018];

fn log(client: Client, message: impl std::fmt::Display) {
    static START: OnceLock<Instant> = OnceLock::new();
    let us = START.get_or_init(Instant::now).elapsed().as_micros();
    client.log(&format!("party-world us={us} {message}"));
}

fn source(cursor: ReactionCursor, request: u64) -> &'static str {
    match (cursor.position, request) {
        (1, 0) => "baseline",
        (_, 0) => "passive",
        _ => "reply",
    }
}

enum Input<T> {
    Update(T),
    Command(u64),
}

// Dropping next() on a command cancels just the pending wake, retaining the cursor.
async fn receive<T>(
    index: usize,
    next: impl Future<Output = Result<T, Error>>,
) -> Result<Input<T>, Error> {
    let mut next = std::pin::pin!(next);
    poll_fn(|cx| match COMMANDS[index].swap(0, Ordering::AcqRel) {
        0 => next
            .as_mut()
            .poll(cx)
            .map(|result| result.map(Input::Update)),
        op => Poll::Ready(Ok(Input::Command(op))),
    })
    .await
}

async fn party(client: Client, world: u64) -> Result<(), Error> {
    let game = client.game();
    let hero = game.party().controlled()?;
    if hero.world != world {
        return Err(Error::Stale);
    }
    let mut watch = game.watch_party(*hero)?;
    let mut initial = None;
    let mut request = 0u64;
    let mut last_selection = None;
    loop {
        match receive(0, watch.next()).await? {
            Input::Update(row) => {
                let state = row.state;
                let kind = source(row.cursor, state.request);
                initial.get_or_insert(state);
                let roster: Vec<_> = state
                    .roster()
                    .iter()
                    .map(|m| (m.uuid(), m.instance))
                    .collect();
                log(
                    client,
                    format_args!(
                        "party {kind} {:?} request={} player={} controlled={} instance={} roster={roster:?}",
                        row.cursor,
                        state.request,
                        state.player,
                        state.controlled.uuid(),
                        state.controlled.instance
                    ),
                );
                let current = game.party().controlled().map(|member| {
                    (
                        member.player,
                        member.uuid(),
                        member.instance,
                        member.target() == state.controlled && member.player == state.player,
                    )
                });
                log(client, format_args!("party client={current:?}"));
            }
            Input::Command(7) => {
                watch.unsubscribe()?;
                log(
                    client,
                    format_args!("party stopped next={:?}", watch.try_next()),
                );
                return Ok(());
            }
            Input::Command(op) => {
                let start = Instant::now();
                let number = request.checked_add(1).ok_or(Error::Capacity)?;
                let sent = match op {
                    2 => watch.sample(number),
                    3..=6 | 8 => {
                        // Resolve the original identity in the latest roster, even if it moved.
                        let target = if op == 8 {
                            Some(hero.target())
                        } else {
                            initial
                                .as_ref()
                                .and_then(|s| s.roster().get((op - 3) as usize))
                                .copied()
                        };
                        target.ok_or(Error::Invalid).and_then(|target| {
                            let result = watch.select(number, target);
                            if result.is_ok() {
                                last_selection = Some((number, target));
                            }
                            result
                        })
                    }
                    9 => last_selection
                        .ok_or(Error::Invalid)
                        .and_then(|(n, target)| watch.select(n, target)),
                    _ => Err(Error::Invalid),
                };
                if op != 9 {
                    request = number;
                }
                log(
                    client,
                    format_args!(
                        "party selector={op} request={request} cursor={:?} submit_us={} sent={sent:?}",
                        watch.cursor(),
                        start.elapsed().as_micros()
                    ),
                );
            }
        }
    }
}

async fn zone(client: Client, world: u64, [x, y, z]: [f32; 3]) -> Result<(), Error> {
    let game = client.game();
    let hero = game.party().controlled()?;
    if hero.world != world {
        return Err(Error::Stale);
    }
    let key = ZoneKey {
        actor: *hero,
        trigger: MOVEMENT_TUTORIAL,
        x,
        y,
        z,
    };
    let mut watch = game.watch_zone(key)?;
    log(
        client,
        format_args!(
            "zone start actor={} instance={} trigger={} destination={:?}",
            hero.uuid(),
            hero.instance,
            format_uuid(key.trigger),
            [x, y, z]
        ),
    );
    let mut request = 0u64;
    let mut last_walk = None;
    loop {
        match receive(1, watch.next()).await? {
            Input::Update(row) => {
                let state = row.state;
                let kind = source(row.cursor, state.request);
                log(
                    client,
                    format_args!(
                        "zone {kind} {:?} request={} actor={} instance={} trigger={} inside={} xyz={:?}",
                        row.cursor,
                        state.request,
                        state.actor.uuid(),
                        state.actor.instance,
                        format_uuid(state.trigger),
                        state.inside,
                        [state.x, state.y, state.z]
                    ),
                );
                log(
                    client,
                    format_args!(
                        "zone client={:?} controlled={:?}",
                        hero.position(),
                        game.party()
                            .controlled()
                            .map(|member| hero.same_instance(&member)
                                && member.player == hero.player)
                    ),
                );
            }
            Input::Command(14) => {
                watch.unsubscribe()?;
                log(
                    client,
                    format_args!("zone stopped next={:?}", watch.try_next()),
                );
                return Ok(());
            }
            Input::Command(op) => {
                let start = Instant::now();
                if op != 16 {
                    request = request.checked_add(1).ok_or(Error::Capacity)?;
                }
                let sent = match op {
                    12 => watch.sample(request),
                    13 => {
                        let result = watch.walk(request);
                        if result.is_ok() {
                            last_walk = Some(request);
                        }
                        result
                    }
                    16 => last_walk.ok_or(Error::Invalid).and_then(|n| watch.walk(n)),
                    _ => Err(Error::Invalid),
                };
                log(
                    client,
                    format_args!(
                        "zone selector={op} request={request} cursor={:?} submit_us={} sent={sent:?}",
                        watch.cursor(),
                        start.elapsed().as_micros()
                    ),
                );
            }
        }
    }
}

type Task = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;
static TASKS: [Mutex<Option<Task>>; 2] = [const { Mutex::new(None) }; 2];
static COMMANDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

struct Reader {
    client: Client,
    index: usize,
}

impl Reader {
    fn resume(self: Arc<Self>) -> Result<(), Error> {
        // Host serializes these callbacks. No lock spans a poll or a destructor.
        let mut task = TASKS[self.index]
            .try_lock()
            .map_err(|_| Error::Busy)?
            .take()
            .ok_or(Error::Stale)?;
        let waker = Waker::from(self.clone());
        match task.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Pending => *TASKS[self.index].try_lock().map_err(|_| Error::Busy)? = Some(task),
            Poll::Ready(result) => log(
                self.client,
                format_args!("reader={} finished {result:?}", self.index),
            ),
        }
        Ok(())
    }
}

impl Wake for Reader {
    fn wake(self: Arc<Self>) {
        let client = self.client;
        if let Err(error) = self.resume() {
            log(client, format_args!("wake failed {error:?}"));
        }
    }
}

pub(super) fn run(client: Client, world: u64, op: u64) -> Result<(), Error> {
    if world == 0 {
        return Err(Error::NoWorld);
    }
    let index = match op {
        1..=9 => 0,
        11..=16 => 1,
        _ => return Err(Error::Invalid),
    };
    log(client, format_args!("run world={world} selector={op}"));
    let mut slot = TASKS[index].try_lock().map_err(|_| Error::Busy)?;
    if matches!(op, 1 | 11 | 15) {
        if slot.is_some() {
            return Err(Error::Busy);
        }
        *slot = Some(match op {
            1 => Box::pin(party(client, world)),
            11 => Box::pin(zone(client, world, INSIDE)),
            _ => Box::pin(zone(client, world, OUTSIDE)),
        });
    } else {
        if slot.is_none() {
            return Err(Error::Stale);
        }
        COMMANDS[index].store(op, Ordering::Release);
    }
    drop(slot);
    let result = Arc::new(Reader { client, index }).resume();
    COMMANDS[index].store(0, Ordering::Release);
    result
}

pub(super) fn stop() {
    for task in &TASKS {
        let previous = task.try_lock().ok().and_then(|mut slot| slot.take());
        drop(previous);
    }
}
