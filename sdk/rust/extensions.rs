//! Native and Wasm operations and streams of changes to mod state.
//! See [`provider`] for stateful Rust/Wasm publication.
//!
//! Declare both records with [`service!`](crate::service), then add a policy
//! and a JSON example with [`extension!`](crate::extension). The schema for
//! calls and live help comes from those same records. Share this declaration
//! with consumers. Contract generation identifies meaning and units, while a
//! native `Reference` identifies one live registration in a particular world.
//! A native provider and client can share the following declaration.
//!
//! ```
//! use gatekit_sdk::{self as sdk, Client, extensions::Call, inapi::Error};
//! sdk::service! {
//!     pub mod stock {
//!         operation: "sample/shop/stock", generation: 1,
//!         side: "client", phase: "query", description: "Read items in one bin.",
//!         request Bin { id: u32 }, response Count { items: u32 },
//!     }
//! }
//! const STOCK: sdk::extensions::Contract<stock::Bin, stock::Count> =
//!     sdk::extension!(stock, Fair, r#"{"id":1}"#);
//!
//! fn read(_: Call, bin: stock::Bin) -> Result<stock::Count, Error> {
//!     let items = [8, 5, 2].get(bin.id as usize).copied().ok_or(Error::Invalid)?;
//!     Ok(stock::Count { items })
//! }
//! fn publish(client: Client) -> Result<u64, Error> {
//!     STOCK.publish(client, sdk::export_service!(stock), sdk::extension_handler!(stock, read))
//! }
//! fn consume(client: Client) -> Result<u32, Error> {
//!     let provider = STOCK.lookup(client)?;
//!     Ok(provider.call(client, stock::Bin { id: 1 })?.items)
//! }
//! # assert_eq!(read(Call { world: 1, id: 5, caller: "sample/customer".into() }, stock::Bin { id: 1 }).unwrap().items, 5);
//! ```
//!
//! For a mutation publish an `action`. Bind a request key to the caller,
//! target, revision and payload, retain its outcome in the provider and
//! expose a separate query for it. A lost reply can follow a committed write.
//! In a native handler use `Contract::resolve` before applying a correction.
//! Check `Call::current`, the target and the revision again at the write.
//! This mechanism only affects operations that open their own transform.
//!
//! Declare an `event` for immutable facts from an action. Use its request
//! as the routing key and its response as the fact. For a reactive watch
//! link the corresponding query with [Contract::with_query]. See [Watched]
//! for a publisher and a reader. Both use the same declaration.
//!
//! Each callback or continuation runs synchronously. Do bounded work, avoid blocking and
//! return an error when state is busy. A transform contributor must only
//! compute a proposal on the supplied snapshot. Never perform I/O, wait,
//! change registrations or call Host services inside a transform. Native
//! code shares the game process and cannot be preempted by an SDK budget.

#[cfg(not(target_arch = "wasm32"))]
mod abi;
pub mod consumer;
pub mod provider;
mod streams;
mod summary;
pub use streams::{Events, Fact, Transition, Watch};
#[cfg(test)]
mod tests;
mod wire;
#[cfg(not(target_arch = "wasm32"))]
pub use abi::{Handler, respond};

#[cfg(not(target_arch = "wasm32"))]
use crate::{
    Client,
    exchange::{Exported, Imported},
};
use crate::{
    inapi::Error,
    services::{Layout, Record, Service},
};
use std::marker::PhantomData;

pub const PUBLISH: u32 = 7;
pub const LOOKUP: u32 = 8;
pub const INVOKE: u32 = 9;
pub const PARTICIPATE: u32 = 10;
pub const REMOVE: u32 = 11;
pub const RESOLVE: u32 = 12;
pub const CURRENT: u32 = 13;
pub const EMIT: u32 = 14;
pub const STREAM: u32 = 15;

pub const MAX_RECORD: usize = 4096;
pub const MAX_SCHEMA: usize = 16384;
pub const MAX_PROPOSALS: usize = 32;
pub const MAX_DECISION: usize = 8192;

