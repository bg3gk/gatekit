//! SDK entry points on an in-memory host session. No game thread,
//! executable binding, package DLL or global LIVE session is required.
use super::*;
use crate::player::{Services, initialize, packages, reload::Release, samples, storage::Role};
use gatekit_packages::contracts::{Import, Requirements};
use sdk::{Api, Client};
use std::sync::Mutex;

mod rules;
mod shop;
mod streams;
mod summary;
mod wasm;
use shop::*;

#[derive(Clone, Copy, Default)]
enum Interruption {
    #[default]
    None,
    Before,
    After,
    Point,
    Shutdown,
    DetachCaller,
    RetireQuery,
    ReplaceQuery,
    CheckLocks,
    HoldCaller,
}

thread_local! {
    static CLIENT: Cell<Option<Client>> = const { Cell::new(None) };
    static POINT: Cell<u64> = const { Cell::new(0) };
    static EVENT: Cell<u64> = const { Cell::new(0) };
    static STOCKED: Cell<i32> = const { Cell::new(0) };
    static INTERRUPT: Cell<Interruption> = Cell::default();
    static TRACE: RefCell<Option<Decision>> = const { RefCell::new(None) };
    static REPLACE_DURING_PROPOSAL: RefCell<Option<ScriptCandidate>> = const { RefCell::new(None) };
}

fn count(call: Call, _: stock::Bin) -> Result<stock::Count> {
    if matches!(INTERRUPT.get(), Interruption::CheckLocks) {
        let frame = ACTIVE.with_borrow(Clone::clone).unwrap();
        let origin = frame.caller.unwrap().0;
        let source = lookup(frame.session, &SUPPLIED.schema())?.1;
        assert_eq!(call.caller, origin.id);
        assert!(origin.guest.try_lock().is_ok());
        assert!(origin.registered.try_write().is_ok());
        assert!(frame.provider.package()?.registered.try_write().is_ok());
        assert!(source.journal.as_ref().unwrap().try_lock().is_ok());
    }
    if matches!(INTERRUPT.get(), Interruption::RetireQuery) {
        let frame = ACTIVE.with_borrow(Clone::clone).unwrap();
        remove(frame.provider.package()?, frame.operation.token)?;
    }
    Ok(stock::Count {
        quantity: STOCKED.get(),
    })
}

fn add(call: Call, request: supply::Add) -> Result<supply::Receipt> {
    let client = CLIENT.get().unwrap();
    let frame = ACTIVE.with_borrow(Clone::clone).unwrap();
    if let Some((origin, _)) = frame.caller {
        assert!(origin.guest.try_lock().is_ok());
    }
    if call.caller != frame.caller.map_or("console", |(ctx, _)| ctx.id.as_str())
        || !matches!(STOCK.lookup(client), Err(Error::Busy))
        || frame.provider.package()?.registered.try_write().is_err()
    {
        return Err(Error::Invalid);
    }
    let input = adjust::Change {
        original: request.amount,
    };
    let decision = ADJUST.resolve(client, POINT.get(), input)?;
    let value = decision.value;
    let reason = decision.reason;
    TRACE.replace(Some(decision));
    if matches!(reason, Reason::Invalid | Reason::Cancelled) {
        return Err(Error::Conflict);
    }
    match INTERRUPT.get() {
        Interruption::Before => client.remove_extension(frame.operation.token)?,
        Interruption::Point => client.remove_extension(POINT.get())?,
        Interruption::DetachCaller => frame
            .caller
            .unwrap()
            .0
            .active
            .store(false, Ordering::Release),
        _ => {}
    }
    let quantity = STOCKED.get().checked_add(value).ok_or(Error::Invalid)?;
    call.current(client)?;
    if EVENT.get() != 0 {
        let publish = || {
            SUPPLIED.emit(
                client,
                EVENT.get(),
                supplied::Bin { id: 1 },
                supplied::Fact { delta: value },
                stock::Count { quantity },
            )
        };
        publish()?;
        assert_eq!(publish(), Err(Error::Conflict));
    }
    STOCKED.set(quantity);
    if matches!(INTERRUPT.get(), Interruption::HoldCaller) {
        streams::hold_caller(frame.caller.unwrap().0);
    }
    if matches!(INTERRUPT.get(), Interruption::After) {
        client.remove_extension(frame.operation.token)?;
    }
    if matches!(INTERRUPT.get(), Interruption::ReplaceQuery) {
        // Simulate replacement between commit and the consumer's next read.
        let (_, previous) = lookup(frame.session, &STOCK.schema())?;
        remove(frame.provider.package()?, previous.token)?;
        register(
            frame.provider.package()?,
            None,
            true,
            STOCK.schema(),
            previous.handler,
            0,
        )?;
    }
    Ok(supply::Receipt { quantity })
}

