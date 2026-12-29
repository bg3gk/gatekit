//! Reserve one server operation. Only arming its native wake submits work.
//! Cancellation invalidates the captured job even after it leaves the queue.
use super::*;
use crate::player::inapi::{character, reaction, routing, server_handles, story};
use crossbeam_queue::ArrayQueue;
use gatekit_sdk::inapi::{StatusReply, StatusRequest, Target};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicU64, Ordering::*},
};

static REQUESTS: Mutex<Requests> = Mutex::new(Requests {
    active: None,
    retired: Vec::new(),
});
static QUEUE: OnceLock<ArrayQueue<Arc<Job>>> = OnceLock::new();
static CANCELLED: OnceLock<ArrayQueue<(Box<str>, ReactionSubscription)>> = OnceLock::new();
static SERIAL: AtomicU64 = AtomicU64::new(0);
static EPOCH: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);

// A wake can schedule a later poll. Reserve space at admission, never evict
// another future's result or keep its command and signal after retirement.
struct Requests {
    active: Option<Slot>,
    retired: Vec<Receipt>,
}

struct Receipt {
    package: &'static Context,
    revision: u64,
    ticket: ReactionSubscription,
    result: Result<Box<StatusReply>, Error>,
}

impl Requests {
    fn cancel(
        &mut self,
        owner: &str,
        ticket: ReactionSubscription,
    ) -> Result<ReactionSubscription, Error> {
        if let Some(index) = self
            .retired
            .iter()
            .position(|r| r.ticket == ticket && r.package.id == owner)
        {
            self.retired.swap_remove(index);
        } else {
            self.active
                .as_ref()
                .ok_or(Error::Stale)?
                .job
                .check(owner, ticket)?;
            self.active = None;
        }
        Ok(ticket)
    }

    fn expire(&mut self) {
        let Some(slot) = self.active.take() else {
            return;
        };
        let job = &slot.job;
        job.cancelled.store(true, SeqCst);
        if slot.armed && job.owned() {
            let result = job
                .result
                .get()
                .copied()
                .unwrap_or_else(|| Err(job.expired()));
            if result != Err(Error::Stale) {
                self.retired.push(Receipt {
                    package: job.package,
                    revision: job.revision,
                    ticket: job.ticket,
                    result: result.map(Box::new),
                });
            }
        }
        // Dropping the slot drains the queue and signals the original waiter.
    }

    fn collect(&mut self) {
        if let Some(cancelled) = CANCELLED.get() {
            for (owner, ticket) in std::iter::from_fn(|| cancelled.pop()).take(super::READERS) {
                let _ = self.cancel(&owner, ticket);
            }
        }
        if self.active.as_ref().is_some_and(|s| !s.job.current()) {
            self.expire();
        }
        self.retired
            .retain(|r| r.package.active.load(Acquire) && r.package.generation() == r.revision);
    }

    fn admit(&mut self) -> Result<(), Error> {
        self.collect();
        if self.active.is_some() {
            Err(Error::Busy)
        } else if self.retired.len() >= super::READERS {
            Err(Error::Capacity)
        } else {
            Ok(())
        }
    }
}

struct Slot {
    job: Arc<Job>,
    armed: bool,
    wait: Option<Signal>,
}

impl Slot {
    fn submit(&mut self, signal: Signal) -> Result<bool, Error> {
        if self.armed {
            return Err(Error::Conflict);
        }
        self.wait = Some(signal);
        if QUEUE
            .get_or_init(|| ArrayQueue::new(1))
            .push(self.job.clone())
            .is_err()
        {
            self.wait = None;
            return Err(Error::Busy);
        }
        self.armed = true;
        Ok(false)
    }
}

struct Job {
    ticket: ReactionSubscription,
    target: Target,
    operation: StatusRequest,
    package: &'static Context,
    revision: u64,
    generation: u64,
    epoch: u64,
    cancelled: AtomicBool,
    started: AtomicBool,
    result: OnceLock<Result<StatusReply, Error>>,
}

