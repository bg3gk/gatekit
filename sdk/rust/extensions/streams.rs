//! Both streams share one retained source. Only a pending wait owns a Host
//! resource. The source token scopes positions across logical replacement.
use super::*;
use crate::inapi::ReactionCursor;
#[cfg(not(target_arch = "wasm32"))]
use crate::{INAPI_EXTENSION_NEXT, inapi::wait};

impl<I: Record, F: Record> Contract<I, F> {
    fn event_schema(&self) -> Result<Schema, Error> {
        if self.service.phase != "event" {
            return Err(Error::Invalid);
        }
        Ok(self.schema())
    }

    /// Open a fact reader from a Wasm listener. The first position is the
    /// current tail. Call [consumer::Listener::started] before awaiting facts.
    pub async fn listen(&self, key: I) -> Result<Events<F>, Error> {
        self.open_guest(key, self.event_schema()?, false, empty)
            .await
            .map(|(stream, ())| stream)
    }

    async fn open_guest<Q>(
        &self,
        key: I,
        schema: Schema,
        watch: bool,
        decode: fn(&[u8]) -> Option<Q>,
    ) -> Result<(Events<F>, Q), Error> {
        self.check_layout()?;
        let mut request = vec![4];
        request.extend(schema.encode().ok_or(Error::Invalid)?);
        let (token, world) = consumer::lookup(request.clone()).await?;
        request[0] = 5;
        request.extend(token.to_le_bytes());
        let mut stream = Events::new(request, world, token, watch, key)?;
        let row = consumer::transfer(stream.request.clone()).await?;
        match decode_row::<F, Q>(&mut stream.cursor, &row, decode) {
            Some(Delivery::Initial(state)) => Ok((stream, state)),
            _ => Err(Error::Unavailable),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<I: Record, F: Record> Contract<I, F> {
    /// Declare an independent event. Replace a live registration by supplying
    /// its token. Failed replacement preserves the previous source.
    pub fn publish_event(
        &self,
        client: Client,
        export: Exported,
        replace: Option<u64>,
    ) -> Result<u64, Error> {
        self.register(
            client,
            export.0,
            PUBLISH,
            None,
            replace,
            &self.event_schema()?,
        )
    }

    /// Report one fact inside an action owned by the publishing package.
    /// Deduplicate action keys in the provider before emitting. A successful
    /// emit commits the publication. Host accepts one per action invocation.
    /// Never replay an applied action because a reader missed its notification.
    pub fn emit(&self, client: Client, token: u64, key: I, fact: F) -> Result<(), Error> {
        let mut request = self.encode_request(&self.event_schema()?, None, Some(key))?;
        abi::append(&mut request, fact)?;
        self.send(client, token, &request)
    }

    fn send(&self, client: Client, token: u64, request: &[u8]) -> Result<(), Error> {
        if token == 0 {
            return Err(Error::Invalid);
        }
        abi::exchange(
            client,
            EMIT,
            Some(self.service),
            None,
            token,
            request,
            &mut [0],
        )
        .map(|_| ())
    }

    /// Follow future facts for one key. Past facts are not replayed.
    pub fn subscribe(&self, client: Client, key: I) -> Result<Events<F>, Error> {
        self.open(client, key, &self.event_schema()?, 0, empty)
            .map(|(stream, ())| stream)
    }

    fn open<Q>(
        &self,
        client: Client,
        key: I,
        schema: &Schema,
        state_size: usize,
        decode: fn(&[u8]) -> Option<Q>,
    ) -> Result<(Events<F>, Q), Error> {
        let request = self.encode_request(schema, None, None)?;
        let (token, world) = self.lookup_raw(client, &request)?;
        let mut stream = Events::new(request, world, token, state_size != 0, key)?;
        stream.native = Some(Native {
            client,
            service: self.service,
            output: vec![0; 17 + F::LAYOUT.size + state_size],
        });
        match stream.read(decode)? {
            Delivery::Initial(state) => Ok((stream, state)),
            _ => Err(Error::Unavailable),
        }
    }
}

impl<I: Record, F: Record, J: Record, Q: Record> Watched<I, F, J, Q> {
    fn checked(&self) -> Result<Schema, Error> {
        self.query.check_layout()?;
        Ok(self.schema())
    }

    /// Open a Wasm fact reader without fetching the linked snapshot.
    pub async fn listen(&self, key: I) -> Result<Events<F>, Error> {
        self.event
            .open_guest(key, self.checked()?, false, empty)
            .await
            .map(|(stream, ())| stream)
    }

    /// Open a Wasm watch with a consistent snapshot and cursor. A true
    /// initial predicate establishes the baseline without emitting an entry.
    pub async fn observe(
        &self,
        key: I,
        predicate: impl Fn(Q) -> bool + Send + 'static,
    ) -> Result<Watch<F, Q>, Error>
    where
        Q: Copy,
    {
        let (stream, initial) = self
            .event
            .open_guest(key, self.checked()?, true, Q::decode)
            .await?;
        Ok(Watch::new(stream, initial, predicate))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<I: Record, F: Record, J: Record, Q: Record> Watched<I, F, J, Q> {
    /// Register or replace this event after publishing its query.
    pub fn publish_event(
        &self,
        client: Client,
        export: Exported,
        replace: Option<u64>,
    ) -> Result<u64, Error> {
        self.event
            .register(client, export.0, PUBLISH, None, replace, &self.checked()?)
    }

    /// Commit one fact and its matching post-write query result. Deduplicate
    /// in the action, prepare all fallible work, then emit once under the
    /// provider's state guard. On success install the new state and receipt
    /// before releasing the guard. Delivery is independent of this commit.
    pub fn emit(&self, client: Client, token: u64, key: I, fact: F, state: Q) -> Result<(), Error> {
        let mut request = self
            .event
            .encode_request(&self.checked()?, None, Some(key))?;
        abi::append(&mut request, fact)?;
        abi::append(&mut request, state)?;
        self.event.send(client, token, &request)
    }

    /// Follow facts alone, without acquiring a query snapshot.
    pub fn subscribe(&self, client: Client, key: I) -> Result<Events<F>, Error> {
        self.event
            .open(client, key, &self.checked()?, 0, empty)
            .map(|(stream, ())| stream)
    }

    /// Evaluate a local pure predicate on the initial snapshot and every
    /// subsequent state for this key. No periodic query is issued. A query
    /// without a matching live source cannot provide a watch.
    pub fn watch(
        &self,
        client: Client,
        key: I,
        predicate: impl Fn(Q) -> bool + Send + 'static,
    ) -> Result<Watch<F, Q>, Error>
    where
        Q: Copy,
    {
        let (stream, initial) =
            self.event
                .open(client, key, &self.checked()?, Q::LAYOUT.size, Q::decode)?;
        Ok(Watch::new(stream, initial, predicate))
    }
}

/// A retained publication. The event declaration identifies the provider
/// and generation. The cursor identifies the world and live source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fact<F> {
    pub cursor: ReactionCursor,
    /// Host invocation that produced this fact.
    pub call_id: u64,
    pub value: F,
}

/// A change in predicate truth, including the fact that caused it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transition<F, Q> {
    pub fact: Fact<F>,
    /// Query result immediately after the write.
    pub value: Q,
    /// True for entry and false for exit.
    pub entered: bool,
}

/// One independently advancing reader. Only a pending future occupies
/// a Host wait slot. Native readers cancel by dropping the future, then
/// the reader before the client expires. Wasm uses [consumer::cancel].
#[must_use]
pub struct Events<F> {
    #[cfg(not(target_arch = "wasm32"))]
    native: Option<Native>,
    request: Vec<u8>,
    offset: usize,
    cursor: ReactionCursor,
    record: PhantomData<fn() -> F>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Native {
    client: Client,
    service: Service,
    output: Vec<u8>,
}

fn empty(bytes: &[u8]) -> Option<()> {
    bytes.is_empty().then_some(())
}

#[derive(Debug, PartialEq)]
enum Delivery<F, Q> {
    Initial(Q),
    OtherKey,
    Update(Fact<F>, Q),
}

// A wake covers the whole source. An empty answer must still advance past
// unrelated keys, or the next ARM would be immediately ready forever.
fn decode_row<F: Record, Q>(
    cursor: &mut ReactionCursor,
    mut reply: &[u8],
    state: fn(&[u8]) -> Option<Q>,
) -> Option<Delivery<F, Q>> {
    let position = u64::from_le_bytes(reply.split_off(..8)?.try_into().ok()?);
    let call_id = u64::from_le_bytes(reply.split_off(..8)?.try_into().ok()?);
    if position == u64::MAX {
        return None;
    }
    let next = ReactionCursor {
        position,
        ..*cursor
    };
    let delivery = match (cursor.position, call_id) {
        (u64::MAX, 0) => Delivery::Initial(state(reply)?),
        (previous, _) if previous >= position => return None,
        (_, 0) if reply.is_empty() => Delivery::OtherKey,
        (_, 0) => return None,
        _ => {
            let value = F::decode(reply.split_off(..F::LAYOUT.size)?)?;
            Delivery::Update(
                Fact {
                    cursor: next,
                    call_id,
                    value,
                },
                state(reply)?,
            )
        }
    };
    *cursor = next;
    Some(delivery)
}

impl<F: Record> Events<F> {
    fn new<I: Record>(
        mut request: Vec<u8>,
        world: u64,
        token: u64,
        watch: bool,
        key: I,
    ) -> Result<Self, Error> {
        request.extend(world.to_le_bytes());
        let offset = request.len();
        request.extend(u64::MAX.to_le_bytes());
        request.push(u8::from(watch));
        let start = request.len();
        request.resize(start + I::LAYOUT.size, 0);
        key.encode(&mut request[start..]).ok_or(Error::Invalid)?;
        Ok(Self {
            #[cfg(not(target_arch = "wasm32"))]
            native: None,
            request,
            offset,
            cursor: ReactionCursor {
                world,
                session: token,
                id: token,
                position: u64::MAX,
            },
            record: PhantomData,
        })
    }

    /// Last consumed position in this world. For extension streams the
    /// session and id fields both contain the event source's registration
    /// token. Readers have separate positions and one-shot wake tokens.
    pub fn cursor(&self) -> ReactionCursor {
        self.cursor
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn read<Q>(&mut self, decode: fn(&[u8]) -> Option<Q>) -> Result<Delivery<F, Q>, Error> {
        let native = self.native.as_mut().ok_or(Error::Invalid)?;
        let reply = abi::exchange(
            native.client,
            STREAM,
            Some(native.service),
            None,
            self.cursor.session,
            &self.request,
            &mut native.output,
        )?;
        decode_row(&mut self.cursor, reply, decode).ok_or(Error::Unavailable)
    }

    async fn wait<Q>(&mut self, decode: fn(&[u8]) -> Option<Q>) -> Result<Delivery<F, Q>, Error> {
        self.request[self.offset..self.offset + 8]
            .copy_from_slice(&self.cursor.position.to_le_bytes());
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(native) = &self.native {
            wait::ready(native.client, INAPI_EXTENSION_NEXT, self.cursor).await?;
            return self.read(decode);
        }
        let row = consumer::park(self.request.clone()).await?;
        decode_row(&mut self.cursor, &row, decode).ok_or(Error::Unavailable)
    }

    async fn receive<Q>(&mut self, decode: fn(&[u8]) -> Option<Q>) -> Result<(Fact<F>, Q), Error> {
        loop {
            match self.wait(decode).await? {
                Delivery::Update(fact, state) => return Ok((fact, state)),
                Delivery::OtherKey => continue,
                Delivery::Initial(_) => return Err(Error::Unavailable),
            }
        }
    }

    /// Await one fact in a native world callback or Wasm listener. On
    /// [Changed](Error::Changed) history was lost. Subscribe again to
    /// follow future facts. On [Stale](Error::Stale) discard this source.
    pub async fn next(&mut self) -> Result<Fact<F>, Error> {
        self.receive(empty).await.map(|(fact, ())| fact)
    }
}

/// A query snapshot and a local predicate on the corresponding event
/// stream. The initial result establishes a baseline without a transition.
#[must_use]
pub struct Watch<F, Q> {
    stream: Events<F>,
    initial: Q,
    predicate: Box<dyn Fn(Q) -> bool + Send>,
    matches: bool,
}

impl<F: Record, Q: Record + Copy> Watch<F, Q> {
    fn new(stream: Events<F>, initial: Q, predicate: impl Fn(Q) -> bool + Send + 'static) -> Self {
        Self {
            matches: predicate(initial),
            initial,
            stream,
            predicate: Box::new(predicate),
        }
    }

    /// Snapshot at registration. Later updates leave this value intact.
    pub fn initial(&self) -> Q {
        self.initial
    }

    /// Position through which this watch has consumed changes.
    pub fn cursor(&self) -> ReactionCursor {
        self.stream.cursor()
    }

    /// Await the next entry or exit. Each retained change is evaluated
    /// separately, even if the predicate already changed back. On
    /// [Changed](Error::Changed), reopen to recover a snapshot. A new
    /// snapshot cannot reconstruct missed transitions.
    pub async fn next(&mut self) -> Result<Transition<F, Q>, Error> {
        loop {
            let (fact, value) = self.stream.receive(Q::decode).await?;
            let entered = (self.predicate)(value);
            if entered != self.matches {
                self.matches = entered;
                return Ok(Transition {
                    fact,
                    value,
                    entered,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::tests::{remaining::Quantity, sale::Sale};

    const OPEN: ReactionCursor = ReactionCursor {
        world: 17,
        session: 1 << 60,
        id: 1 << 60,
        position: u64::MAX,
    };

    fn header(position: u64, call: u64) -> Vec<u8> {
        [position.to_le_bytes(), call.to_le_bytes()].concat()
    }

    #[test]
    fn snapshot_and_filtered_wakes_do_not_create_facts() {
        let mut cursor = OPEN;
        let mut initial = header(0, 0);
        let state = Quantity { units: i64::MAX };
        abi::append(&mut initial, state).unwrap();
        assert_eq!(
            decode_row::<Sale, _>(&mut cursor, &initial, Quantity::decode),
            Some(Delivery::Initial(state))
        );
        assert_eq!(cursor.position, 0);
        assert_eq!(
            decode_row::<Sale, _>(&mut cursor, &header(2, 0), Quantity::decode),
            Some(Delivery::OtherKey)
        );
        assert_eq!(cursor.position, 2);
        let mut row = header(4, u64::MAX);
        let value = Sale { quantity: 5 };
        abi::append(&mut row, value).unwrap();
        let next = ReactionCursor {
            position: 4,
            ..OPEN
        };
        let fact = Fact {
            cursor: next,
            call_id: u64::MAX,
            value,
        };
        let mut plain = OPEN;
        assert_eq!(
            decode_row::<Sale, _>(&mut plain, &header(2, 0), empty),
            Some(Delivery::Initial(()))
        );
        assert_eq!(
            decode_row(&mut plain, &row, empty),
            Some(Delivery::Update(fact, ()))
        );
        abi::append(&mut row, state).unwrap();
        assert_eq!(
            decode_row(&mut cursor, &row, Quantity::decode),
            Some(Delivery::Update(fact, state))
        );
        assert_eq!(cursor, next);
    }

    #[test]
    fn malformed_or_replayed_deliveries_never_advance_the_cursor() {
        let mut row = header(9, 1);
        abi::append(&mut row, Sale { quantity: 1 }).unwrap();
        abi::append(&mut row, Quantity { units: 3 }).unwrap();
        let reject = |position, reply: &[u8]| {
            let mut cursor = ReactionCursor { position, ..OPEN };
            assert!(decode_row::<Sale, _>(&mut cursor, reply, Quantity::decode).is_none());
            assert_eq!(cursor.position, position);
        };
        reject(u64::MAX, &row);
        reject(9, &row);
        reject(10, &row);
        reject(8, &header(u64::MAX, 0));
        reject(8, &header(8, 0));
        reject(u64::MAX, &header(9, 0));
        for end in 0..row.len() {
            reject(8, &row[..end]);
        }
        row.push(0);
        reject(8, &row);
        row.pop();
        row[8..16].fill(0);
        reject(8, &row);
    }
}