/// One packed integer or fixed array. Even a one-element array is distinct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    /// `u8`, `u32`, `i32`, `u64` or `i64`.
    pub scalar: String,
    pub count: usize,
    pub array: bool,
}

/// A client-side, world-scoped contract. Only integer records up to
/// [`MAX_RECORD`] bytes and 64 fields are supported in each direction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub operation: String,
    pub generation: u32,
    /// `query`, `action`, `transform` or `event`.
    pub phase: String,
    /// The provider's declaration. False means Cheat.
    pub fair: bool,
    /// True permits a participant to cancel a transform.
    pub cancel: bool,
    pub description: String,
    /// A JSON object with decimal strings for all 64-bit values.
    pub example: String,
    pub request: Vec<Field>,
    pub response: Vec<Field>,
    /// An event may carry the state of a query for the same routing key.
    pub query: Option<Box<Schema>>,
}

/// Host-provided callback identity. A suspended Wasm listener keeps its
/// call ID until completion, cancellation or retirement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub world: u64,
    pub id: u64,
    pub caller: String,
}

/// The proposal from one participant on the original snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proposal {
    Abstain,
    Replace(i32),
    Cancel,
    /// A fault or a malformed proposal.
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contribution {
    pub owner: String,
    pub token: u64,
    pub proposal: Proposal,
}

/// How the proposal set was resolved. Skip the write on cancellation or error.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Original = 0,
    Replaced = 1,
    Conflict = 2,
    Cancelled = 3,
    Invalid = 4,
}

/// A completed decision is evidence about one set of participants. It does
/// not imply that the provider has committed the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub original: i32,
    pub value: i32,
    pub reason: Reason,
    pub proposals: Vec<Contribution>,
}

/// A typed service with the policy and example used for live discovery.
#[derive(Clone, Copy)]
pub struct Contract<I, O> {
    service: Service,
    fair: bool,
    cancel: bool,
    example: &'static str,
    records: PhantomData<fn(I) -> O>,
}

/// An event and the query whose state accompanies every fact. Declare the
/// routing key with the same fields on both services. Publish the query
/// separately. Both declarations belong to the same package. This native
/// example uses the same schema as a [`provider::Provider`] would.
///
/// ```
/// use gatekit_sdk::{self as sdk, Client, inapi::Error, extensions::Watched};
/// sdk::service! {
///     pub mod count {
///         operation: "sample/shop/count", generation: 1,
///         side: "client", phase: "query", description: "Count units in a bin.",
///         request Bin { id: u32 }, response Stock { units: u32 },
///     }
/// }
/// sdk::service! {
///     pub mod sold {
///         operation: "sample/shop/sold", generation: 1,
///         side: "client", phase: "event", description: "A sale committed.",
///         request Bin { id: u32 }, response Sale { quantity: u32 },
///     }
/// }
/// const SALES: Watched<sold::Bin, sold::Sale, count::Bin, count::Stock> =
///     sdk::extension!(sold, Fair, r#"{"id":1}"#)
///         .with_query(sdk::extension!(count, Fair, r#"{"id":1}"#));
///
/// fn publish(client: Client) -> Result<u64, Error> {
///     SALES.publish_event(client, sdk::export_service!(sold), None)
/// }
/// // Commit one sale inside the publisher's action while holding its ledger.
/// fn record(client: Client, token: u64, remaining: u32) -> Result<(), Error> {
///     SALES.emit(client, token, sold::Bin { id: 1 },
///         sold::Sale { quantity: 1 }, count::Stock { units: remaining })
/// }
/// async fn observe(client: Client) -> Result<(), Error> {
///     let bin = sold::Bin { id: 1 };
///     let mut low = SALES.watch(client, bin, |s| s.units < 3)?;
///     let mut sales = SALES.subscribe(client, bin)?;
///     client.log(&format!("Starting stock: {}", low.initial().units));
///     let sale = sales.next().await?;
///     client.log(&format!("Sold {}", sale.value.quantity));
///     let crossing = low.next().await?;
///     client.log(&format!("Low stock: {}", crossing.entered));
///     Ok(())
/// }
/// # assert!(SALES.schema().encode().is_some());
/// ```
#[derive(Clone, Copy)]
pub struct Watched<I, F, J, Q> {
    event: Contract<I, F>,
    query: Contract<J, Q>,
}

