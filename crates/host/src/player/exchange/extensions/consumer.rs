//! A suspended guest may call a leaf provider. No Wasmi or registration
//! guard is held here. The outer session transition still owns dispatch.
use super::*;
use crate::player::inapi::events::Request;
use sdk::inapi::ReactionCursor;

thread_local! {
    static FORWARDING: Cell<bool> = const { Cell::new(false) };
}

fn authorize(outer: &Invocation, schema: &Schema) -> Result<()> {
    outer.current()?;
    let origin = outer.provider.package()?;
    if FORWARDING.get()
        || schema
            .operation
            .rsplit_once('/')
            .is_some_and(|(id, _)| id == origin.id)
    {
        return Err(Error::Busy);
    }
    if !origin
        .contracts
        .imports
        .iter()
        .any(|i| i.operation == schema.operation && i.generation == schema.generation)
    {
        return Err(Error::Unavailable);
    }
    Ok(())
}

pub(super) fn dispatch(
    outer: &Invocation,
    schema: Schema,
    handle: Option<(u64, u64)>,
    input: &[u8],
) -> Result<Vec<u8>> {
    authorize(outer, &schema)?;
    let Some((token, world)) = handle else {
        let (_, registration) = lookup(outer.session, &schema)?;
        return Ok([
            registration.token.to_le_bytes(),
            outer.call.world.to_le_bytes(),
        ]
        .concat());
    };
    if world != outer.call.world {
        return Err(Error::Stale);
    }
    forward(outer, || {
        invoke(
            outer.session,
            outer.provider.id(),
            Some(outer.provider.package()?),
            &Extension {
                script: None,
                schema,
                world,
                token,
            },
            input,
        )
    })
}

fn forward<T>(outer: &Invocation, run: impl FnOnce() -> Result<T>) -> Result<T> {
    let saved = ACTIVE.take().ok_or(Error::Stale)?;
    if !std::ptr::eq(saved.as_ref(), outer) {
        ACTIVE.replace(Some(saved));
        return Err(Error::Busy);
    }
    FORWARDING.set(true);
    let result = run();
    FORWARDING.set(false);
    ACTIVE.replace(Some(saved));
    result
}

/// One authenticated position per listener. The guest cannot replay an old
/// position indefinitely or switch routing keys without a fresh snapshot.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Reader {
    event: Arc<Extension>,
    key: Arc<[u8]>,
    watch: bool,
    after: u64,
}

impl Reader {
    pub(super) fn new(request: sdk::extensions::consumer::StreamRequest<'_>) -> Self {
        Self {
            event: Arc::new(Extension {
                script: None,
                token: request.handle.0,
                world: request.handle.1,
                schema: request.schema,
            }),
            key: request.key.into(),
            watch: request.watch,
            after: request.after,
        }
    }

    pub(super) fn opening(&self) -> bool {
        self.after == stream::OPEN
    }

    fn read(&mut self, outer: &Invocation) -> Result<Vec<u8>> {
        let sample = stream::read(
            outer.session,
            outer.provider.id(),
            Some(outer.provider.package()?),
            &self.event,
            &self.key,
            self.watch,
            self.after,
        )?;
        if !self.opening() && sample.call_id == 0 {
            #[cfg(test)]
            guest::measure(|m| m.empty += 1);
            return Err(Error::Invalid);
        }
        self.after = sample.cursor;
        Ok(sample.encode())
    }

    pub(super) fn open(&mut self, outer: &Invocation) -> Result<Vec<u8>> {
        authorize(outer, &self.event.schema)?;
        if self.watch {
            authorize(
                outer,
                self.event.schema.query.as_deref().ok_or(Error::Invalid)?,
            )?;
        }
        if self.event.world != outer.call.world {
            return Err(Error::Stale);
        }
        // A Watch invokes its linked Query in the same admission window.
        forward(outer, || self.read(outer))
    }

    pub(super) fn advance(&mut self, outer: &Invocation) -> Result<Vec<u8>> {
        // Never invoke a snapshot Query while holding the consumer store.
        if self.opening() {
            return Err(Error::Invalid);
        }
        self.read(outer)
    }

    pub(super) fn park(self, outer: &Invocation) -> Result<()> {
        authorize(outer, &self.event.schema)?;
        let session = outer.session;
        let source = stream::source(session, &self.event.schema, self.event.token)?;
        let cursor = ReactionCursor {
            world: outer.call.world,
            session: source.token,
            id: source.token,
            position: self.after,
        };
        let key = self.key.clone();
        session.waits.park(
            outer.provider.id(),
            outer.operation.generation,
            Request {
                cursor,
                key: sdk::INAPI_EXTENSION_NEXT,
                token: outer.call.id,
            },
            Continuation {
                session,
                provider: outer.provider.package()?,
                operation: outer.operation.clone(),
                call: outer.call.clone(),
                progress: guest::Progress::waiting(self),
            },
            |signal| {
                source.access(session, cursor.world, |journal| {
                    journal.arm_filtered(cursor.position, signal, Some(key))
                })
            },
        )
    }
}

/// Guest memory holds the future. Delivery retains only its original
/// activation, identity and source position. The starting call has already
/// returned its receipt, so the listener belongs to the consuming package.
#[derive(Clone)]
pub(in crate::player) struct Continuation {
    session: &'static Session,
    provider: &'static Context,
    operation: Arc<Registration>,
    call: Call,
    progress: guest::Progress,
}

impl Continuation {
    pub(in crate::player) fn active(&self) -> bool {
        self.operation.available(self.provider)
    }

    pub(in crate::player) fn deliver(&self) -> Option<Self> {
        let publication = self.operation.guest.as_ref()?;
        let outer = Rc::new(Invocation {
            session: self.session,
            provider: Endpoint::Package(self.provider),
            caller: None,
            operation: self.operation.clone(),
            point: OnceCell::new(),
            emitted: Cell::new(false),
            call: self.call.clone(),
        });
        // A save can suspend the running phase without ending the world.
        // Retirement removes these entries without executing guest code.
        if self.session.extension_world() == 0 || ACTIVE.with_borrow(Option::is_some) {
            return Some(self.clone());
        }
        match outer.current() {
            Err(Error::Busy) => return Some(self.clone()),
            Err(_) => return None,
            Ok(()) => (),
        }
        let mut next = self.clone();
        ACTIVE.replace(Some(outer.clone()));
        let delivered = self.provider.call(SERVING, self.call.world, || {
            publication.resume(&outer, &mut next.progress)
        });
        ACTIVE.take();
        (!delivered).then_some(next)
    }
}