fn vote<const VALUE: i32>(call: Call, change: adjust::Change) -> Result<adjust::Vote> {
    let frame = ACTIVE.with_borrow(Clone::clone).unwrap();
    let owner = CALL.get().0;
    if call.caller != "sample/shop"
        || change.original != 12
        || unsafe { crate::player::context(owner.cast_mut().cast()) }.is_some()
        || frame
            .session
            .extension_endpoints()
            .iter()
            .any(|c| c.registered.try_write().is_err())
        || frame
            .provider
            .package()
            .is_ok_and(|ctx| ctx.services.code.try_write().is_err())
    {
        return Err(Error::Invalid);
    }
    if matches!(INTERRUPT.get(), Interruption::Shutdown) {
        frame.session.shutdown();
        assert!(frame.provider.package()?.active.load(Ordering::Acquire));
    }
    if frame.operation.guest.is_some() {
        // Resolve runs in the original transition, outside the Wasmi lock.
        assert!(frame.session.extension_call(|| Ok(())).is_err());
        assert!(frame.provider.guest().try_lock().is_ok());
        if let Some(candidate) = REPLACE_DURING_PROPOSAL.take() {
            use gatekit_session::inspector::tasks::Key;
            let key = Key {
                id: 1,
                generation: 1,
            };
            assert!(frame.session.scripts.cancel(key).is_err());
            let error = frame
                .session
                .publish_script(
                    candidate,
                    Key {
                        generation: 2,
                        ..key
                    },
                    Some(key),
                    1,
                )
                .unwrap_err();
            assert!(error.to_string().contains("serving a call"));
        }
        if matches!(INTERRUPT.get(), Interruption::Point) {
            remove(
                frame.provider.package()?,
                frame.point.get().unwrap().0.token,
            )?;
        }
    }
    Ok(adjust::Vote {
        kind: 1,
        value: VALUE,
    })
}

unsafe extern "C" fn start(api: *const Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    CLIENT.set(Some(client));
    let register = || {
        POINT.set(ADJUST.publish_transform(client, sdk::export_service!(adjust))?);
        SUPPLY.publish(
            client,
            sdk::export_service!(supply),
            sdk::extension_handler!(supply, add),
        )?;
        STOCK.publish(
            client,
            sdk::export_service!(stock),
            sdk::extension_handler!(stock, count),
        )?;
        let event = SUPPLIED.publish_event(client, sdk::export_service!(supplied), None)?;
        EVENT.set(0);
        Ok::<_, Error>(event)
    };
    i32::from(register().is_err())
}

unsafe extern "C" fn join<const VALUE: i32>(api: *const Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    i32::from(
        ADJUST
            .participate(
                client,
                sdk::import_service!(adjust, "Stock"),
                if VALUE == 8 {
                    sdk::extension_handler!(adjust, vote::<8>)
                } else {
                    sdk::extension_handler!(adjust, vote::<-8>)
                },
                None,
            )
            .is_err(),
    )
}

struct Fixture {
    session: &'static Session,
    provider: &'static Context,
    first: &'static Context,
    second: &'static Context,
}

enum Shop {
    Linked,
    Standalone,
    Absent,
}

impl Fixture {
    fn new() -> Self {
        Self::create(None)
    }

    fn create(module: Option<&[u8]>) -> Self {
        Self::with_client(module, None)
    }

    fn with_client(module: Option<&[u8]>, client: Option<&[u8]>) -> Self {
        Self::ordered(module, client, false)
    }

    fn ordered(module: Option<&[u8]>, client: Option<&[u8]>, reversed: bool) -> Self {
        Self::consumers(module, client, None, reversed)
    }