impl<I: Record, F: Record> Contract<I, F> {
    /// Link this event to a query. Use the resulting declaration for both
    /// publication and consumption, including fact-only subscriptions.
    pub const fn with_query<J: Record, Q: Record>(
        self,
        query: Contract<J, Q>,
    ) -> Watched<I, F, J, Q> {
        Watched { event: self, query }
    }
}

impl<I: Record, F: Record, J: Record, Q: Record> Watched<I, F, J, Q> {
    /// Full event declaration, including the linked query contract.
    pub fn schema(&self) -> Schema {
        let mut event = self.event.schema();
        event.query = Some(Box::new(self.query.schema()));
        event
    }
}

/// A weak reference to a provider. Acquire another with [`Contract::acquire`]
/// after a world change or replacement.
#[derive(Clone, Copy)]
pub struct Reference<I, O> {
    contract: Contract<I, O>,
    world: u64,
    token: u64,
}

impl<I: Record, O: Record> Contract<I, O> {
    #[doc(hidden)]
    pub const fn __new(service: Service, fair: bool, example: &'static str, cancel: bool) -> Self {
        Self {
            service,
            fair,
            cancel,
            example,
            records: PhantomData,
        }
    }

    /// Get the owned contract used by the Host for validation and live help.
    pub fn schema(&self) -> Schema {
        let fields = |layout: Layout| {
            layout
                .fields
                .iter()
                .map(|f| Field {
                    name: f.name.into(),
                    scalar: f.scalar.into(),
                    array: f.array,
                    count: f.count,
                })
                .collect()
        };
        Schema {
            operation: self.service.operation.into(),
            generation: self.service.generation,
            phase: self.service.phase.into(),
            fair: self.fair,
            cancel: self.cancel,
            description: self.service.description.into(),
            example: self.example.into(),
            request: fields(self.service.request),
            response: fields(self.service.response),
            query: None,
        }
    }

