use super::{Call, Decision, Error, Schema, Target};
use crate::extensions::consumer::{Listener, Pending, Tasks, Waiting};
use std::collections::BTreeMap;
type Relay = Box<dyn Fn(Context, &[u8]) -> Option<Pending>>;
use crate::{
    extensions::{Contract, Watched},
    services::{Layout, Record, Service},
};

/// Current invocation and an optional observation of local control. The
/// observation can change between a proposal request and its continuation.
pub struct Context {
    pub call: Call,
    pub controlled: Option<Target>,
}

/// Result of read-only preparation. A replay bypasses both transform and write.
pub enum Plan<I, O> {
    Resolve(I),
    Replay(O),
}

/// One staged event. Return this with its action result. Dropping it publishes nothing.
pub struct Emission {
    event: Declaration,
    query: Option<Declaration>,
    payload: Vec<u8>,
}

// Keep the static records until dispatch. Rebuilding the event and linked
// query as owned schemas for every write allocates every field name again.
struct Declaration {
    service: Service,
    fair: bool,
    cancel: bool,
    example: &'static str,
}

impl Declaration {
    fn new<I, O>(contract: &Contract<I, O>) -> Self {
        Self {
            service: contract.service,
            fair: contract.fair,
            cancel: contract.cancel,
            example: contract.example,
        }
    }

    fn matches(&self, schema: &Schema) -> bool {
        fn fields(layout: Layout, fields: &[crate::extensions::Field]) -> bool {
            layout.fields.len() == fields.len()
                && layout.fields.iter().zip(fields).all(|(a, b)| {
                    a.name == b.name
                        && a.scalar == b.scalar
                        && a.array == b.array
                        && a.count == b.count
                })
        }
        let service = &self.service;
        service.operation == schema.operation
            && service.generation == schema.generation
            && service.phase == schema.phase
            && service.description == schema.description
            && self.fair == schema.fair
            && self.cancel == schema.cancel
            && self.example == schema.example
            && fields(service.request, &schema.request)
            && fields(service.response, &schema.response)
    }
}

impl Emission {
    fn matches(&self, schema: &Schema) -> bool {
        self.event.matches(schema)
            && match (&self.query, &schema.query) {
                (None, None) => true,
                (Some(query), Some(link)) => link.query.is_none() && query.matches(link),
                _ => false,
            }
    }
}

fn append<R: Record>(out: &mut Vec<u8>, value: R) -> Option<()> {
    let start = out.len();
    out.resize(start + R::LAYOUT.size, 0);
    value.encode(&mut out[start..])
}

impl<I: Record, F: Record> Contract<I, F> {
    /// Encode a standalone event for one successful Wasm action.
    pub fn stage(&self, key: I, fact: F) -> Result<Emission, Error> {
        if self.service.phase != "event" {
            return Err(Error::Invalid);
        }
        let mut payload = Vec::new();
        append(&mut payload, key).ok_or(Error::Invalid)?;
        append(&mut payload, fact).ok_or(Error::Invalid)?;
        Ok(Emission {
            event: Declaration::new(self),
            query: None,
            payload,
        })
    }
}

impl<I: Record, F: Record, J: Record, Q: Record> Watched<I, F, J, Q> {
    /// Encode an event together with the query value after this write.
    pub fn stage(&self, key: I, fact: F, state: Q) -> Result<Emission, Error> {
        let mut emission = self.event.stage(key, fact)?;
        emission.query = Some(Declaration::new(&self.query));
        append(&mut emission.payload, state).ok_or(Error::Invalid)?;
        Ok(emission)
    }
}

/// A successful action may include one staged event.
pub type Change<O> = Result<(O, Option<Emission>), Error>;

type Handler<S> = dyn Fn(&mut S, Context, &[u8], Option<Decision>, &[Schema]) -> Option<Vec<u8>>;
type Prepare<S, I, T, O> = fn(&S, &Context, I) -> Result<Plan<T, O>, Error>;

/// A static group of publications with one world-scoped state. Construct
/// once with [`Self::new`], register operations in catalog order and return
/// the provider from the factory passed to [`crate::wasm_provider!`].
pub struct Provider<S> {
    init: fn(u64) -> S,
    state: Option<(u64, S)>,
    schemas: Vec<Schema>,
    handlers: Vec<Option<Box<Handler<S>>>>,
    relays: BTreeMap<usize, Relay>,
    pending: Tasks,
}