    fn consumers(
        module: Option<&[u8]>,
        client: Option<&[u8]>,
        peer: Option<&[u8]>,
        reversed: bool,
    ) -> Self {
        Self::setup(module, client, peer, reversed, Shop::Linked)
    }

    fn without_provider(client: Option<&[u8]>) -> Self {
        Self::setup(None, client, None, false, Shop::Absent)
    }

    fn setup(
        module: Option<&[u8]>,
        client: Option<&[u8]>,
        peer: Option<&[u8]>,
        reversed: bool,
        shop: Shop,
    ) -> Self {
        let late = matches!(shop, Shop::Absent);
        INTERRUPT.set(Interruption::None);
        STOCKED.set(0);
        TRACE.take();
        let caps = sdk::CAN_WORLD | sdk::CAN_RESEARCH | sdk::CAN_SAVE;
        let key = contract(&ADJUST.schema());
        let services = Arc::new(Services {
            routes: if matches!(shop, Shop::Linked) {
                super::super::Routes(BTreeMap::from([(key.clone(), "sample/shop".into())]))
            } else {
                Default::default()
            },
            ..Services::fixture()
        });
        // Retain a real immutable resource pin for each synthetic activation.
        let pkg = packages::verify(&samples::examples().join("data")).unwrap();
        let make = |id: &str, contracts: Requirements| -> &'static Context {
            Box::leak(Box::new(Context {
                release: Release::new(&pkg),
                id: id.into(),
                contracts,
                bindings: None,
                rules: vec![],
                registered: Default::default(),
                capabilities: caps,
                root: pkg.root.clone(),
                home: std::env::current_exe().unwrap(),
                services: services.clone(),
                events: Mutex::default(),
                guest: Mutex::default(),
                active: true.into(),
                files: Mutex::new(packages::pin(&pkg).unwrap()),
            }))
        };
        let provider = make(
            "sample/shop",
            Requirements {
                exports: vec![
                    key.clone(),
                    contract(&SUPPLY.schema()),
                    contract(&STOCK.schema()),
                    contract(&SUPPLIED.schema()),
                ],
                imports: vec![],
            },
        );
        let mut imports = Requirements {
            imports: vec![Import {
                operation: key.operation,
                generation: key.generation,
                optional: late,
                feature: "Stock".into(),
                source: None,
            }],
            exports: vec![],
        };
        if matches!(shop, Shop::Standalone) {
            imports.imports.clear();
        }
        let consumer = |id, module: Option<&[u8]>| {
            let Some(bytes) = module else {
                return make(id, imports.clone());
            };
            let ctx = make(id, gatekit_packages::wasm(bytes).unwrap());
            let code = crate::player::wasm::Guest::load(bytes, &ctx.contracts).unwrap();
            prepare(ctx, &code, ctx.generation()).unwrap().commit();
            *ctx.guest.lock().unwrap() = Some(code);
            ctx
        };
        let first = consumer("sample/a", client);
        let second = consumer("sample/b", peer);
        if let Some(bytes) = module {
            let code = crate::player::wasm::Guest::load(bytes, &provider.contracts).unwrap();
            prepare(provider, &code, provider.generation())
                .unwrap()
                .commit();
            *provider.guest.lock().unwrap() = Some(code);
        } else if !late {
            initialize(provider, start).unwrap();
        }
        let mut plugins = vec![second, first];
        if !late {
            super::super::verify(provider).unwrap();
            plugins.insert(0, provider);
        }
        if reversed {
            plugins.reverse();
        }
        assert!(services.endpoints.set(plugins.clone()).is_ok());
        let session = Box::leak(Box::new(Session::new(plugins, caps)));
        session.enter(1, Role::Host, None, vec![]).unwrap();
        Self {
            session,
            provider,
            first,
            second,
        }
    }

    fn handle(&self, phase: &str) -> Extension {
        catalog(self.session)
            .unwrap()
            .into_iter()
            .find(|e| e.schema.phase == phase)
            .unwrap()
    }

    fn execute(&self, extension: &Extension, caller: Option<&'static Context>) -> Result<i32> {
        let caller_id = caller.map_or("console", |ctx| ctx.id.as_str());
        self.session
            .extension_call(|| {
                Ok(invoke(
                    self.session,
                    caller_id,
                    caller,
                    extension,
                    &12_i32.to_le_bytes(),
                )
                .map(|reply| i32::from_le_bytes(reply.try_into().unwrap())))
            })
            .unwrap()
    }
}