    fn check_layout(&self) -> Result<(), Error> {
        if self.service.side != "client"
            || self.service.request != I::LAYOUT
            || self.service.response != O::LAYOUT
            || I::LAYOUT.size > MAX_RECORD
            || O::LAYOUT.size > MAX_RECORD
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<I: Record, O: Record> Contract<I, O> {
    /// Register one query or action for its exporting package.
    pub fn publish(
        self,
        client: Client,
        export: Exported,
        handler: Handler<I, O>,
    ) -> Result<u64, Error> {
        if !matches!(self.service.phase, "query" | "action") {
            return Err(Error::Invalid);
        }
        self.register(
            client,
            export.0,
            PUBLISH,
            Some(handler),
            None,
            &self.schema(),
        )
    }

    /// Declare a correction point. The request includes `original: i32`.
    /// Each participant returns exactly `kind: u8, value: i32`.
    /// Keep the returned token for [`Self::resolve`].
    pub fn publish_transform(self, client: Client, export: Exported) -> Result<u64, Error> {
        if self.service.phase != "transform" {
            return Err(Error::Invalid);
        }
        self.register(client, export.0, PUBLISH, None, None, &self.schema())
    }

    /// Supply a synchronous proposal function. Pass the previous token to
    /// replace it atomically. A failed registration leaves the previous one
    /// intact. Return kind 0 and zero to abstain, 1 and a replacement value,
    /// or 2 and zero to request cancellation where authorized.
    pub fn participate(
        self,
        client: Client,
        import: Imported,
        handler: Handler<I, O>,
        replace: Option<u64>,
    ) -> Result<u64, Error> {
        if self.service.phase != "transform" {
            return Err(Error::Invalid);
        }
        self.register(
            client,
            import.0,
            PARTICIPATE,
            Some(handler),
            replace,
            &self.schema(),
        )
    }

    /// Find an active query or action. Checks the entire schema, including
    /// field order, sign, policy and contract generation.
    pub fn lookup(self, client: Client) -> Result<Reference<I, O>, Error> {
        if !matches!(self.service.phase, "query" | "action") {
            return Err(Error::Invalid);
        }
        let (token, world) = self.lookup_raw(client, &self.native_request(None, None)?)?;
        Ok(Reference {
            contract: self,
            world,
            token,
        })
    }

    fn lookup_raw(&self, client: Client, schema: &[u8]) -> Result<(u64, u64), Error> {
        let mut bytes = [0; 17];
        let mut reply = abi::exchange(
            client,
            LOOKUP,
            Some(self.service),
            None,
            0,
            schema,
            &mut bytes,
        )?;
        let token = wire::id(&mut reply).ok_or(Error::Unavailable)?;
        let world = wire::id(&mut reply).ok_or(Error::Unavailable)?;
        Ok((token, world))
    }

    /// Resolve a transform published by the current action's owner. Check
    /// [`Decision::reason`] before applying the value with checked arithmetic.
    pub fn resolve(self, client: Client, token: u64, input: I) -> Result<Decision, Error> {
        if self.service.phase != "transform" || token == 0 {
            return Err(Error::Invalid);
        }
        let schema = self.schema();
        let request = self.encode_request(&schema, None, Some(input))?;
        let original = schema
            .original(&request[request.len() - I::LAYOUT.size..])
            .ok_or(Error::Invalid)?;
        let mut bytes = [0; MAX_DECISION + 1];
        let reply = abi::exchange(
            client,
            RESOLVE,
            Some(self.service),
            None,
            token,
            &request,
            &mut bytes,
        )?;
        Decision::decode(reply)
            .filter(|d| d.original == original)
            .ok_or(Error::Unavailable)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<I: Record, O: Record> Reference<I, O> {
    /// Call once. After a missing action response consult the provider's
    /// outcome query before considering another submission.
    pub fn call(self, client: Client, input: I) -> Result<O, Error> {
        let request = self
            .contract
            .native_request(Some(self.world), Some(input))?;
        let mut bytes = vec![0; 1 + self.contract.service.response.size];
        let reply = abi::exchange(
            client,
            INVOKE,
            Some(self.contract.service),
            None,
            self.token,
            &request,
            &mut bytes,
        )?;
        O::decode(reply).ok_or(Error::Unavailable)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Call {
    /// Revalidate the active call immediately before a write. This does not
    /// check the provider's own data revision or target.
    pub fn current(&self, client: Client) -> Result<(), Error> {
        abi::check(client, CURRENT, self.id)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Client {
    /// Withdraw a publication or participant owned by the calling package.
    /// Removing a handler cannot undo a previously committed effect.
    pub fn remove_extension(self, token: u64) -> Result<(), Error> {
        abi::check(self, REMOVE, token)
    }
}

/// Attach a policy and example to a [`service!`](crate::service) declaration.
/// Use `extension!(operation, Fair, example)` or `Cheat`. For transforms append
/// `, cancel` to authorize cancellation. Share one declaration across packages.
#[macro_export]
macro_rules! extension {
    ($module:path, Fair, $example:expr $(, $cancel:ident)?) => {
        $crate::extension!(@emit $module, true, $example $(, $cancel)?)
    };
    ($module:path, Cheat, $example:expr $(, $cancel:ident)?) => {
        $crate::extension!(@emit $module, false, $example $(, $cancel)?)
    };
    (@emit $module:path, $fair:expr, $example:expr $(, $cancel:ident)?) => {{
        use $module as op;
        $crate::extensions::Contract::<op::__Input, op::__Output>::__new(
            op::SERVICE, $fair, $example, $crate::extension!(@cancel $($cancel)?))
    }};
    (@cancel cancel) => {true};
    (@cancel) => {false};
}