fn finish<O: Record>(result: Change<O>, schemas: &[Schema]) -> Option<Vec<u8>> {
    let (value, event) = match result {
        Ok(value) => value,
        Err(error) => return Some(vec![2, error as u8]),
    };
    // A truncated write must never decode as a successful reply without a fact.
    let mut out = vec![if event.is_some() { 3 } else { 0 }];
    append(&mut out, value)?;
    if let Some(event) = event {
        let index = schemas.iter().position(|schema| event.matches(schema))?;
        out.push(u8::try_from(index).ok()?);
        out.extend(event.payload);
    }
    Some(out)
}

impl<S: 'static> Provider<S> {
    /// `init` receives the new world identity on first use and after world changes.
    pub fn new(init: fn(u64) -> S) -> Self {
        Self {
            init,
            state: None,
            schemas: Vec::new(),
            handlers: Vec::new(),
            relays: Default::default(),
            pending: Tasks::default(),
        }
    }

    fn add<I: Record, O: Record>(
        &mut self,
        contract: Contract<I, O>,
        phase: &str,
        handler: Option<Box<Handler<S>>>,
    ) {
        assert_eq!(contract.service.phase, phase);
        contract.check_layout().expect("invalid provider layout");
        self.schemas.push(contract.schema());
        self.handlers.push(handler);
    }

    /// Bind an action which can call other packages. Await only
    /// [`Contract::acquire`], [`Contract::request`] and
    /// [`Reference::send`](crate::extensions::Reference::send), sequentially.
    /// Each exchange yields the instance. Host admits up to 16 steps,
    /// including lookups. Do not retry a lost action response.
    pub fn relay<
        I: Record + 'static,
        O: Record + 'static,
        F: Future<Output = Result<O, Error>> + 'static,
    >(
        &mut self,
        contract: Contract<I, O>,
        start: fn(Context, I) -> F,
    ) {
        self.add_relay(contract, start, false);
    }

    /// Bind an action that can suspend across notifications. Each call runs
    /// one independent future. Open a reader with [Contract::listen],
    /// [Watched::listen] or [Watched::observe]. Save the call ID for
    /// [cancellation](crate::extensions::consumer::cancel), then supply a
    /// result with [Listener::started] before awaiting the first row.
    /// Only the most recently opened reader can wait in each listener.
    /// On a gap ([Error::Changed]), reopen and continue with a new baseline
    /// without acknowledging again. Other wait errors end the subscription.
    ///
    /// Before parking, returning a result completes the original action.
    /// After parking, returning ends the listener. Expose any terminal
    /// status through your own state. Never hold a borrow of shared state
    /// across an await. A world change drops old tasks before initialization.
    pub fn listener<
        I: Record + 'static,
        O: Record + 'static,
        F: Future<Output = Result<O, Error>> + 'static,
    >(
        &mut self,
        contract: Contract<I, O>,
        start: fn(Context, I, Listener<O>) -> F,
    ) {
        self.add_relay(
            contract,
            move |ctx, request| {
                let listener = Listener {
                    id: ctx.call.id,
                    output: std::marker::PhantomData,
                };
                start(ctx, request, listener)
            },
            true,
        );
    }

    fn add_relay<
        I: Record + 'static,
        O: Record + 'static,
        F: Future<Output = Result<O, Error>> + 'static,
    >(
        &mut self,
        contract: Contract<I, O>,
        start: impl Fn(Context, I) -> F + 'static,
        listening: bool,
    ) {
        let slot = self.schemas.len();
        self.add(contract, "action", None);
        self.relays.insert(
            slot,
            Box::new(move |ctx, bytes| {
                let call = ctx.call.clone();
                let task = start(ctx, I::decode(bytes)?);
                Some(Pending {
                    slot,
                    waiting: if listening {
                        Waiting::Starting(call.id)
                    } else {
                        Waiting::Disabled
                    },
                    cancelling: None,
                    call,
                    task: Box::pin(async move { finish(task.await.map(|o| (o, None)), &[]) }),
                })
            }),
        );
    }

    /// Bind a read-only operation.
    pub fn query<I: Record + 'static, O: Record + 'static>(
        &mut self,
        contract: Contract<I, O>,
        read: fn(&S, Context, I) -> Result<O, Error>,
    ) {
        self.add(
            contract,
            "query",
            Some(Box::new(move |state, ctx, input, decision, schemas| {
                if decision.is_some() {
                    return None;
                }
                finish(
                    read(state, ctx, I::decode(input)?).map(|o| (o, None)),
                    schemas,
                )
            })),
        );
    }

    /// Bind a direct action. Validate before mutating. An error must leave
    /// the previous state intact.
    pub fn action<I: Record + 'static, O: Record + 'static>(
        &mut self,
        contract: Contract<I, O>,
        apply: fn(&mut S, Context, I) -> Change<O>,
    ) {
        self.add(
            contract,
            "action",
            Some(Box::new(move |state, ctx, input, decision, schemas| {
                if decision.is_some() {
                    return None;
                }
                finish(apply(state, ctx, I::decode(input)?), schemas)
            })),
        );
    }

    /// Bind an action and declare its correction point. `prepare` has
    /// read-only access. `apply` receives the original request again.
    /// Validate target, revision and decision before committing. A rejected
    /// request must leave state unchanged.
    pub fn transformed<I: Record + 'static, O: Record + 'static, T: Record + 'static, U: Record>(
        &mut self,
        contract: Contract<I, O>,
        point: Contract<T, U>,
        prepare: Prepare<S, I, T, O>,
        apply: fn(&mut S, Context, I, Decision) -> Change<O>,
    ) {
        let slot = u8::try_from(self.schemas.len()).expect("too many publications");
        self.add(point, "transform", None);
        self.add(
            contract,
            "action",
            Some(Box::new(move |state, ctx, input, decision, schemas| {
                let request = I::decode(input)?;
                if let Some(decision) = decision {
                    return finish(apply(state, ctx, request, decision), schemas);
                }
                match prepare(state, &ctx, request) {
                    Ok(Plan::Resolve(snapshot)) => {
                        let mut out = vec![1, slot];
                        append(&mut out, snapshot)?;
                        Some(out)
                    }
                    Ok(Plan::Replay(value)) => finish(Ok((value, None)), schemas),
                    Err(error) => Some(vec![2, error as u8]),
                }
            })),
        );
    }

    /// Publish a standalone event. Return [`Contract::stage`] from its action.
    pub fn event<I: Record, F: Record>(&mut self, event: Contract<I, F>) {
        self.add(event, "event", None);
    }

    /// Publish a watchable event. Register its query with [`Self::query`].
    pub fn watched<I: Record, F: Record, J: Record, Q: Record>(
        &mut self,
        event: Watched<I, F, J, Q>,
    ) {
        assert_eq!(event.event.service.phase, "event");
        event.event.check_layout().expect("invalid event layout");
        event.query.check_layout().expect("invalid query layout");
        self.schemas.push(event.schema());
        self.handlers.push(None);
    }

    /// Exercise dispatch locally in Rust tests. Empty input returns the catalog.
    /// Use [`super::encode_call`] and [`super::decode_reply`] for test calls.
    /// Only Host can publish the reply or collect external proposals.
    pub fn process(&mut self, mut input: &[u8]) -> Option<Vec<u8>> {
        if input.is_empty() {
            let mut out = Vec::new();
            for schema in &self.schemas {
                out.extend(schema.encode()?);
                if out.len() > crate::WASM_SCRATCH_BYTES {
                    return None;
                }
            }
            return Some(out);
        }
        let slot = *input.split_off_first()? as usize;
        let call = Call::decode(&mut input)?;
        let kind = *input.split_off_first()?;
        if matches!(kind, 2 | 3) {
            return self.pending.resume(slot, &call, input, kind == 3);
        }
        let controlled = match kind {
            0 => None,
            1 => Some(Target {
                world: call.world,
                uuid: input.split_off(..16)?.try_into().ok()?,
                instance: u64::from_le_bytes(input.split_off(..8)?.try_into().ok()?),
            }),
            _ => return None,
        };
        let request = input.split_off(..self.schemas.get(slot)?.request_size())?;
        self.pending.synchronous = None;
        if self
            .state
            .as_ref()
            .is_none_or(|(world, _)| *world != call.world)
        {
            self.pending.parked.clear();
            self.state = Some((call.world, (self.init)(call.world)));
        }
        if self.pending.parked.contains_key(&call.id) {
            return None;
        }
        if let Some(start) = self.relays.get(&slot) {
            if !input.is_empty() {
                return None;
            }
            return start(Context { call, controlled }, request)?.step(
                None,
                &mut self.pending,
                false,
            );
        }
        let handler = self.handlers.get(slot)?.as_ref()?;
        let decision = if input.is_empty() {
            None
        } else {
            Some(Decision::decode(input)?)
        };
        handler(
            &mut self.state.as_mut()?.1,
            Context { call, controlled },
            request,
            decision,
            &self.schemas,
        )
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub fn dispatch(&mut self, length: i32) -> i32 {
        crate::services::wasm::enter(|buffer| {
            let out = self.process(buffer.get(..usize::try_from(length).ok()?)?)?;
            buffer.get_mut(..out.len())?.copy_from_slice(&out);
            Some(out.len() as i32)
        })
    }
}