#[test]
fn registration_schema_and_world_are_checked_before_dispatch() {
    let f = Fixture::new();
    let mut action = f.handle("action");
    let registration = lookup(f.session, &action.schema).unwrap().1;
    let install =
        |ctx, schema| register(ctx, Some(f.session), true, schema, registration.handler, 0);
    assert_eq!(install(f.first, action.schema.clone()), Err(Error::Invalid));
    assert_eq!(
        install(f.provider, action.schema.clone()),
        Err(Error::Conflict)
    );
    action.schema.request[0].scalar = "u32".into();
    assert_eq!(f.execute(&action, None), Err(Error::Invalid));
    let stale = f.handle("action");
    assert_eq!(remove(f.first, stale.token), Err(Error::Stale));
    remove(f.provider, stale.token).unwrap();
    assert!(matches!(
        lookup(f.session, &stale.schema),
        Err(Error::Unavailable)
    ));
    let mut malformed = stale.schema.clone();
    malformed.example = r#"{"amount":1,"amount":2}"#.into();
    assert_eq!(install(f.provider, malformed), Err(Error::Invalid));
    assert_ne!(
        install(f.provider, stale.schema.clone()).unwrap(),
        stale.token
    );
    assert_eq!(f.execute(&stale, None), Err(Error::Stale));
    let current = f.handle("action");
    f.session.leave(1).unwrap();
    assert_eq!(f.execute(&current, None), Err(Error::Stale));
    f.session.enter(2, Role::Host, None, vec![]).unwrap();
    assert_eq!(f.execute(&current, None), Err(Error::Stale));
    assert_eq!(STOCKED.get(), 0);
    assert_eq!(f.execute(&f.handle("action"), None), Ok(12));
}

#[test]
fn a_short_output_cannot_install_a_registration_or_consume_its_token() {
    let f = Fixture::new();
    let action = f.handle("action");
    let previous = lookup(f.session, &action.schema).unwrap().1;
    remove(f.provider, action.token).unwrap();
    let bytes = action.schema.encode().unwrap();
    let publish = |capacity| {
        f.provider.call(0, 0, || {
            Request {
                action: PUBLISH,
                key: Some(Key {
                    op: contract(&action.schema),
                    phase: action.schema.phase.clone(),
                    request: action.schema.request_size(),
                    response: action.schema.response_size(),
                }),
                handler: previous.handler,
                ticket: 0,
                bytes: &bytes,
                capacity,
            }
            .run(f.provider)
        })
    };
    assert_eq!(publish(7), Err(Error::Capacity));
    assert!(matches!(
        lookup(f.session, &action.schema),
        Err(Error::Unavailable)
    ));
    assert_eq!(publish(8).unwrap(), f.handle("action").token.to_le_bytes());
    assert_eq!(publish(8), Err(Error::Conflict));
    assert_eq!(f.execute(&action, None), Err(Error::Stale));
}

#[test]
fn malformed_or_cancelled_proposals_preserve_the_trace_and_skip_the_write() {
    unsafe extern "C" fn raw<const KIND: u8>(
        _: *const u8,
        _: usize,
        out: *mut u8,
        n: usize,
    ) -> i32 {
        if n != 5 {
            return Error::Invalid as i32;
        }
        unsafe { std::ptr::copy_nonoverlapping([KIND, 0, 0, 0, 0].as_ptr(), out, n) };
        0
    }
    let f = Fixture::new();
    initialize(f.second, join::<8>).unwrap();
    let action = f.handle("action");
    let mut token = 0;
    for (handler, proposal, reason) in [
        (raw::<2> as Handler, Proposal::Cancel, Reason::Cancelled),
        (raw::<99> as Handler, Proposal::Invalid, Reason::Invalid),
        (raw::<0> as Handler, Proposal::Abstain, Reason::Replaced),
    ] {
        token = register(
            f.first,
            Some(f.session),
            false,
            ADJUST.schema(),
            Some(handler),
            token,
        )
        .unwrap();
        let expected = if reason == Reason::Replaced {
            Ok(8)
        } else {
            Err(Error::Conflict)
        };
        assert_eq!(f.execute(&action, None), expected);
        assert_eq!(STOCKED.get(), expected.unwrap_or(0));
        let trace = TRACE.take().unwrap();
        assert_eq!(trace.reason, reason);
        assert_eq!(trace.proposals.len(), 2);
        assert_eq!(trace.proposals[0].token, token);
        assert_eq!(trace.proposals[0].proposal, proposal);
        assert_eq!(trace.proposals[1].proposal, Proposal::Replace(8));
    }
}

