//! Independent listener and server request. Only a selector or Host wake resumes a task.
use gatekit_sdk::{
    Client,
    inapi::{Error, StatusChangeWatch, StatusReply, StatusRequest, Target, format_uuid},
};
use std::{
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Instant,
};

const NAME: &str = "GK_TEMP_INSIGHT";
const LISTENER: usize = 0;
const COMMAND: usize = 1;
static CLOSE: AtomicBool = AtomicBool::new(false);
static OBSERVED: Mutex<Option<(Target, u64)>> = Mutex::new(None);

fn log(client: Client, message: impl std::fmt::Display) {
    static START: OnceLock<Instant> = OnceLock::new();
    let us = START.get_or_init(Instant::now).elapsed().as_micros();
    client.log(&format!("runtime-status us={us} {message}"));
}

async fn listen(client: Client, target: Target, mut watch: StatusChangeWatch) -> Result<(), Error> {
    loop {
        let next = {
            let mut next = std::pin::pin!(watch.next());
            poll_fn(|cx| {
                if CLOSE.swap(false, Ordering::AcqRel) {
                    Poll::Ready(None)
                } else {
                    next.as_mut().poll(cx).map(Some)
                }
            })
            .await
        };
        let Some(row) = next else {
            let start = Instant::now();
            watch.unsubscribe()?;
            log(
                client,
                format_args!(
                    "unsubscribed position={} close_us={}",
                    watch.cursor().position,
                    start.elapsed().as_micros()
                ),
            );
            return Ok(());
        };
        let row = row?;
        if row.cursor.world != target.world {
            return Err(Error::Stale);
        }
        log(
            client,
            format_args!(
                "passive position={} actor={} actor_instance={} applied={} name={} cause={} action_id={}",
                row.cursor.position,
                target.uuid(),
                target.instance,
                row.state.applied,
                row.state.name().ok_or(Error::Unavailable)?,
                format_uuid(row.state.cause),
                row.state.action_id,
            ),
        );
    }
}

fn candidate(target: Target, reply: &StatusReply) -> Result<Option<(Target, u64)>, Error> {
    let mut matches = reply
        .active()
        .ok_or(Error::Capacity)?
        .iter()
        .filter(|s| s.name() == Some(NAME));
    let Some(row) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(Error::Ambiguous);
    }
    if reply.bonus == 0 || row.cause != target.uuid {
        return Err(Error::Conflict);
    }
    // Only the provider can verify ownership when processing removal.
    Ok(Some((target, row.instance)))
}

fn plan(
    mut target: Target,
    op: u64,
    observed: Option<(Target, u64)>,
) -> Result<(Target, StatusRequest), Error> {
    let (action, bonus, instance) = match op {
        2 => (0, 0, 0),
        3 => (1, 2, 0),
        9 => (1, 3, 0),
        4 => (2, 0, 0),
        6 => {
            target.instance ^= 1 << 32;
            (2, 0, 0)
        }
        5 | 7 => {
            let (_, mut instance) = observed
                .filter(|(owner, _)| *owner == target)
                .ok_or(Error::Stale)?;
            if op == 7 {
                instance ^= 1 << 32;
            }
            (3, 0, instance)
        }
        _ => return Err(Error::Invalid),
    };
    Ok((target, StatusRequest::new(action, NAME, bonus, instance)?))
}

async fn command(client: Client, target: Target, op: u64) -> Result<(), Error> {
    let (requested, request) = {
        let mut previous = OBSERVED.try_lock().map_err(|_| Error::Busy)?;
        let plan = plan(target, op, *previous)?;
        if matches!(op, 2 | 4 | 5) {
            *previous = None;
        }
        plan
    };
    log(
        client,
        format_args!(
            "submit selector={op} actor={} actor_instance={} name={NAME} instance={} bonus={}",
            requested.uuid(),
            requested.instance,
            request.instance,
            request.intelligence
        ),
    );
    let start = Instant::now();
    let result = client.game().status_request(requested, request).await;
    let us = start.elapsed().as_micros();
    let reply = match result {
        Ok(reply) => reply,
        Err(error) => {
            log(
                client,
                format_args!("reply selector={op} reply_us={us} error={error:?}"),
            );
            return Err(error);
        }
    };
    log(
        client,
        format_args!(
            "reply selector={op} reply_us={us} INT={} bonus={} count={}",
            reply.intelligence, reply.bonus, reply.count
        ),
    );
    for status in reply.active().ok_or(Error::Capacity)? {
        log(
            client,
            format_args!(
                "status selector={op} name={} instance={} cause={}",
                status.name().ok_or(Error::Unavailable)?,
                status.instance,
                format_uuid(status.cause)
            ),
        );
    }
    if op == 2 {
        let found = candidate(target, &reply)?;
        *OBSERVED.try_lock().map_err(|_| Error::Busy)? = found;
    }
    Ok(())
}

type Task = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;
struct Runner {
    client: Client,
    world: u64,
    index: usize,
}
struct Work {
    runner: Arc<Runner>,
    task: Task,
}
static TASKS: [Mutex<Option<Work>>; 2] = [const { Mutex::new(None) }; 2];