/// Generate the sole `gatekit_provider` entry of a Rust/Wasm cdylib.
/// For a custom entry, pass its length instead of the `publish` keyword
/// as a separate first argument and return the resulting reply length.
/// List the service modules exported in the package, including linked
/// queries and transform points. The factory runs once per instance.
/// No host imports or native references are involved.
///
/// ```
/// use gatekit_sdk::{self as sdk, extensions::{Contract, provider::Provider}};
/// sdk::service! {
///     pub mod count {
///         operation: "sample/shop/count", generation: 1,
///         side: "client", phase: "query", description: "Count items in bin 1.",
///         request Bin { id: u8 }, response Items { total: u32 },
///     }
/// }
/// const COUNT: Contract<count::Bin, count::Items> =
///     sdk::extension!(count, Fair, r#"{"id":1}"#);
/// fn shop() -> Provider<u32> {
///     let mut provider = Provider::new(|_| 8);
///     provider.query(COUNT, |items, _, bin| {
///         if bin.id != 1 { return Err(sdk::inapi::Error::Invalid); }
///         Ok(count::Items { total: *items })
///     });
///     provider
/// }
/// sdk::wasm_provider!(publish u32, shop, [count]);
/// # let _ = shop();
/// ```
#[macro_export]
macro_rules! wasm_provider {
    (publish $state:ty, $factory:path, [$($module:path),+ $(,)?] $(, [$($import:path),+ $(,)?])? $(,)?) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn gatekit_provider(length: i32) -> i32 {
            $crate::wasm_provider!(length, $state, $factory, [$($module),+] $(, [$($import),+])?)
        }
    };
    ($length:expr, $state:ty, $factory:path, [$($module:path),+ $(,)?], [$($import:path),+ $(,)?]) => {{
        $(
            const _: () = {
                use $import as op;
                const PREFIX: &str = "GK1\toptional\t";
                const SUFFIX: &str = concat!("\tconsumer\t", module_path!(), ":", line!(), "\n");
                const N: usize = PREFIX.len() + op::KEY.len() + SUFFIX.len();
                #[used]
                #[unsafe(link_section = ".gkops")]
                static RECORD: [u8; N] = $crate::services::row([PREFIX, op::KEY, SUFFIX]);
            };
        )+
        $crate::wasm_provider!($length,$state,$factory,[$($module),+])
    }};
    ($length:expr, $state:ty, $factory:path, [$($module:path),+ $(,)?]) => {{
        $(
            const _: () = {
                use $module as op;
                const PREFIX: &str = "GK1\texport\t";
                const SUFFIX: &str = concat!("\t\t", module_path!(), ":", line!(), "\n");
                const N: usize = PREFIX.len() + op::KEY.len() + SUFFIX.len();
                #[used]
                #[unsafe(link_section = ".gkops")]
                static RECORD: [u8; N] = $crate::services::row([PREFIX, op::KEY, SUFFIX]);
            };
        )+
        ::std::thread_local! {
            static PROVIDER: ::std::cell::RefCell<$crate::extensions::provider::Provider<$state>> =
                ::std::cell::RefCell::new($factory());
        }
        PROVIDER.with_borrow_mut(|provider| provider.dispatch($length))
    }};
}
