use super::*;
use crate::{
    INAPI_COMBAT_ANSWER, INAPI_COMBAT_CANCEL, INAPI_COMBAT_KEY, INAPI_COMBAT_REACTIONS,
    INAPI_COMBAT_STATUS,
};

/// Guest transport only. Pass an encoded [`ReactionTicket`] and deliver
/// one terminal [`ReactionStatus`] or error using [`encode`].
pub const INAPI_COMBAT_WAIT: u32 = 40;

/// Combat queries and answers for the calling mod.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Combat(Client);

#[cfg(not(target_arch = "wasm32"))]
impl Game {
    /// Access combat without assuming which character the player controls.
    pub fn combat(self) -> Combat {
        Combat(self.0)
    }
}

pub const COST_UNKNOWN: u8 = 0;
pub const COST_REACTION: u8 = 1;
pub const COST_UNSUPPORTED: u8 = 2;

pub const ANSWER_ALLOWED: u8 = 0;
pub const ANSWER_UNAVAILABLE: u8 = 1;
pub const ANSWER_UNKNOWN_ACTION: u8 = 2;
pub const ANSWER_UNKNOWN_COST: u8 = 3;
pub const ANSWER_UNSUPPORTED_RESOURCE: u8 = 4;
pub const ANSWER_INSUFFICIENT: u8 = 5;

/// Why InAPI cannot submit this particular answer. None means allowed.
pub fn answer_reason_name(reason: u8) -> Option<&'static str> {
    Some(match reason {
        ANSWER_ALLOWED => return None,
        ANSWER_UNAVAILABLE => "Unavailable",
        ANSWER_UNKNOWN_ACTION => "UnknownAction",
        ANSWER_UNKNOWN_COST => "UnknownCost",
        ANSWER_UNSUPPORTED_RESOURCE => "UnsupportedResource",
        ANSWER_INSUFFICIENT => "Insufficient",
        _ => "Invalid",
    })
}

pub(super) fn identifier(bytes: &[u8; 128]) -> Option<&str> {
    let end = bytes.iter().position(|&b| b == 0)?;
    let (name, padding) = bytes.split_at(end);
    if !name.iter().all(u8::is_ascii_graphic) || padding.iter().any(|&b| b != 0) {
        return None;
    }
    std::str::from_utf8(name).ok()
}

crate::__gatekit_record! {
    /// One manual Opportunity Attack. UUIDs use canonical byte order.
    ReactionOffer {
        world: u64,
        session: u64,
        /// Opaque identity of the question. Its option can change while it is open.
        question: u64,
        /// Opaque identity of the Opportunity Attack option on this question.
        option: u64,
        /// Local user responsible for answering.
        player: u32,
        combat: [u8; 16],
        /// Server interrupt event UUID.
        event: [u8; 16],
        /// Character who can spend a Reaction Point.
        reactor: [u8; 16],
        /// Character whose movement provoked the attack.
        provoker: [u8; 16],
        /// Game availability. Check the answer reasons separately.
        available: u8,
        /// Wire value. Use [ReactionOffer::reaction_cost] to distinguish unknown from free.
        cost: u32,
        /// Current server balance in Reaction Points.
        points: u32,
        /// Interrupt identifier from the current option, NUL-padded ASCII.
        definition: [u8; 128],
        /// Applicable action, NUL-padded ASCII or all zeros if unknown.
        action: [u8; 128],
        /// [COST_UNKNOWN], [COST_REACTION] or [COST_UNSUPPORTED].
        cost_state: u8,
        /// [ANSWER_ALLOWED] or a reason from [answer_reason_name].
        accept_reason: u8,
        /// [ANSWER_ALLOWED] or [ANSWER_UNAVAILABLE].
        decline_reason: u8,
    }
}

impl ReactionOffer {
    /// Identifier of the Interrupt definition.
    pub fn definition_name(&self) -> &str {
        identifier(&self.definition).unwrap_or_default()
    }

    /// Expected action, if known before answering.
    pub fn action_name(&self) -> Option<&str> {
        identifier(&self.action).filter(|s| !s.is_empty())
    }

    /// Known price in Reaction Points, including zero for a free action.
    pub fn reaction_cost(&self) -> Option<u32> {
        (self.cost_state == COST_REACTION).then_some(self.cost)
    }

    /// Cost classification used by the developer console.
    pub fn cost_state_name(&self) -> &'static str {
        match self.cost_state {
            COST_UNKNOWN => "Unknown",
            COST_REACTION => "ReactionPoints",
            COST_UNSUPPORTED => "UnsupportedResource",
            _ => "Invalid",
        }
    }

    /// Check the offer's shape. Host revalidates the actual option during dispatch.
    pub fn valid(&self) -> bool {
        self.request(ACCEPT).valid()
            && self.player != 0
            && [self.combat, self.event, self.reactor, self.provoker]
                .iter()
                .all(|id| *id != [0; 16])
            && self.reactor != self.provoker
            && self.available <= 1
            && !self.definition_name().is_empty()
            && identifier(&self.action).is_some()
            && matches!(self.decline_reason, ANSWER_ALLOWED | ANSWER_UNAVAILABLE)
            && matches!(
                self.cost_state,
                COST_UNKNOWN | COST_REACTION | COST_UNSUPPORTED
            )
            && (self.cost_state == COST_REACTION || self.cost == 0)
            && match self.accept_reason {
                ANSWER_ALLOWED => {
                    self.available == 1
                        && self.action_name().is_some()
                        && self.reaction_cost().is_some_and(|cost| cost <= self.points)
                }
                ANSWER_UNAVAILABLE => true,
                ANSWER_UNKNOWN_ACTION => self.action_name().is_none(),
                ANSWER_UNKNOWN_COST => self.cost_state == COST_UNKNOWN,
                ANSWER_UNSUPPORTED_RESOURCE => self.cost_state == COST_UNSUPPORTED,
                ANSWER_INSUFFICIENT => self.reaction_cost().is_some_and(|cost| cost > self.points),
                _ => false,
            }
    }

    fn request(self, decision: u8) -> ReactionRequest {
        ReactionRequest {
            world: self.world,
            session: self.session,
            question: self.question,
            option: self.option,
            decision,
        }
    }
}