impl Job {
    fn owned(&self) -> bool {
        self.package.active.load(Acquire) && self.package.generation() == self.revision
    }

    fn current(&self) -> bool {
        !self.cancelled.load(SeqCst) && self.epoch == EPOCH.load(SeqCst) && self.owned()
    }

    fn start(&self) -> Result<(), Error> {
        // Order the dispatch claim against both retirement and source loss.
        // Either expiry sees the claim or this check prevents the write.
        if !self.current() {
            return Err(Error::Stale);
        }
        self.started
            .compare_exchange(false, true, SeqCst, SeqCst)
            .map_err(|_| Error::Conflict)?;
        self.current().then_some(()).ok_or(Error::Stale)
    }

    fn finish(&self, result: Result<StatusReply, Error>) {
        if self.current() {
            let _ = self.result.set(result);
        }
    }

    fn check(&self, owner: &str, ticket: ReactionSubscription) -> Result<(), Error> {
        if self.ticket != ticket || owner != self.package.id {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn expired(&self) -> Error {
        if self.started.load(SeqCst) && self.operation.action != 0 {
            Error::OutcomeUnknown
        } else {
            Error::Stale
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.job.cancelled.store(true, SeqCst);
        if let Some(queue) = QUEUE.get() {
            queue.pop();
        }
        if let Some(wait) = self.wait.take() {
            wait.notify();
        }
        ACTIVE.store(false, Release);
    }
}

pub(in crate::player) fn begin(
    owner: &str,
    target: Target,
    operation: StatusRequest,
) -> Result<ReactionSubscription, Error> {
    if !operation.valid() || target.world == 0 || target.instance == 0 || target.uuid == [0; 16] {
        return Err(Error::Invalid);
    }
    let package = caller(owner, target.world)?;
    let epoch = EPOCH.load(Acquire);
    let generation = routing::status_request_generation().ok_or(Error::Unavailable)?;
    character(target, |_| Ok(()))?;
    let mut requests = REQUESTS.try_lock().map_err(|_| Error::Busy)?;
    requests.admit()?;
    let ticket = ReactionSubscription {
        world: target.world,
        session: reaction::session()?,
        id: SERIAL
            .try_update(Relaxed, Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::Capacity)?
            + 1,
    };
    let job = Arc::new(Job {
        ticket,
        target,
        operation,
        package,
        revision: package.generation(),
        generation,
        epoch,
        cancelled: false.into(),
        started: false.into(),
        result: OnceLock::new(),
    });
    requests.active = Some(Slot {
        job,
        armed: false,
        wait: None,
    });
    ACTIVE.store(true, Release);
    Ok(ticket)
}

pub(in crate::player) fn arm(
    owner: &str,
    cursor: ReactionCursor,
    signal: Signal,
) -> Result<bool, Error> {
    let mut requests = REQUESTS.try_lock().map_err(|_| Error::Busy)?;
    let task = requests.active.as_mut().ok_or(Error::Stale)?;
    task.job.check(owner, cursor.subscription())?;
    if cursor.position != 0
        || !task.job.current()
        || !std::ptr::eq(caller(owner, cursor.world)?, task.job.package)
    {
        return Err(Error::Stale);
    }
    task.submit(signal)
}

pub(in crate::player) fn try_reply(
    owner: &str,
    ticket: ReactionSubscription,
) -> Option<Result<StatusReply, Error>> {
    // Contention is a transport failure, not a server refusal before dispatch.
    let mut requests = REQUESTS.try_lock().ok()?;
    requests.collect();
    if let Some(r) = requests
        .retired
        .iter()
        .find(|r| r.ticket == ticket && r.package.id == owner)
    {
        return Some(r.result.as_deref().copied().map_err(|e| *e));
    }
    Some(
        requests
            .active
            .as_ref()
            .ok_or(Error::Stale)
            .and_then(|task| {
                task.job.check(owner, ticket)?;
                task.job.result.get().copied().unwrap_or(Err(Error::Busy))
            }),
    )
}

pub(in crate::player) fn cancel(
    owner: &str,
    ticket: ReactionSubscription,
) -> Result<ReactionSubscription, Error> {
    if let Ok(mut requests) = REQUESTS.try_lock() {
        return requests.cancel(owner, ticket);
    }
    // Drop cannot wait for the owner or retry after a contended reply.
    CANCELLED
        .get_or_init(|| ArrayQueue::new(super::READERS))
        .push((owner.into(), ticket))
        .map_err(|_| Error::Capacity)?;
    Err(Error::Busy)
}

pub(in crate::player) fn retire(world: u64) {
    story::runtime_status::retire(world);
    if let Ok(mut requests) = REQUESTS.try_lock() {
        if requests
            .active
            .as_ref()
            .is_some_and(|s| s.job.ticket.world <= world)
        {
            requests.expire();
        }
    } else {
        lost();
    }
}

pub(in crate::player::inapi) fn lost() {
    EPOCH.fetch_add(1, SeqCst);
}

pub(in crate::player::inapi) fn refresh() {
    if !ACTIVE.load(Acquire) && CANCELLED.get().is_none_or(ArrayQueue::is_empty) {
        return;
    }
    let Ok(mut requests) = REQUESTS.try_lock() else {
        return;
    };
    requests.collect();
    let Some(task) = requests.active.as_mut() else {
        return;
    };
    if task.job.result.get().is_some()
        && let Some(wait) = task.wait.take()
    {
        wait.notify();
    }
}

pub(in crate::player::inapi) fn needs_server() -> bool {
    QUEUE.get().is_some_and(|queue| !queue.is_empty())
}

pub(in crate::player::inapi) fn server(
    session: &story::image::Session,
    generation: u64,
    scope: Option<story::Scope>,
    valid: impl Fn() -> bool,
) {
    let Some(job) = QUEUE.get().and_then(|queue| queue.pop()) else {
        return;
    };
    let check = || generation == job.generation && job.current() && valid();
    let result = (|| {
        let scope = scope.filter(|_| check()).ok_or(Error::Stale)?;
        let target = job.target;
        character(target, |_| Ok(()))?;
        let [handle] = server_handles(target.world, [target.uuid], None)?;
        if !check() {
            return Err(Error::Stale);
        }
        let result = story::runtime_status::execute(
            session,
            scope,
            target,
            handle,
            job.operation,
            &job.package.id,
            job.revision,
            check,
            || job.start(),
        );
        if !check()
            || server_handles(target.world, [target.uuid], Some([handle])).is_err()
            || character(target, |_| Ok(())).is_err()
        {
            return Err(job.expired());
        }
        result
    })();
    job.finish(result);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::{Services, inapi::Query, reload::Release, samples};
    use gatekit_sdk::{self as sdk, inapi::STATUS_REPLY_SIZE};
    use gatekit_session::packages;

    fn reply(owner: &str, ticket: ReactionSubscription) -> Result<StatusReply, Error> {
        try_reply(owner, ticket).unwrap()
    }

    #[test]
    fn invalid_requests_never_reach_the_queue() {
        let input = Target::SIZE + StatusRequest::SIZE;
        let request = Query::for_request(sdk::INAPI_STATUS_REQUEST, input).unwrap();
        assert_eq!(
            (request.input, request.output),
            (input, ReactionSubscription::SIZE + 1)
        );
        let mut bytes = vec![0; input];
        assert!((request.invoke)("owner", &bytes[1..]).is_none());
        assert_eq!(
            (request.invoke)("owner", &bytes).unwrap()[0],
            Error::Invalid as u8
        );
        Target {
            world: 1,
            uuid: [1; 16],
            instance: 2,
        }
        .encode(&mut bytes[..Target::SIZE])
        .unwrap();
        StatusRequest::new(1, "GK_TEMP_EXAMPLE", 3, 0)
            .unwrap()
            .encode(&mut bytes[Target::SIZE..])
            .unwrap();
        assert_eq!(
            (request.invoke)("wrong-callback", &bytes).unwrap()[0],
            Error::Stale as u8
        );
        let read = Query::for_request(sdk::INAPI_STATUS_REPLY, ReactionSubscription::SIZE).unwrap();
        assert_eq!(
            (read.input, read.output),
            (ReactionSubscription::SIZE, STATUS_REPLY_SIZE)
        );
        let cancel =
            Query::for_request(sdk::INAPI_STATUS_CANCEL, ReactionSubscription::SIZE).unwrap();
        assert_eq!(
            (cancel.input, cancel.output),
            (ReactionSubscription::SIZE, ReactionSubscription::SIZE + 1)
        );
    }

    #[test]
    fn arm_once_cancel_and_discard_late_replies() {
        // Other session fixtures retire worlds concurrently in the test runner.
        if std::env::var_os("GATEKIT_STATUS_CHILD").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env("GATEKIT_STATUS_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let pkg = packages::verify(&samples::examples().join("data")).unwrap();
        let package = Box::leak(Box::new(Context {
            release: Release::new(&pkg),
            id: "example/status".into(),
            contracts: pkg.manifest.contracts.clone(),
            bindings: None,
            rules: vec![],
            registered: Default::default(),
            capabilities: sdk::CAN_WORLD,
            root: pkg.root.clone(),
            home: std::env::current_exe().unwrap(),
            services: Arc::new(Services::default()),
            events: Mutex::default(),
            guest: Mutex::default(),
            active: true.into(),
            files: Mutex::new(packages::pin(&pkg).unwrap()),
        }));
        let ticket = ReactionSubscription {
            world: 2,
            session: 3,
            id: 4,
        };
        let create = |id, action| {
            let job = Arc::new(Job {
                ticket: ReactionSubscription { id, ..ticket },
                target: Target {
                    world: ticket.world,
                    uuid: [5; 16],
                    instance: u64::MAX,
                },
                operation: StatusRequest::new(action, "GK_TEMP_EXAMPLE", 0, 0).unwrap(),
                package,
                revision: package.generation(),
                generation: 1,
                epoch: EPOCH.load(Acquire),
                cancelled: false.into(),
                started: false.into(),
                result: OnceLock::new(),
            });
            let mut requests = REQUESTS.lock().unwrap();
            requests.admit().unwrap();
            requests.active = Some(Slot {
                job,
                armed: false,
                wait: None,
            });
            ACTIVE.store(true, Release);
        };
        let ready = Arc::new(AtomicBool::new(false));
        let submit = || {
            REQUESTS
                .lock()
                .unwrap()
                .active
                .as_mut()
                .unwrap()
                .submit(Signal::Inspector(Wake::new().unwrap(), ready.clone()))
        };
        let owner = package.id.as_str();
        create(ticket.id, 2);
        assert!(!needs_server());
        assert_eq!(submit(), Ok(false));
        assert_eq!(submit(), Err(Error::Conflict));
        assert!(needs_server());
        assert_eq!(cancel("other", ticket), Err(Error::Stale));
        assert_eq!(cancel(owner, ticket), Ok(ticket));
        assert!(!needs_server());
        assert!(ready.swap(false, AcqRel));
        create(5, 2);
        assert_eq!(submit(), Ok(false));
        let job = QUEUE.get().unwrap().pop().unwrap();
        assert_eq!(reply(owner, ticket), Err(Error::Stale));
        refresh();
        assert!(!ready.load(Acquire));
        job.start().unwrap();
        lost();
        job.finish(Ok(StatusReply::default()));
        assert!(job.result.get().is_none());
        refresh();
        assert!(ready.swap(false, AcqRel));
        assert_eq!(reply(owner, job.ticket), Err(Error::OutcomeUnknown));
        cancel(owner, job.ticket).unwrap();
        create(6, 2);
        assert_eq!(submit(), Ok(false));
        job.result.set(Ok(StatusReply::default())).unwrap();
        refresh();
        assert!(!ready.load(Acquire));
        let next = QUEUE.get().unwrap().pop().unwrap();
        next.finish(Err(Error::Conflict));
        refresh();
        assert!(ready.load(Acquire));
        assert_eq!(reply(owner, next.ticket), Err(Error::Conflict));
        retire(ticket.world);
        assert_eq!(reply(owner, next.ticket), Err(Error::Conflict));
        cancel(owner, next.ticket).unwrap();
        create(7, 2);
        assert_eq!(submit(), Ok(false));
        let started = QUEUE.get().unwrap().pop().unwrap();
        started.start().unwrap();
        assert_eq!(started.start(), Err(Error::Conflict));
        retire(ticket.world);
        started.result.set(Ok(StatusReply::default())).unwrap();
        create(8, 0);
        assert_eq!(submit(), Ok(false));
        assert_eq!(reply("other", started.ticket), Err(Error::Stale));
        assert_eq!(cancel("other", started.ticket), Err(Error::Stale));
        for other in [
            ReactionSubscription {
                world: 3,
                ..started.ticket
            },
            ReactionSubscription {
                session: 4,
                ..started.ticket
            },
        ] {
            assert_eq!(reply(owner, other), Err(Error::Stale));
        }
        assert_eq!(reply(owner, started.ticket), Err(Error::OutcomeUnknown));
        cancel(owner, started.ticket).unwrap();
        assert_eq!(reply(owner, started.ticket), Err(Error::Stale));
        let read = QUEUE.get().unwrap().pop().unwrap();
        retire(ticket.world);
        assert_eq!(reply(owner, read.ticket), Err(Error::Stale));
        assert!(!read.current());

        create(9, 2);
        submit().unwrap();
        retire(ticket.world);
        assert!(!needs_server());
        assert_eq!(
            reply(owner, ReactionSubscription { id: 9, ..ticket }),
            Err(Error::Stale)
        );

        // The worker has dequeued the command but still has no permission
        // to write. Neither loss path can allow it to start afterwards.
        for (id, lose_source) in [(14, false), (15, true)] {
            create(id, 2);
            submit().unwrap();
            let pending = QUEUE.get().unwrap().pop().unwrap();
            if lose_source {
                lost();
            } else {
                retire(ticket.world);
            }
            assert_eq!(pending.start(), Err(Error::Stale));
            assert!(!pending.started.load(Acquire));
            assert_eq!(reply(owner, pending.ticket), Err(Error::Stale));
        }

        for (id, confirmed) in [(10, true), (11, false)] {
            create(id, 2);
            submit().unwrap();
            let job = QUEUE.get().unwrap().pop().unwrap();
            job.start().unwrap();
            let sample = StatusReply {
                intelligence: 12,
                ..Default::default()
            };
            if confirmed {
                job.finish(Ok(sample));
            }
            // A contended retirement falls back to source loss. The forced
            // wake can read before the next refresh.
            let guard = REQUESTS.lock().unwrap();
            retire(ticket.world);
            drop(guard);
            let expected = if confirmed {
                Ok(sample)
            } else {
                Err(Error::OutcomeUnknown)
            };
            assert_eq!(reply(owner, job.ticket), expected);
            cancel(owner, job.ticket).unwrap();
        }

        create(12, 2);
        poll_after_world_exit(package);

        create(13, 2);
        submit().unwrap();
        let job = QUEUE.get().unwrap().pop().unwrap();
        job.start().unwrap();
        retire(ticket.world);
        let mut input = [0; ReactionSubscription::SIZE];
        job.ticket.encode(&mut input).unwrap();
        let query = Query::for_request(sdk::INAPI_STATUS_REPLY, input.len()).unwrap();
        assert_eq!(
            (query.invoke)(owner, &input).unwrap(),
            [Error::OutcomeUnknown as u8]
        );
        let guard = REQUESTS.lock().unwrap();
        assert!((query.invoke)(owner, &input).is_none());
        assert_eq!(cancel(owner, job.ticket), Err(Error::Busy));
        drop(guard);
        refresh();
        assert_eq!(reply(owner, job.ticket), Err(Error::Stale));

        for id in 0..super::super::READERS as u64 {
            create(100 + id, 2);
            submit().unwrap();
            let job = QUEUE.get().unwrap().pop().unwrap();
            job.start().unwrap();
            retire(ticket.world);
        }
        assert_eq!(REQUESTS.lock().unwrap().admit(), Err(Error::Capacity));
        let first = ReactionSubscription { id: 100, ..ticket };
        assert_eq!(reply(owner, first), Err(Error::OutcomeUnknown));
        cancel(owner, first).unwrap();
        let mut requests = REQUESTS.lock().unwrap();
        requests.admit().unwrap();
        requests.retired[0].revision += 1;
        let stale = requests.retired[0].ticket;
        drop(requests);
        assert_eq!(reply(owner, stale), Err(Error::Stale));
        package.active.store(false, Release);
        let mut requests = REQUESTS.lock().unwrap();
        requests.collect();
        assert!(requests.retired.is_empty());
        assert!(!ACTIVE.load(Acquire) && !needs_server());
    }

    fn poll_after_world_exit(package: &'static Context) {
        use crate::player::{
            self,
            storage::{Role, Session},
        };
        use std::{
            ffi::c_void,
            task::{Poll, Waker},
        };

        static CLIENT: OnceLock<sdk::Client> = OnceLock::new();
        unsafe extern "C" fn init(api: *const sdk::Api) -> i32 {
            let api = Box::leak(Box::new(unsafe { sdk::Api { read, ..*api } }));
            let Some(client) = (unsafe { sdk::Client::new(api) }) else {
                return 1;
            };
            i32::from(CLIENT.set(client).is_err())
        }
        // Substitute only the engine-dependent reservation. Host still owns
        // subscription, ARM, dispatch, REPLY and CANCEL across the native ABI.
        unsafe extern "C" fn read(
            raw: *mut c_void,
            key: u32,
            input: *const u8,
            len: usize,
            index: u32,
            out: *mut u8,
            cap: usize,
        ) -> usize {
            if key != sdk::INAPI_STATUS_REQUEST {
                return unsafe { player::read(raw, key, input, len, index, out, cap) };
            }
            let Ok(requests) = REQUESTS.try_lock() else {
                return sdk::UNAVAILABLE;
            };
            let Some(slot) = &requests.active else {
                return sdk::UNAVAILABLE;
            };
            let bytes = sdk::inapi::encode(Ok(slot.job.ticket));
            if slot.armed || out.is_null() || cap < bytes.len() {
                return sdk::UNAVAILABLE;
            }
            unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
            bytes.len()
        }
        #[derive(Default)]
        struct Wakes(AtomicU64);
        impl std::task::Wake for Wakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let session = LIVE.get_or_init(|| Session::new(vec![package], sdk::CAN_WORLD));
        player::initialize(package, init).unwrap();
        let job = REQUESTS
            .lock()
            .unwrap()
            .active
            .as_ref()
            .unwrap()
            .job
            .clone();
        let world = job.ticket.world;
        session.enter(world, Role::Host, None, vec![]).unwrap();
        let game = CLIENT.get().unwrap().game();
        let mut future = std::pin::pin!(game.status_request(job.target, job.operation));
        let wakes = Arc::<Wakes>::default();
        let waker = Waker::from(wakes.clone());
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(
            package
                .call(sdk::KEY_DOWN, world, || future.as_mut().poll(&mut cx))
                .is_pending()
        );
        assert!(Arc::ptr_eq(&QUEUE.get().unwrap().pop().unwrap(), &job));
        job.start().unwrap();
        session.leave(world).unwrap();
        assert_eq!(wakes.0.load(Relaxed), 1);
        assert!(package.events.lock().unwrap().is_empty());
        session.enter(world + 1, Role::Host, None, vec![]).unwrap();
        assert_eq!(
            future.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::OutcomeUnknown))
        );
        assert_eq!(reply(&package.id, job.ticket), Err(Error::Stale));
        session.leave(world + 1).unwrap();
        assert_eq!(wakes.0.load(Relaxed), 1);
    }
}