impl Runner {
    fn resume(self: Arc<Self>) -> Result<(), Error> {
        // Host serializes delivery. Never poll or drop a future under a lock.
        let mut work = TASKS[self.index]
            .try_lock()
            .map_err(|_| Error::Busy)?
            .take_if(|w| Arc::ptr_eq(&w.runner, &self))
            .ok_or(Error::Stale)?;
        let waker = Waker::from(self.clone());
        match work.task.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Pending => {
                *TASKS[self.index].try_lock().map_err(|_| Error::Busy)? = Some(work);
                Ok(())
            }
            Poll::Ready(result) => result,
        }
    }
}

impl Wake for Runner {
    fn wake(self: Arc<Self>) {
        let (client, index) = (self.client, self.index);
        if let Err(error) = self.resume() {
            log(client, format_args!("task={index} finished {error:?}"));
        }
    }
}

pub(super) fn run(client: Client, world: u64, op: u64) -> Result<(), Error> {
    if world == 0 {
        return Err(Error::NoWorld);
    }
    if !(1..=9).contains(&op) {
        return Err(Error::Invalid);
    }
    let target = client.game().party().controlled()?.target();
    if target.world != world {
        return Err(Error::Stale);
    }
    let index = if matches!(op, 1 | 8) {
        LISTENER
    } else {
        COMMAND
    };
    log(
        client,
        format_args!(
            "run world={world} selector={op} actor={} actor_instance={}",
            target.uuid(),
            target.instance
        ),
    );
    let mut slot = TASKS[index].try_lock().map_err(|_| Error::Busy)?;
    if op == 8 {
        let reader = slot
            .as_ref()
            .filter(|w| w.runner.world == world)
            .ok_or(Error::Stale)?
            .runner
            .clone();
        drop(slot);
        CLOSE.store(true, Ordering::Release);
        return reader.resume();
    }
    if slot.is_some() {
        return Err(Error::Busy);
    }
    let task: Task = if op == 1 {
        CLOSE.store(false, Ordering::Release);
        let start = Instant::now();
        let watch = client.game().watch_status_change(target)?;
        log(
            client,
            format_args!(
                "subscribed cursor={:?} begin_us={}",
                watch.cursor(),
                start.elapsed().as_micros()
            ),
        );
        Box::pin(listen(client, target, watch))
    } else {
        Box::pin(command(client, target, op))
    };
    let runner = Arc::new(Runner {
        client,
        world,
        index,
    });
    *slot = Some(Work {
        runner: runner.clone(),
        task,
    });
    drop(slot);
    runner.resume()
}

pub(super) fn stop() {
    for task in &TASKS {
        let work = task.try_lock().ok().and_then(|mut slot| slot.take());
        drop(work);
    }
    if let Ok(mut prior) = OBSERVED.try_lock() {
        *prior = None;
    }
    CLOSE.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERO: Target = Target {
        world: 1,
        uuid: [9; 16],
        instance: (1 << 53) + 1,
    };

    #[test]
    fn the_conflict_and_stale_controls_change_only_the_intended_input() {
        let create = plan(HERO, 3, None).unwrap().1;
        assert_eq!(create, StatusRequest::new(1, NAME, 2, 0).unwrap());
        assert_eq!(
            plan(HERO, 9, None).unwrap().1,
            StatusRequest {
                intelligence: 3,
                ..create
            }
        );
        let (stale, apply) = plan(HERO, 6, None).unwrap();
        assert_eq!(plan(HERO, 4, None), Ok((HERO, apply)));
        assert_eq!(
            stale,
            Target {
                instance: HERO.instance ^ (1 << 32),
                ..HERO
            }
        );
        let saved = Some((HERO, u64::MAX));
        let remove = plan(HERO, 5, saved).unwrap().1;
        assert_eq!(remove.instance, u64::MAX);
        assert_eq!(
            plan(HERO, 7, saved),
            Ok((
                HERO,
                StatusRequest {
                    instance: remove.instance ^ (1 << 32),
                    ..remove
                }
            ))
        );
        assert_eq!(plan(stale, 5, saved), Err(Error::Stale));
        assert_eq!(plan(HERO, 5, None), Err(Error::Stale));
        assert_eq!(
            plan(Target { world: 2, ..HERO }, 5, saved),
            Err(Error::Stale)
        );
    }

    #[test]
    fn only_one_matching_instance_with_a_definition_and_self_cause_can_be_selected() {
        let mut reply = StatusReply::default();
        assert_eq!(candidate(HERO, &reply), Ok(None));
        reply.count = 1;
        reply.statuses[0].name[..NAME.len()].copy_from_slice(NAME.as_bytes());
        reply.statuses[0].instance = u64::MAX;
        assert_eq!(candidate(HERO, &reply), Err(Error::Conflict));
        reply.bonus = 2;
        assert_eq!(candidate(HERO, &reply), Err(Error::Conflict));
        reply.statuses[0].cause = HERO.uuid;
        assert_eq!(candidate(HERO, &reply), Ok(Some((HERO, u64::MAX))));
        reply.count = 2;
        reply.statuses[1] = reply.statuses[0];
        reply.statuses[1].instance -= 1;
        assert_eq!(candidate(HERO, &reply), Err(Error::Ambiguous));
    }
}