#[test]
fn withdrawal_and_owner_loss_straddle_the_provider_write() {
    for interruption in [
        Interruption::Before,
        Interruption::Point,
        Interruption::DetachCaller,
        Interruption::Shutdown,
        Interruption::After,
        Interruption::RetireQuery,
    ] {
        let f = Fixture::new();
        initialize(f.first, join::<8>).unwrap();
        INTERRUPT.set(interruption);
        let query = matches!(interruption, Interruption::RetireQuery);
        let operation = f.handle(if query { "query" } else { "action" });
        let result = f.execute(&operation, Some(f.second));
        if matches!(interruption, Interruption::After) {
            assert_eq!(result, Ok(8));
            assert_eq!(f.execute(&operation, None), Err(Error::Stale));
            assert_eq!(f.execute(&f.handle("query"), None), Ok(8));
        } else {
            assert_eq!(result, Err(Error::Stale));
            assert_eq!(STOCKED.get(), 0);
        }
        if matches!(interruption, Interruption::Shutdown) {
            assert!(!f.provider.active.load(Ordering::Acquire));
        }
    }
}

#[test]
fn each_decision_has_one_frozen_set_of_independent_contributors() {
    let f = Fixture::new();
    let operation = f.handle("action");
    let run = || f.execute(&operation, None);
    assert_eq!(run(), Ok(12));
    assert_eq!(TRACE.take().unwrap().reason, Reason::Original);
    initialize(f.first, join::<8>).unwrap();
    assert_eq!(run(), Ok(20));
    let saved = TRACE.take().unwrap();
    assert_eq!(saved.reason, Reason::Replaced);
    let token = saved.proposals[0].token;
    let key = contract(&ADJUST.schema());
    let handler = f.first.registered.read().unwrap().handlers[&key]
        .extension()
        .unwrap()
        .handler;
    let replace = |schema| register(f.first, Some(f.session), false, schema, handler, token);
    let mut wrong = ADJUST.schema();
    wrong.cancel = false;
    assert_eq!(replace(wrong), Err(Error::Invalid));
    assert_eq!(run(), Ok(28));
    assert_eq!(TRACE.take().unwrap(), saved);
    initialize(f.second, join::<-8>).unwrap();
    assert_eq!(run(), Ok(40));
    let conflict = TRACE.take().unwrap();
    assert_eq!(conflict.reason, Reason::Conflict);
    assert_eq!(conflict.proposals[0], saved.proposals[0]);
    assert_eq!(conflict.proposals[1].proposal, Proposal::Replace(-8));
    let next = replace(ADJUST.schema()).unwrap();
    assert_ne!(next, token);
    assert_eq!(remove(f.first, token), Err(Error::Stale));
    remove(f.first, next).unwrap();
    assert_eq!(run(), Ok(32));
    remove(f.second, conflict.proposals[1].token).unwrap();
    assert_eq!(run(), Ok(44));
    assert_eq!(conflict.value, 12);
    STOCKED.set(i32::MAX);
    assert_eq!(run(), Err(Error::Invalid));
    assert_eq!(STOCKED.get(), i32::MAX);
}

