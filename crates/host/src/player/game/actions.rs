//! The task owns the receiver. Dropping it detaches from game actions.
//! Virtual input has its own task-scoped lifetime.
use super::*;
use gatekit_sdk::{
    inapi::{
        ActivationRequest, ActivationTicket, INAPI_COMBAT_WAIT, INAPI_OPEN_WAIT, INAPI_UI_WAIT,
        OpenRequest, OpenTicket, ReactionRequest, ReactionTicket,
    },
    services::Record,
};

pub(super) struct Pending(pub(super) Box<dyn FnMut() -> Option<(Instant, Resume)> + Send>);

impl Pending {
    fn new<T: Record + Send + 'static>(key: u32, mut watch: inapi::notice::Watch<T>) -> Self {
        Self(Box::new(move || {
            let (published, result) = watch.take_timed()?;
            Some((published, reply(key, encode(result))))
        }))
    }

    pub(super) fn take(&mut self) -> Option<(Instant, Resume)> {
        self.0()
    }
}

impl Game {
    pub(super) fn wait_ui(&mut self, bytes: &[u8], wake: &Wake) -> Option<Vec<u8>> {
        use sdk::inapi::{UiQuery, encode_ui};
        let Some(query) = UiQuery::decode(bytes) else {
            return Some(vec![Error::Invalid as u8]);
        };
        let mut watch = match inapi::ui::submit(query.clone(), Some(wake.clone())) {
            Ok(watch) => watch,
            Err(error) => return Some(encode_ui(&query, Err(error))),
        };
        self.cost.waits += 1;
        if let Some(result) = watch.take() {
            return Some(encode_ui(&query, result));
        }
        self.action = Some(Pending(Box::new(move || {
            let (published, result) = watch.take_timed()?;
            Some((published, reply(sdk::INAPI_UI, encode_ui(&query, result))))
        })));
        self.event = "AwaitUi".into();
        None
    }

    pub(super) fn invoke(&mut self, key: u32, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let query = inapi::Query::for_request(key, bytes.len())
            .filter(|q| q.input == bytes.len())
            .ok_or("Invalid script operation or payload")?;
        let submitted = matches!(
            key,
            sdk::INAPI_CHARACTER_OPEN
                | sdk::INAPI_CHARACTER_OPEN_WITH
                | sdk::INAPI_COMBAT_ANSWER
                | sdk::INAPI_UI_ACTIVATE
        );
        let world = match key {
            sdk::INAPI_UI_ACTIVATE => {
                let (request, _) =
                    ActivationRequest::decode_with(bytes).ok_or("Invalid activation")?;
                request.actor.world
            }
            sdk::INAPI_UI_STATUS | sdk::INAPI_UI_CANCEL => {
                ActivationTicket::decode(bytes)
                    .ok_or("Invalid activation ticket")?
                    .world
            }
            sdk::INAPI_CHARACTER_OPEN | sdk::INAPI_CHARACTER_OPEN_WITH => {
                OpenRequest::decode(&bytes[..OpenRequest::SIZE])
                    .ok_or("Invalid Open")?
                    .actor
                    .world
            }
            sdk::INAPI_OPEN_STATUS | sdk::INAPI_OPEN_CANCEL => {
                OpenTicket::decode(bytes).ok_or("Invalid ticket")?.world
            }
            sdk::INAPI_COMBAT_ANSWER => {
                let (answer, _) = ReactionRequest::decode_with(bytes).ok_or("Invalid answer")?;
                answer.world
            }
            sdk::INAPI_COMBAT_STATUS | sdk::INAPI_COMBAT_CANCEL => {
                ReactionTicket::decode(bytes)
                    .ok_or("Invalid reaction ticket")?
                    .world
            }
            _ => self.world,
        };
        if world != self.world {
            let mut data = vec![0; query.output];
            data[0] = Error::Stale as u8;
            return Ok(data);
        }
        let start = Instant::now();
        let data = (query.invoke)(&self.action_owner, bytes).ok_or("Invalid InAPI payload")?;
        let cost = &mut self.cost;
        if submitted {
            cost.submissions += 1;
            cost.submit_ns += start.elapsed().as_nanos() as u64;
        } else {
            cost.reads += 1;
            cost.read_ns += start.elapsed().as_nanos() as u64;
        }
        Ok(data)
    }

    pub(super) fn wait_action(&mut self, key: u32, bytes: &[u8], wake: &Wake) -> Option<Vec<u8>> {
        // Validate each ticket with its own codec. Enrollment also observes
        // an outcome published before the guest requested its wait.
        let world = self.world;
        match key {
            INAPI_UI_WAIT => self.wait(
                key,
                ticket(
                    ActivationTicket::decode(bytes).filter(ActivationTicket::valid),
                    world,
                    |t| t.world,
                    |t| inapi::activation::watch(t, wake, &self.action_owner),
                ),
            ),
            INAPI_OPEN_WAIT => self.wait(
                key,
                ticket(
                    OpenTicket::decode(bytes).filter(OpenTicket::valid),
                    world,
                    |t| t.world,
                    |t| inapi::opening::watch(t, wake, &self.action_owner),
                ),
            ),
            INAPI_COMBAT_WAIT => self.wait(
                key,
                ticket(
                    ReactionTicket::decode(bytes).filter(ReactionTicket::valid),
                    world,
                    |t| t.world,
                    |t| inapi::reaction::watch(t, wake, &self.action_owner),
                ),
            ),
            _ => unreachable!("only action wait opcodes are routed here"),
        }
    }

    pub(in super::super) fn wait<T: Record + Send + 'static>(
        &mut self,
        key: u32,
        watch: Result<inapi::notice::Watch<T>, Error>,
    ) -> Option<Vec<u8>> {
        let mut watch = match watch {
            Ok(watch) => watch,
            Err(error) => return Some(encode::<T>(Err(error))),
        };
        self.cost.waits += 1;
        // Already published results consume the current burst. A parked
        // receiver is resumed only by publication or world retirement.
        if let Some(result) = watch.take() {
            return Some(encode(result));
        }
        self.action = Some(Pending::new(key, watch));
        self.event = "AwaitAction".into();
        None
    }
}

fn ticket<T, R>(
    decoded: Option<T>,
    world: u64,
    scope: impl FnOnce(&T) -> u64,
    watch: impl FnOnce(T) -> Result<R, Error>,
) -> Result<R, Error> {
    let ticket = decoded.ok_or(Error::Invalid)?;
    if scope(&ticket) != world {
        return Err(Error::Stale);
    }
    watch(ticket)
}