/// A saved choice bound to its original mod. Keep it for repeat delivery
/// together with its [ReactionKey]. The offer may expire at any time.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub struct Reaction {
    client: Client,
    offer: ReactionOffer,
}

#[cfg(not(target_arch = "wasm32"))]
impl std::ops::Deref for Reaction {
    type Target = ReactionOffer;
    fn deref(&self) -> &Self::Target {
        &self.offer
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl std::fmt::Debug for Reaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.offer.fmt(f)
    }
}

pub const ACCEPT: u8 = 1;
pub const DECLINE: u8 = 2;

crate::__gatekit_record! {
    /// Explicit choice and requested answer. Both answers use the same identity.
    ReactionRequest { world: u64, session: u64, question: u64, option: u64, decision: u8 }
}

impl ReactionRequest {
    /// Check the identity fields and decision code. Host checks the current offer.
    pub fn valid(&self) -> bool {
        self.world != 0
            && self.session != 0
            && self.question != 0
            && self.option != 0
            && matches!(self.decision, ACCEPT | DECLINE)
    }

    /// Encode the complete repeatable delivery in ABI order.
    pub fn encode_with(&self, key: ReactionKey, bytes: &mut [u8]) -> Option<()> {
        let (choice, reservation) = bytes.split_at_mut_checked(Self::SIZE)?;
        self.encode(choice)?;
        key.encode(reservation)
    }

    /// Decode the choice and reservation. Host checks both before use.
    pub fn decode_with(bytes: &[u8]) -> Option<(Self, ReactionKey)> {
        let (choice, reservation) = bytes.split_at_checked(Self::SIZE)?;
        Some((Self::decode(choice)?, ReactionKey::decode(reservation)?))
    }
}

reference!(
    ReactionKey,
    "Reservation for one answer by this caller in this world.",
    "keep the key with the exact offer and answer"
);
reference!(
    ReactionTicket,
    "Host accepted this answer. Use `game.combat().status(ticket)` for its outcome.",
    "keep the ticket for game.combat().status(ticket)"
);

pub const REACTION_QUEUED: u8 = 1;
pub const REACTION_PENDING: u8 = 2;
pub const REACTION_CONFIRMED: u8 = 3;
pub const REACTION_REJECTED: u8 = 4;
pub const REACTION_UNKNOWN_COMPLETION: u8 = 6;
pub const REACTION_CANCELLED: u8 = 7;

crate::__gatekit_record! {
    /// Evidence for a single answer. See [REACTION_STATUS] for the meaning of each state.
    ReactionStatus {
        /// A REACTION_* state.
        state: u8,
        /// Number of engine submissions, 0 or 1.
        dispatched: u8,
        /// Requested decision, [ACCEPT] or [DECLINE].
        decision: u8,
        /// Manual use observed. This and the next four fields use [UNKNOWN], [NO] and [YES].
        manual: u8,
        /// The original question was resolved.
        resolved: u8,
        /// Combat continued.
        resumed: u8,
        /// The matching attack was observed.
        attack: u8,
        /// [NO] means a miss. [UNKNOWN] also covers no attack.
        hit: u8,
        /// Zero or the error code returned by [ReactionStatus::reason].
        reason: u8,
        /// 1 if both Reaction Point observations are known.
        cost_known: u8,
        before: u32,
        after: u32,
        /// Positive Story action ID for the matching attack, zero otherwise.
        attack_id: i32,
        /// Microseconds from acceptance to dispatch. Zero means absent.
        dispatch_micros: u64,
        /// Microseconds from acceptance to completion. Zero means absent.
        completion_micros: u64,
        /// Expected debit on acceptance. Always zero on decline.
        expected_cost: u32,
        /// Matching action observed in Story, NUL-padded ASCII or all zeros.
        actual_action: [u8; 128],
    }
}

impl ReactionStatus {
    /// Observed action, independent of the action predicted in the offer.
    pub fn actual_action_name(&self) -> Option<&str> {
        identifier(&self.actual_action).filter(|s| !s.is_empty())
    }

    /// Name displayed by the developer console.
    pub fn state_name(&self) -> &'static str {
        match self.state {
            REACTION_QUEUED => "Queued",
            REACTION_PENDING => "Pending",
            REACTION_CONFIRMED => "Confirmed",
            REACTION_REJECTED => "Rejected",
            REACTION_UNKNOWN_COMPLETION => "UnknownCompletion",
            REACTION_CANCELLED => "Cancelled",
            _ => "Invalid",
        }
    }

    /// A known reason for failure, if any.
    pub fn reason(&self) -> Option<Error> {
        Error::from_status(self.reason)
    }

    /// Check wire invariants. A confirmed attack can miss.
    pub fn valid(&self) -> bool {
        let sent = self.dispatched == 1;
        let signals = [
            self.manual,
            self.resolved,
            self.resumed,
            self.attack,
            self.hit,
        ];
        self.dispatched == u8::from(self.dispatch_micros != 0)
            && (self.completion_micros == 0 || self.completion_micros >= self.dispatch_micros)
            && matches!(self.decision, ACCEPT | DECLINE)
            && (self.reason == 0 || self.reason().is_some())
            && self.cost_known <= 1
            && (self.decision == ACCEPT || self.expected_cost == 0)
            && signals.iter().all(|&flag| flag <= YES)
            && match self.attack {
                YES => {
                    self.manual == YES && self.attack_id > 0 && self.actual_action_name().is_some()
                }
                _ => self.hit == UNKNOWN && self.attack_id == 0 && self.actual_action == [0; 128],
            }
            && (sent || (self.cost_known == 0 && signals == [UNKNOWN; 5]))
            && match self.state {
                REACTION_QUEUED => !sent && self.completion_micros == 0,
                REACTION_PENDING => sent && self.completion_micros == 0,
                REACTION_UNKNOWN_COMPLETION => sent,
                REACTION_REJECTED | REACTION_CANCELLED => true,
                REACTION_CONFIRMED => {
                    sent && self.reason == 0
                        && self.completion_micros != 0
                        && self.resolved == YES
                        && self.resumed == YES
                        && self.cost_known == 1
                        && if self.decision == ACCEPT {
                            self.manual == YES
                                && self.attack == YES
                                && self.hit != UNKNOWN
                                && self.before.checked_sub(self.after) == Some(self.expected_cost)
                        } else {
                            self.manual == NO && self.attack == NO && self.before == self.after
                        }
                }
                _ => false,
            }
    }
}