#[test]
fn action_commit_has_one_fact_and_a_consistent_continuation() {
    let f = Fixture::new();
    let action = f.handle("action");
    let event = f.handle("event");
    EVENT.set(event.token);
    let read = |after| {
        f.session
            .extension_call(|| {
                Ok(stream::read(
                    f.session,
                    "console",
                    None,
                    &event,
                    &1u32.to_le_bytes(),
                    true,
                    after,
                ))
            })
            .unwrap()
    };
    let start = read(u64::MAX).unwrap();
    assert_eq!(
        (start.cursor, start.state),
        (0, 0i32.to_le_bytes().to_vec())
    );
    for i in 1..=65 {
        assert_eq!(f.execute(&action, None), Ok(i * 12));
        let fact = read((i - 1) as u64).unwrap();
        assert_eq!(fact.cursor, i as u64);
        assert_ne!(fact.call_id, 0);
        assert_eq!(fact.state, (i * 12).to_le_bytes());
        assert_eq!(fact.fact, 12i32.to_le_bytes());
    }
    assert_eq!(read(0), Err(Error::Changed));
    let baseline = read(u64::MAX).unwrap();
    assert_eq!(baseline.cursor, 65);
    assert_eq!(baseline.state, 780i32.to_le_bytes());
    assert_eq!(read(65).unwrap().call_id, 0);
    let mut wrong = event.schema.clone();
    wrong.query.as_mut().unwrap().response[0].scalar = "u32".into();
    assert_eq!(
        register(f.provider, Some(f.session), true, wrong, None, event.token),
        Err(Error::Invalid)
    );
    assert_eq!(f.execute(&action, None), Ok(792));
    let copied = read(65).unwrap();
    let replacement = register(
        f.provider,
        Some(f.session),
        true,
        event.schema.clone(),
        None,
        event.token,
    )
    .unwrap();
    assert_eq!(read(66), Err(Error::Stale));
    assert_eq!(copied.state, 792i32.to_le_bytes());
    // An obsolete producer cannot change the score or publish into B.
    assert_eq!(f.execute(&action, None), Err(Error::Stale));
    assert_eq!(STOCKED.get(), 792);
    EVENT.set(replacement);
    assert_eq!(f.execute(&action, None), Ok(804));
    remove(f.provider, f.handle("query").token).unwrap();
    assert!(matches!(
        lookup(f.session, &event.schema),
        Err(Error::Unavailable)
    ));
    assert_eq!(
        register(f.provider, None, true, event.schema, None, 0),
        Err(Error::Unavailable)
    );
}

#[test]
fn simultaneous_catalog_reader_cannot_block_action_admission() {
    let f = Fixture::new();
    let action = f.handle("action");
    let event = f.handle("event");
    let catalog_guard = f.provider.registered.read().unwrap();
    let operation = lookup(f.session, &action.schema).unwrap().1;
    let invocation = Invocation {
        session: f.session,
        provider: Endpoint::Package(f.provider),
        caller: None,
        operation,
        point: OnceCell::new(),
        emitted: Cell::new(false),
        call: Call {
            world: 1,
            id: next_id().unwrap(),
            caller: "console".into(),
        },
    };
    invocation.current().unwrap();
    let payload = [1u32.to_le_bytes(), 12i32.to_le_bytes(), 12i32.to_le_bytes()].concat();
    stream::emit(&invocation, &event.schema, event.token, &payload).unwrap();
    assert_eq!(remove(f.provider, event.token), Err(Error::Busy));
    drop(catalog_guard);
    assert_eq!(
        stream::read(
            f.session,
            "console",
            None,
            &event,
            &1u32.to_le_bytes(),
            false,
            0
        )
        .unwrap()
        .call_id,
        invocation.call.id
    );
}

#[test]
fn closing_between_calls_revokes_the_wait_without_replaying_the_action() {
    use crate::player::inapi::events::Signal;
    use gatekit_session::inspector::Wake;
    for shutdown in [true, false] {
        let f = Fixture::new();
        let action = f.handle("action");
        let event = f.handle("event");
        EVENT.set(event.token);
        assert_eq!(f.execute(&action, None), Ok(12));
        let source = lookup(f.session, &event.schema).unwrap().1;
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signal = Signal::Inspector(Wake::new().unwrap(), ready.clone());
        assert!(
            !source
                .access(f.session, 1, |log| log.arm(1, signal))
                .unwrap()
        );
        assert!(ACTIVE.with_borrow(Option::is_none));
        if shutdown {
            f.session.shutdown();
            f.session.shutdown();
            assert!(!f.provider.active.load(Ordering::Acquire));
        } else {
            f.session.leave(1).unwrap();
            f.session.enter(2, Role::Host, None, vec![]).unwrap();
            assert_eq!(f.execute(&action, None), Err(Error::Stale));
            let fresh = stream::read(
                f.session,
                "console",
                None,
                &f.handle("event"),
                &1u32.to_le_bytes(),
                false,
                u64::MAX,
            )
            .unwrap();
            assert_eq!(fresh.cursor, 0);
        }
        assert!(ready.load(Ordering::Acquire));
        assert_eq!(
            stream::read(
                f.session,
                "console",
                None,
                &event,
                &1u32.to_le_bytes(),
                false,
                1
            ),
            Err(Error::Stale)
        );
        assert_eq!(STOCKED.get(), 12);
    }
}