impl Reply for ReactionStatus {
    fn valid(&self) -> bool {
        ReactionStatus::valid(self)
    }
}

#[doc(hidden)]
pub const REACTIONS_SIZE: usize = 1 + size_of::<u32>() + ReactionOffer::SIZE;

#[doc(hidden)]
pub fn encode_reactions(result: Result<Option<ReactionOffer>, Error>) -> Vec<u8> {
    match result {
        Err(error) => vec![error as u8],
        Ok(None) => vec![0; 5],
        Ok(Some(offer)) => {
            let mut bytes = vec![0; REACTIONS_SIZE];
            bytes[1..5].copy_from_slice(&1u32.to_le_bytes());
            if !offer.valid() || offer.encode(&mut bytes[5..]).is_none() {
                return vec![Error::Unavailable as u8];
            }
            bytes
        }
    }
}

fn decode_reactions(bytes: &[u8]) -> Result<Option<ReactionOffer>, Error> {
    match payload(bytes)? {
        [0, 0, 0, 0] => Ok(None),
        [1, 0, 0, 0, row @ ..] => ReactionOffer::decode(row)
            .filter(ReactionOffer::valid)
            .map(Some)
            .ok_or(Error::Unavailable),
        _ => Err(Error::Unavailable),
    }
}

impl ReactionRequest {
    fn prepare_answer(
        &self,
        key: ReactionKey,
    ) -> Result<[u8; ReactionRequest::SIZE + ReactionKey::SIZE], Error> {
        if !self.valid() || !key.valid() {
            return Err(Error::Invalid);
        }
        if (self.world, self.session) != (key.world, key.session) {
            return Err(Error::Stale);
        }
        let mut input = [0; ReactionRequest::SIZE + ReactionKey::SIZE];
        self.encode_with(key, &mut input).ok_or(Error::Invalid)?;
        Ok(input)
    }