#[test]
fn exclusive_replacements_are_order_independent_and_veto_requires_permission() {
    use Proposal::*;
    for (a, b, cancel, reason, value) in [
        (Abstain, Abstain, false, Reason::Original, 12),
        (Abstain, Replace(8), false, Reason::Replaced, 8),
        (Replace(8), Replace(8), false, Reason::Replaced, 8),
        (Replace(8), Replace(-8), false, Reason::Conflict, 12),
        (Replace(8), Cancel, true, Reason::Cancelled, 12),
        (Replace(8), Cancel, false, Reason::Invalid, 12),
        (Invalid, Cancel, true, Reason::Invalid, 12),
    ] {
        let mut votes = vec![
            Contribution {
                owner: "sample/a".into(),
                token: 1,
                proposal: a,
            },
            Contribution {
                owner: "sample/b".into(),
                token: 2,
                proposal: b,
            },
        ];
        for _ in 0..2 {
            let d = transform::decide(12, cancel, votes.clone());
            assert_eq!((d.reason, d.value), (reason, value));
            assert_eq!(d.proposals, votes);
            votes.reverse();
        }
    }
}

#[test]
#[ignore = "manual SDK-to-Host-to-native transform latency measurement"]
fn transform_cost() {
    use std::{hint::black_box, time::Instant};
    fn replace(_: Call, change: adjust::Change) -> Result<adjust::Vote> {
        Ok(adjust::Vote {
            kind: 1,
            value: change.original / 2,
        })
    }
    unsafe extern "C" fn attach(api: *const Api) -> i32 {
        let Some(client) = (unsafe { Client::new(api) }) else {
            return 1;
        };
        i32::from(
            ADJUST
                .participate(
                    client,
                    sdk::import_service!(adjust, "Stock"),
                    sdk::extension_handler!(adjust, replace),
                    None,
                )
                .is_err(),
        )
    }
    let f = Fixture::new();
    let client = CLIENT.get().unwrap();
    let operation = lookup(f.session, &SUPPLY.schema()).unwrap().1;
    for participants in 0..=2 {
        if participants != 0 {
            initialize([f.first, f.second][participants - 1], attach).unwrap();
        }
        let mut samples = Vec::with_capacity(10_000);
        f.session
            .extension_call(|| {
                f.provider.call(SERVING, 1, || {
                    for i in 0..10_500 {
                        ACTIVE.replace(Some(Rc::new(Invocation {
                            session: f.session,
                            provider: Endpoint::Package(f.provider),
                            caller: None,
                            operation: operation.clone(),
                            point: OnceCell::new(),
                            emitted: Cell::new(false),
                            call: Call {
                                world: 1,
                                id: next_id().unwrap(),
                                caller: "console".into(),
                            },
                        })));
                        let change = black_box(adjust::Change { original: 12 });
                        let start = Instant::now();
                        let decision = black_box(ADJUST.resolve(client, POINT.get(), change));
                        let elapsed = start.elapsed().as_nanos();
                        ACTIVE.take();
                        let result = decision.unwrap();
                        assert_eq!(result.proposals.len(), participants);
                        assert_eq!(result.value, if participants == 0 { 12 } else { 6 });
                        if i >= 500 {
                            samples.push(elapsed);
                        }
                    }
                });
                Ok(())
            })
            .unwrap();
        samples.sort_unstable();
        println!(
            "participants={participants} iterations={} p50_ns={} p95_ns={} p99_ns={}",
            samples.len(),
            samples[4999],
            samples[9499],
            samples[9899]
        );
    }
}