    fn accepted(&self, ticket: ReactionTicket) -> Result<ReactionTicket, Error> {
        ((ticket.world, ticket.session) == (self.world, self.session))
            .then_some(ticket)
            .ok_or(Error::Unavailable)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Reaction {
    fn submit(&self, key: ReactionKey, decision: u8) -> Result<ReactionTicket, Error> {
        let request = self.request(decision);
        let input = request.prepare_answer(key)?;
        request.accepted(read(self.client, INAPI_COMBAT_ANSWER, &input)?)
    }

    /// Accept this Opportunity Attack as a fresh Fair request. This reserves
    /// a new key. Use [Self::accept_with] for repeatable delivery.
    pub fn accept(&self) -> Result<ReactionTicket, Error> {
        self.accept_with(Combat(self.client).key()?)
    }

    /// Decline this Opportunity Attack as a fresh Fair request. This reserves
    /// a new key. Use [Self::decline_with] for repeatable delivery.
    pub fn decline(&self) -> Result<ReactionTicket, Error> {
        self.decline_with(Combat(self.client).key()?)
    }
}

macro_rules! platform {
    () => { concat!("Native Windows x64, Steam ", reference_build!(), ", Vulkan or DX11. One local player offline after WORLD_ENTER returns.") };
}

macro_rules! errors {
    () => { "NoWorld means no active world. Unavailable means the source or reply could not be verified. Stale means the original identity or reservation is no longer valid. Invalid means malformed input. Busy indicates a competing operation. Capacity means Host cannot retain another request." };
}

query! {
    @emit REACTIONS, Combat::reactions(&self) -> Vec<Reaction> {
        let mut buffer = [0; REACTIONS_SIZE];
        let offer = decode_reactions(request(self.0, INAPI_COMBAT_REACTIONS, &[], &mut buffer)?)?;
        Ok(offer.into_iter().map(|offer| Reaction {client: self.0, offer}).collect())
    }
    "inapi.combat.reactions", "query", &[], ReactionOffer as "Reactions",
    "Find the local player's current manual Opportunity Attack question.",
    r#"let offers = game.combat().reactions()?;
for offer in offers {
    client.log(&format!("{} action={:?} price={:?} ({}) balance={} accept={} decline={}",
        offer.definition_name(), offer.action_name(), offer.reaction_cost(),
        offer.cost_state_name(), offer.points, offer.accept_reason, offer.decline_reason));
}"#,
    platform!(),
    concat!(
        "Enable Ask for Opportunity Attack. The game must offer the attack as another character leaves reach. Automatic use and disabled reactions do not create a manual choice. ",
        "Use an armed character. Confirmation covers one main-hand attack against the provoker."
    ),
    concat!(
        "An empty list means no current offer. Each row identifies the player, combat, server event, reactor, provoker and Interrupt definition. The applicable action can be unknown. ",
        "Use reaction_cost() for the price and points for the server balance. In JSON, cost_state is ReactionPoints for a known cost including zero. Unknown and UnsupportedResource give null cost. ",
        "Game availability is separate from can_accept and can_decline. Inspect accept_reason and decline_reason independently. Zero in Rust or null in JSON means allowed. Decline can remain possible with an unknown price. ",
        "Server and UI observations are independent. Keep the original offer. In JSON save its choice object with world and decimal strings for session, question and option."
    ),
    concat!(errors!(), " Ambiguous means there is no unique choice. Changed means the samples disagree."),
    "inapi.combat.reactions []",
    guest: Vec<guest::Reaction<T>> {
        let offer = decode_reactions(&self.0.request(INAPI_COMBAT_REACTIONS, &[]).await?)?;
        Ok(offer.into_iter().map(|offer| guest::Reaction { client: self.0, offer }).collect())
    },
    script: r#"let offers = game.combat().reactions().await?;
emit(format!("offers={}", offers.len()));
for offer in offers {
    emit(format!("{} {:?} cost={:?} points={} accept={} decline={}",
        offer.definition_name(), offer.action_name(), offer.reaction_cost(),
        offer.points, offer.accept_reason, offer.decline_reason));
}"#
}

query! {
    @emit REACTION_KEY, Combat::key(&self) -> ReactionKey {
        read(self.0, INAPI_COMBAT_KEY, &[])
    }
    "inapi.combat.key", "reserve", &[], ReactionKey,
    "Reserve a retry key for one Fair answer without sending it.",
    "let key = game.combat().key()?;",
    platform!(),
    "Reserve once before delivery. Keep the key together with the exact offer and decision.",
    concat!(
        "JSON uses world and decimal strings for session and id. Host retains up to 128 unused reservations and 128 tickets. Discard keys and tickets when the world or Host session changes. An evicted key cannot recover a previous reply. ",
        "To recover from another task in this session, pass the saved ReactionRequest { world, session, question, option, decision } and key to game.combat().answer(request, key).await?. Use the original ACCEPT or DECLINE. An unused key can still submit an answer."
    ),
    errors!(),
    "inapi.combat.key []",
    guest: ReactionKey {
        decode(&self.0.request(INAPI_COMBAT_KEY, &[]).await?)
    },
    script: r#"let key = game.combat().key().await?;
emit(format!("{key:?}"));"#
}

macro_rules! answer {
    ($descriptor:ident, $method:ident, $decision:ident, $reason:ident, $verb:literal, $summary:literal) => {
        query! {
            @emit $descriptor, Reaction::$method(&self, key: ReactionKey) -> ReactionTicket {
                self.submit(key, $decision)
            }
            concat!("inapi.combat.", $verb), "Fair", &["choice", "key"], ReactionTicket,
            $summary,
            concat!(r#"let answer = |event: [u8; 16], option: u64| {
    let combat = game.combat();
    let offers = combat.reactions()?;
    let [offer] = offers.as_slice() else {
        return Err(gatekit_sdk::inapi::Error::Ambiguous);
    };
    if offer.event != event || offer.option != option {
        return Err(gatekit_sdk::inapi::Error::Stale);
    }
    if offer."#, stringify!($reason), r#" != gatekit_sdk::inapi::ANSWER_ALLOWED {
        return Err(gatekit_sdk::inapi::Error::Unavailable);
    }
    let key = combat.key()?;
    let offer = *offer;
    // Keep this closure to repeat the same delivery if its reply is lost.
    let deliver = move || offer."#, stringify!($method), r#"(key);
    let reply = deliver();
    Ok((deliver, reply))
};
let check = |ticket| game.combat().status(ticket);"#),
            platform!(),
            "Pass the original choice from inapi.combat.reactions and the key from inapi.combat.key. Host rechecks the world, combat, player, question, option and definition before dispatch. A compound question is unsupported.",
            concat!(
                "Host acceptance returns a ticket for inapi.combat.status. The game applies its normal rules. ",
                "Keep the key and choice before calling. Repeat only this same delivery after a lost reply. While retained, the same answer returns the same ticket without another submission. ",
                "From another task use combat.answer(request, key).await? with the saved ReactionRequest. See inapi.combat.key. Await combat.wait(ticket) for the outcome independently of Ended."
            ),
            concat!(errors!(), " Ambiguous means no unique choice. NotControlled means lost authority. Conflict means a competing answer or a bound key reused with a different choice or decision. No error proves a prior request failed."),
            concat!("inapi.combat.", $verb, r#" [{"world":1,"session":"9007199254740993","question":"1","option":"2"},{"world":1,"session":"9007199254740993","id":"1"}]"#),
            guest: ReactionTicket {
                if $decision == ACCEPT && self.reaction_cost().is_none() {
                    return Err(Error::Unavailable);
                }
                guest::Combat(self.client).answer(self.request($decision), key).await
            },
            script: concat!(
                r#"let hero = game.party().controlled().await?;
let combat = game.combat();
let mut stream = combat.subscribe().await?;
let mut update = stream.initial();
let offer = loop {
    emit(format!("{} {}", update.cursor.position, update.event.name()));
    match update.event {
        ReactionEvent::Gap(_) => return Err("Lost reaction history".into()),
        ReactionEvent::Ended(_) => return Err("Question ended".into()),
        _ => {}
    }
    if let Some(row) = stream.current()? {
        emit(format!("question={} option={} {} {:?} price={:?} points={}",
            row.question, row.option, row.definition_name(), row.action_name(),
            row.reaction_cost(), row.points));
        if row.world != hero.world || row.reactor != hero.uuid || row.player != hero.player {
            return Err("Unexpected reactor".into());
        }
        if row.definition_name() != "Interrupt_AttackOfOpportunity" {
            return Err("Unexpected interrupt".into());
        }
        if row.available == 1 && row."#, stringify!($reason), r#" == ANSWER_ALLOWED
            && row.action_name().is_some()
            && row.reaction_cost().is_some_and(|n| n <= 1 && n <= row.points)
        {
            break row;
        }
    }
    update = stream.next().await?;
};
let key = combat.key().await?;
emit(format!(""#, $verb, r#" player={} reactor={:032x} provoker={:032x} question={} option={} {key:?}",
    offer.player, u128::from_be_bytes(offer.reactor), u128::from_be_bytes(offer.provoker),
    offer.question, offer.option));
let ticket = offer."#, stringify!($method), r#"(key).await?;
emit(format!("{ticket:?}"));
let result = combat.wait(ticket).await?;
emit(format!("{} dispatched={} action={:?} id={} cost={} known={} {}->{} hit={} resumed={}",
    result.state_name(), result.dispatched, result.actual_action_name(), result.attack_id,
    result.expected_cost, result.cost_known, result.before, result.after, result.hit, result.resumed));
if result.state == REACTION_CONFIRMED {
    if result.attack == YES && result.actual_action_name() != offer.action_name() {
        return Err("Unexpected action".into());
    }
    loop {
        let next = stream.next().await?;
        match next.event {
            ReactionEvent::Ended(old) if old.question == offer.question => {
                emit(format!("Ended {} at {}", old.question, next.cursor.position));
                break;
            }
            ReactionEvent::Changed(row) if row.question == offer.question => {}
            _ => return Err("Cannot establish question end".into()),
        }
    }
}"#
            )
        }
    };
}

answer!(
    REACTION_ACCEPT,
    accept_with,
    ACCEPT,
    accept_reason,
    "accept",
    "Fair. Accept this manual Opportunity Attack if its action and affordable cost are known. A miss can spend Reaction Points."
);
answer!(
    REACTION_DECLINE,
    decline_with,
    DECLINE,
    decline_reason,
    "decline",
    "Fair. Decline this manual Opportunity Attack and let combat continue without spending Reaction Points."
);

#[cfg(feature = "guest")]
impl<T: guest::Transport> guest::Combat<T> {
    /// Deliver a saved Fair answer, including after the original task ended.
    /// Save the entire [`ReactionRequest`] and [`ReactionKey`] before submission.
    /// Never reconstruct a missing field from a later question.
    ///
    /// With an unused key this can submit a new answer. Host checks the
    /// current question, option, permission and price. For a retained key
    /// the original decision recovers its ticket even after the question
    /// closed. Changing a bound decision or choice returns [`Error::Conflict`].
    /// A stale key cannot establish whether the action happened.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, ReactionKey, ReactionRequest, ReactionStatus, guest::{Game, Transport}};
    /// async fn recover(game: Game<impl Transport>, saved: ReactionRequest, key: ReactionKey)
    ///     -> Result<ReactionStatus, Error>
    /// {
    ///     let combat = game.combat();
    ///     let ticket = combat.answer(saved, key).await?;
    ///     combat.wait(ticket).await
    /// }
    /// ```
    pub async fn answer(
        &self,
        request: ReactionRequest,
        key: ReactionKey,
    ) -> Result<ReactionTicket, Error> {
        let input = request.prepare_answer(key)?;
        request.accepted(decode(&self.0.request(INAPI_COMBAT_ANSWER, &input).await?)?)
    }

    async fn observe(&self, op: u32, ticket: ReactionTicket) -> Result<ReactionStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        decode(&guest::request(self.0, op, ticket).await?)
    }

    /// Receive a buffered or future terminal result for this ticket.
    /// A question ending establishes neither acceptance nor an attack.
    /// Check [`ReactionStatus::state_name`] and the recorded evidence.
    /// Ending the task detaches the wait without cancelling the action.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, ReactionStatus, ReactionTicket, guest::{Game, Transport}};
    /// async fn finish(game: Game<impl Transport>, ticket: ReactionTicket) -> Result<ReactionStatus, Error> {
    ///     game.combat().wait(ticket).await
    /// }
    /// ```
    ///
    /// ```compile_fail,E0308
    /// # use gatekit_sdk::inapi::{OpenTicket, guest::{Game, Transport}};
    /// # async fn wrong(game: Game<impl Transport>, ticket: OpenTicket) {
    /// let outcome = game.combat().wait(ticket).await;
    /// # }
    /// ```
    pub async fn wait(&self, ticket: ReactionTicket) -> Result<ReactionStatus, Error> {
        let result = self.observe(INAPI_COMBAT_WAIT, ticket).await?;
        if matches!(result.state, REACTION_QUEUED | REACTION_PENDING) {
            return Err(Error::Unavailable);
        }
        Ok(result)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Combat {
    fn observe(&self, op: u32, ticket: ReactionTicket) -> Result<ReactionStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut input = [0; ReactionTicket::SIZE];
        ticket.encode(&mut input).ok_or(Error::Invalid)?;
        read(self.0, op, &input)
    }
}

query! {
    @emit REACTION_STATUS, Combat::status(&self, ticket: ReactionTicket) -> ReactionStatus {
        self.observe(INAPI_COMBAT_STATUS, ticket)
    }
    "inapi.combat.status", "query", &["ticket"], ReactionStatus,
    "Check the answer or use combat.wait to await its outcome.",
    "let check = |ticket| game.combat().status(ticket);",
    platform!(),
    "Use the ticket returned for the original answer in the same session and world.",
    concat!(
        "Queued means Host accepted the request. Pending means sent. dispatched counts engine submissions. decision records the request. ",
        "Confirmed requires resolution and continuation, such as the provoker's turn ending or a new round. Accept also requires manual use, a matching attack and result for the same action ID and the expected debit. A miss counts. Decline requires no manual use, no attack and an unchanged balance. ",
        "actual_action records the matching Story action. expected_cost is the price on acceptance. Only compare before and after when cost_known is set. JSON reports spent separately and uses null for unknown evidence. Dispatch and completion times are microseconds from acceptance, zero if absent. ",
        "Rejected indicates refusal. Cancelled stops the wait. UnknownCompletion indicates insufficient evidence after dispatch. Never repeat an uncertain action under a fresh key."
    ),
    errors!(),
    r#"inapi.combat.status [{"world":1,"session":"9007199254740993","id":"2"}]"#,
    guest: ReactionStatus {
        self.observe(INAPI_COMBAT_STATUS, ticket).await
    },
    script: r#"// Supply the original ticket from this session.
let ticket = ReactionTicket { world: 1, session: 1, id: 1 };
let status = game.combat().status(ticket).await?;
emit(format!("{status:?}"));"#
}

query! {
    @emit REACTION_CANCEL, Combat::cancel(&self, ticket: ReactionTicket) -> ReactionStatus {
        self.observe(INAPI_COMBAT_CANCEL, ticket)
    }
    "inapi.combat.cancel", "cancel", &["ticket"], ReactionStatus,
    "Cancel the wait for an answer without declining the reaction.",
    "let cancel = |ticket| game.combat().cancel(ticket);",
    platform!(),
    "Use the original ticket in the same session and world.",
    "Returns the ticket status. Check dispatched. Cancellation cannot undo a submitted answer or make a new submission safe.",
    errors!(),
    r#"inapi.combat.cancel [{"world":1,"session":"9007199254740993","id":"2"}]"#,
    guest: ReactionStatus {
        self.observe(INAPI_COMBAT_CANCEL, ticket).await
    },
    script: r#"// Replace all three zeros with the ticket you intend to cancel.
let ticket = ReactionTicket { world: 0, session: 0, id: 0 };
let status = game.combat().cancel(ticket).await?;
emit(format!("{status:?}"));"#
}

mod events;
pub use events::*;

#[cfg(test)]
mod tests {
    use super::*;

    const fn name(id: &[u8]) -> [u8; 128] {
        let mut bytes = [0; 128];
        let mut i = 0;
        while i < id.len() {
            bytes[i] = id[i];
            i += 1;
        }
        bytes
    }

    pub(super) const OFFER: ReactionOffer = ReactionOffer {
        world: u64::MAX,
        session: (1 << 53) + 1,
        question: 1 << 53,
        option: (1 << 53) + 1,
        player: u32::MAX,
        combat: [1; 16],
        event: [2; 16],
        reactor: [3; 16],
        provoker: [4; 16],
        available: 1,
        cost: 1,
        points: 1,
        definition: name(b"Interrupt_AttackOfOpportunity"),
        action: name(b"Target_MainHandAttack"),
        cost_state: COST_REACTION,
        accept_reason: ANSWER_ALLOWED,
        decline_reason: ANSWER_ALLOWED,
    };

    const KEY: ReactionKey = ReactionKey {
        world: OFFER.world,
        session: OFFER.session,
        id: u64::MAX - 1,
    };

    #[test]
    fn player_view_matches_only_the_presented_identities() {
        let both = PlayerView {
            world: OFFER.world,
            session: OFFER.session,
            player: OFFER.player,
            reactor: OFFER.reactor,
            question: OFFER.question,
            option: OFFER.option,
            accept: true,
            decline: true,
        };
        assert!(both.matches(&OFFER));
        let decline = PlayerView {
            accept: false,
            option: 0,
            ..both
        };
        let replaced = ReactionOffer {
            option: OFFER.option - 1,
            ..OFFER
        };
        assert!(!both.matches(&replaced));
        assert!(decline.matches(&replaced));
        for change in [
            |o: &mut ReactionOffer| o.world -= 1,
            |o: &mut ReactionOffer| o.session -= 1,
            |o: &mut ReactionOffer| o.player -= 1,
            |o: &mut ReactionOffer| o.reactor[15] ^= 1,
            |o: &mut ReactionOffer| o.question += 1,
        ] {
            let mut other = OFFER;
            change(&mut other);
            assert!(!both.matches(&other));
            assert!(!decline.matches(&other));
        }
    }

    #[test]
    fn counted_offer_keeps_identity_and_distinguishes_absence_from_failure() {
        let bytes = encode_reactions(Ok(Some(OFFER)));
        assert_eq!(bytes.len(), 373);
        assert_eq!(bytes[..5], [0, 1, 0, 0, 0]);
        assert_eq!(&bytes[37..41], &OFFER.player.to_le_bytes());
        assert_eq!(bytes[41..57], OFFER.combat);
        assert_eq!(bytes[57..73], OFFER.event);
        assert_eq!(bytes[73..89], OFFER.reactor);
        assert_eq!(bytes[89..105], OFFER.provoker);
        assert_eq!(bytes[105..114], [1, 1, 0, 0, 0, 1, 0, 0, 0]);
        assert_eq!(bytes[114..242], OFFER.definition);
        assert_eq!(bytes[242..370], OFFER.action);
        assert_eq!(bytes[370..], [1, 0, 0]);
        assert_eq!(decode_reactions(&bytes), Ok(Some(OFFER)));
        for n in 0..bytes.len() {
            assert_eq!(decode_reactions(&bytes[..n]), Err(Error::Unavailable));
        }
        for error in [
            Error::Unavailable,
            Error::NoWorld,
            Error::Ambiguous,
            Error::Changed,
        ] {
            assert_eq!(decode_reactions(&encode_reactions(Err(error))), Err(error));
        }
        let empty = encode_reactions(Ok(None));
        assert_eq!(empty, [0; 5]);
        assert_eq!(decode_reactions(&empty), Ok(None));
        let mut compound = bytes.clone();
        compound[1] = 2;
        compound.extend_from_slice(&bytes[5..]);
        assert_eq!(decode_reactions(&compound), Err(Error::Unavailable));
        let disabled = ReactionOffer {
            available: 0,
            points: 0,
            accept_reason: ANSWER_UNAVAILABLE,
            ..OFFER
        };
        assert_eq!(
            decode_reactions(&encode_reactions(Ok(Some(disabled)))),
            Ok(Some(disabled))
        );
    }

    #[test]
    fn usable_answers_are_independent_of_game_availability_and_unknown_values() {
        let free = ReactionOffer {
            cost: 0,
            points: 0,
            ..OFFER
        };
        let unknown = ReactionOffer {
            cost_state: COST_UNKNOWN,
            accept_reason: ANSWER_UNKNOWN_COST,
            ..free
        };
        let other = ReactionOffer {
            cost_state: COST_UNSUPPORTED,
            accept_reason: ANSWER_UNSUPPORTED_RESOURCE,
            ..free
        };
        let unresolved = ReactionOffer {
            action: [0; 128],
            accept_reason: ANSWER_UNKNOWN_ACTION,
            ..OFFER
        };
        let expensive = ReactionOffer {
            cost: 3,
            points: 3,
            ..OFFER
        };
        let poor = ReactionOffer {
            points: 2,
            accept_reason: ANSWER_INSUFFICIENT,
            ..expensive
        };
        let no_ui = ReactionOffer {
            accept_reason: ANSWER_UNAVAILABLE,
            decline_reason: ANSWER_UNAVAILABLE,
            ..OFFER
        };
        for offer in [free, unknown, other, unresolved, expensive, poor, no_ui] {
            let reply = encode_reactions(Ok(Some(offer)));
            assert_eq!(decode_reactions(&reply), Ok(Some(offer)));
            assert_eq!(offer.definition_name(), "Interrupt_AttackOfOpportunity");
            assert_eq!(offer.available, 1);
        }
        assert_eq!(free.reaction_cost(), Some(0));
        assert_eq!(unknown.reaction_cost(), None);
        assert_eq!(other.reaction_cost(), None);
        assert_eq!(unresolved.action_name(), None);
        assert_eq!(unresolved.reaction_cost(), Some(1));
        assert_eq!(answer_reason_name(unknown.decline_reason), None);
        assert_eq!(
            answer_reason_name(unknown.accept_reason),
            Some("UnknownCost")
        );
    }

    #[test]
    fn damaged_offer_never_becomes_a_choice() {
        for bad in [
            ReactionOffer { world: 0, ..OFFER },
            ReactionOffer {
                session: 0,
                ..OFFER
            },
            ReactionOffer {
                question: 0,
                ..OFFER
            },
            ReactionOffer { option: 0, ..OFFER },
            ReactionOffer { player: 0, ..OFFER },
            ReactionOffer {
                combat: [0; 16],
                ..OFFER
            },
            ReactionOffer {
                event: [0; 16],
                ..OFFER
            },
            ReactionOffer {
                provoker: OFFER.reactor,
                ..OFFER
            },
            ReactionOffer {
                available: 2,
                ..OFFER
            },
            ReactionOffer {
                cost_state: COST_UNKNOWN,
                ..OFFER
            },
            ReactionOffer {
                cost_state: COST_UNSUPPORTED,
                cost: 0,
                ..OFFER
            },
            ReactionOffer {
                cost_state: 99,
                cost: 0,
                ..OFFER
            },
            ReactionOffer {
                accept_reason: 99,
                ..OFFER
            },
            ReactionOffer {
                decline_reason: ANSWER_UNKNOWN_COST,
                ..OFFER
            },
            ReactionOffer {
                accept_reason: ANSWER_INSUFFICIENT,
                ..OFFER
            },
            ReactionOffer {
                available: 0,
                ..OFFER
            },
            ReactionOffer {
                definition: [0; 128],
                ..OFFER
            },
            ReactionOffer {
                action: [0; 128],
                ..OFFER
            },
            ReactionOffer {
                action: [b'A'; 128],
                ..OFFER
            },
            ReactionOffer {
                action: name(b"Attack\0tail"),
                ..OFFER
            },
            ReactionOffer {
                action: name(b"\xff"),
                ..OFFER
            },
            ReactionOffer { points: 0, ..OFFER },
        ] {
            let mut bytes = encode_reactions(Ok(Some(OFFER)));
            bad.encode(&mut bytes[5..]).unwrap();
            assert_eq!(decode_reactions(&bytes), Err(Error::Unavailable));
            assert_eq!(encode_reactions(Ok(Some(bad))), [Error::Unavailable as u8]);
        }
    }

    #[test]
    fn one_reservation_and_one_explicit_choice_per_answer() {
        let key = encode(Ok(KEY));
        assert_eq!(key.len(), 25);
        assert_eq!(key[1..9], KEY.world.to_le_bytes());
        assert_eq!(key[9..17], KEY.session.to_le_bytes());
        assert_eq!(key[17..], KEY.id.to_le_bytes());
        assert_eq!(decode(&key), Ok(KEY));
        let ticket = ReactionTicket {
            world: KEY.world,
            session: KEY.session,
            id: KEY.id + 1,
        };
        let reply = encode(Ok(ticket));
        assert_eq!(reply.len(), 25);
        assert_eq!(reply[1..17], key[1..17]);
        assert_eq!(reply[17..], ticket.id.to_le_bytes());
        assert_eq!(decode(&reply), Ok(ticket));
        let offer = encode_reactions(Ok(Some(OFFER)));
        let mut raw = [0; 57];
        for decision in [ACCEPT, DECLINE] {
            let request = OFFER.request(decision);
            assert!(request.valid());
            request.encode_with(KEY, &mut raw).unwrap();
            assert_eq!(raw[..32], offer[5..37]);
            assert_eq!(raw[16..24], OFFER.question.to_le_bytes());
            assert_eq!(raw[24..32], OFFER.option.to_le_bytes());
            assert_eq!(raw[32], decision);
            assert_eq!(raw[33..], key[1..]);
            assert_eq!(ReactionRequest::decode_with(&raw), Some((request, KEY)));
        }
        for n in 0..raw.len() {
            assert_eq!(ReactionRequest::decode_with(&raw[..n]), None);
            assert_eq!(OFFER.request(ACCEPT).encode_with(KEY, &mut raw[..n]), None);
        }
        assert_eq!(ReactionRequest::decode_with(&[0; 58]), None);
        assert!(!OFFER.request(0).valid());
        assert!(!OFFER.request(3).valid());
        for start in [1, 9, 17] {
            let mut invalid = key.clone();
            invalid[start..start + 8].fill(0);
            assert_eq!(decode::<ReactionKey>(&invalid), Err(Error::Unavailable));
            assert_eq!(decode::<ReactionTicket>(&invalid), Err(Error::Unavailable));
        }
    }

    // Observations from the paired DX11 miss. Timings are synthetic.
    const MISS: ReactionStatus = ReactionStatus {
        state: REACTION_CONFIRMED,
        dispatched: 1,
        decision: ACCEPT,
        manual: YES,
        resolved: YES,
        resumed: YES,
        attack: YES,
        hit: NO,
        reason: 0,
        cost_known: 1,
        before: 1,
        after: 0,
        attack_id: 1,
        dispatch_micros: 17,
        completion_micros: 42,
        expected_cost: 1,
        actual_action: OFFER.action,
    };

    #[test]
    fn confirmation_is_independent_of_hit_and_requires_exact_cost() {
        let reply = encode(Ok(MISS));
        assert_eq!(reply.len(), 171);
        assert_eq!(reply[..11], [0, 3, 1, 1, 2, 2, 2, 2, 1, 0, 1]);
        assert_eq!(reply[11..15], 1u32.to_le_bytes());
        assert_eq!(reply[15..19], 0u32.to_le_bytes());
        assert_eq!(reply[19..23], 1i32.to_le_bytes());
        assert_eq!(reply[23..31], 17u64.to_le_bytes());
        assert_eq!(reply[31..39], 42u64.to_le_bytes());
        assert_eq!(reply[39..43], 1u32.to_le_bytes());
        assert_eq!(reply[43..], OFFER.action);
        for (hit, expected_cost) in [(NO, 1), (YES, 3), (NO, 0)] {
            let status = ReactionStatus {
                hit,
                expected_cost,
                before: expected_cost,
                ..MISS
            };
            assert_eq!(decode(&encode(Ok(status))), Ok(status));
        }
        let decline = ReactionStatus {
            decision: DECLINE,
            manual: NO,
            attack: NO,
            attack_id: 0,
            hit: UNKNOWN,
            after: 1,
            expected_cost: 0,
            actual_action: [0; 128],
            ..MISS
        };
        assert_eq!(decode(&encode(Ok(decline))), Ok(decline));
        for bad in [
            ReactionStatus {
                hit: UNKNOWN,
                ..MISS
            },
            ReactionStatus {
                expected_cost: 1,
                ..decline
            },
            ReactionStatus {
                actual_action: OFFER.action,
                ..decline
            },
            ReactionStatus {
                actual_action: [0; 128],
                ..MISS
            },
            ReactionStatus {
                expected_cost: 3,
                ..MISS
            },
            ReactionStatus {
                after: 0,
                ..decline
            },
            ReactionStatus { hit: NO, ..decline },
            ReactionStatus {
                manual: YES,
                ..decline
            },
            ReactionStatus {
                decision: ACCEPT,
                ..decline
            },
            ReactionStatus { before: 2, ..MISS },
            ReactionStatus { after: 1, ..MISS },
            ReactionStatus {
                attack_id: 0,
                ..MISS
            },
            ReactionStatus {
                attack_id: -1,
                ..MISS
            },
            ReactionStatus {
                after: u32::MAX,
                ..MISS
            },
            ReactionStatus {
                decision: DECLINE,
                ..MISS
            },
            ReactionStatus {
                reason: Error::Conflict as u8,
                ..MISS
            },
        ] {
            assert_eq!(
                decode::<ReactionStatus>(&encode(Ok(bad))),
                Err(Error::Unavailable)
            );
        }
    }

    #[test]
    fn partial_evidence_cannot_confirm_or_hide_duplicate_dispatch() {
        let bytes = encode(Ok(MISS));
        for n in 0..bytes.len() {
            assert_eq!(
                decode::<ReactionStatus>(&bytes[..n]),
                Err(Error::Unavailable)
            );
        }
        for (at, value) in [
            (1, 5),
            (2, 0),
            (2, 2),
            (3, 0),
            (4, 0),
            (5, 0),
            (6, 0),
            (7, 0),
            (8, 3),
            (9, 255),
            (10, 0),
            (10, 2),
            (23, 0),
            (31, 16),
        ] {
            let mut invalid = bytes.clone();
            invalid[at] = value;
            assert_eq!(decode::<ReactionStatus>(&invalid), Err(Error::Unavailable));
        }
        for state in [
            REACTION_PENDING,
            REACTION_CANCELLED,
            REACTION_UNKNOWN_COMPLETION,
        ] {
            let partial = ReactionStatus {
                state,
                resumed: UNKNOWN,
                completion_micros: 0,
                ..MISS
            };
            assert_eq!(decode(&encode(Ok(partial))), Ok(partial));
            assert!(
                !ReactionStatus {
                    dispatched: 0,
                    dispatch_micros: 0,
                    ..partial
                }
                .valid()
            );
        }
    }

    #[test]
    fn combat_help_covers_both_fair_answers_and_ticket_observation() {
        for op in [
            REACTIONS,
            REACTION_SUBSCRIBE,
            REACTION_NEXT,
            REACTION_UNSUBSCRIBE,
            REACTION_KEY,
            REACTION_ACCEPT,
            REACTION_DECLINE,
            REACTION_STATUS,
            REACTION_CANCEL,
        ] {
            assert_eq!(
                OPERATIONS
                    .iter()
                    .filter(|item| item.name == op.name)
                    .count(),
                1
            );
            assert!(op.console_example.starts_with(op.name));
            assert!(op.name.starts_with("inapi.combat."));
            let script = op.script.unwrap();
            assert!(script.contains(&format!(".{}(", op.script_method.unwrap())));
            if op.kind != "Fair" {
                assert!(!script.contains("accept_with(") && !script.contains("decline_with("));
            }
        }
        for op in [REACTION_ACCEPT, REACTION_DECLINE] {
            assert_eq!(op.kind, "Fair");
            assert_eq!(op.parameters, ["choice", "key"]);
            assert!(op.example.contains("offer.option"));
        }
        assert!(REACTION_STATUS.result.contains("UnknownCompletion"));
        assert!(REACTION_KEY.result.contains("answer(request, key)"));
    }

    #[cfg(feature = "guest")]
    #[test]
    fn guest_rejects_unknown_cost_and_invalid_recovery_before_transport() {
        use std::{
            pin::pin,
            task::{Context, Poll, Waker},
        };

        #[derive(Clone, Copy)]
        struct NoRequests;
        impl guest::Transport for NoRequests {
            async fn request(self, op: u32, _: &[u8]) -> Result<Vec<u8>, Error> {
                panic!("Unexpected request {op}");
            }
        }

        let offer = guest::Reaction {
            client: NoRequests,
            offer: ReactionOffer {
                cost_state: COST_UNKNOWN,
                cost: 0,
                accept_reason: ANSWER_UNKNOWN_COST,
                ..OFFER
            },
        };
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(
            pin!(offer.accept_with(KEY)).poll(&mut cx),
            Poll::Ready(Err(Error::Unavailable))
        );
        let combat = guest::Game(NoRequests).combat();
        for (request, key, error) in [
            (OFFER.request(0), KEY, Error::Invalid),
            (
                OFFER.request(ACCEPT),
                ReactionKey { id: 0, ..KEY },
                Error::Invalid,
            ),
            (
                OFFER.request(DECLINE),
                ReactionKey {
                    session: KEY.session - 1,
                    ..KEY
                },
                Error::Stale,
            ),
        ] {
            assert_eq!(
                pin!(combat.answer(request, key)).poll(&mut cx),
                Poll::Ready(Err(error))
            );
        }
    }
}
