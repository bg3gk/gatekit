use super::*;
use crate::{
    INAPI_CHARACTER_OPEN, INAPI_CHARACTER_OPEN_WITH, INAPI_OPEN_CANCEL, INAPI_OPEN_KEY,
    INAPI_OPEN_STATUS,
};

/// Guest transport only. Pass an encoded [`OpenTicket`] and deliver one
/// terminal [`OpenStatus`] or error using [`encode`]. No native ABI read.
pub const INAPI_OPEN_WAIT: u32 = 39;

crate::__gatekit_record! {
    /// A Host reservation for one intent. Keep the complete key, actor,
    /// player and container before calling `hero.open_with(container, key)`.
    #[must_use = "pass the reserved key to hero.open_with(container, key)"]
    OpenKey { world: u64, session: u64, id: u64 }
}

impl OpenKey {
    /// Check shape only. Host verifies identity, ownership and retention.
    pub fn valid(&self) -> bool {
        self.world != 0 && self.session != 0 && self.id != 0
    }
}

impl Reply for OpenKey {
    fn valid(&self) -> bool {
        OpenKey::valid(self)
    }
}

/// One explicit choice from a controlled character and a nearby search.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpenRequest {
    pub actor: Target,
    pub player: u32,
    pub container: Target,
}

impl OpenRequest {
    pub const SIZE: usize = Target::SIZE * 2 + size_of::<u32>();

    /// Check input shape only. Host must revalidate both identities in the live world.
    pub fn validate(&self) -> Result<(), Error> {
        if self.actor.world != self.container.world {
            return Err(Error::Stale);
        }
        if self.player == 0
            || self.actor.world == 0
            || self.actor.uuid == self.container.uuid
            || self.actor.instance == self.container.instance
            || [self.actor, self.container]
                .iter()
                .any(|target| target.uuid == [0; 16] || target.instance == 0)
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    /// Encode the actor, local player and container into exactly [Self::SIZE] bytes.
    pub fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        if bytes.len() != Self::SIZE {
            return None;
        }
        let (actor, rest) = bytes.split_at_mut(Target::SIZE);
        let (player, container) = rest.split_at_mut(size_of::<u32>());
        self.actor.encode(actor)?;
        player.copy_from_slice(&self.player.to_le_bytes());
        self.container.encode(container)
    }

    /// Decode both targets and the player ID. Host rechecks identities in the live world.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (actor, rest) = bytes.split_at_checked(Target::SIZE)?;
        let (player, container) = rest.split_at_checked(size_of::<u32>())?;
        Some(Self {
            actor: Target::decode(actor)?,
            player: u32::from_le_bytes(player.try_into().ok()?),
            container: Target::decode(container)?,
        })
    }

    /// Encode a keyed request in the same order as the native ABI.
    pub fn encode_with(&self, key: OpenKey, bytes: &mut [u8]) -> Option<()> {
        let (request, reservation) = bytes.split_at_mut_checked(Self::SIZE)?;
        self.encode(request)?;
        key.encode(reservation)
    }

    /// Decode the request and reservation without consulting the live world.
    pub fn decode_with(bytes: &[u8]) -> Option<(Self, OpenKey)> {
        let (request, reservation) = bytes.split_at_checked(Self::SIZE)?;
        Some((Self::decode(request)?, OpenKey::decode(reservation)?))
    }
}

crate::__gatekit_record! {
    /// Host accepted this request. Keep the ticket for `game.open_status`
    /// in the same session. Discard it when leaving this world.
    #[must_use = "read the accepted request with game.open_status(ticket)"]
    OpenTicket { world: u64, id: u64 }
}

impl OpenTicket {
    /// Both parts must be present. Only Host can establish ticket ownership.
    pub fn valid(&self) -> bool {
        self.world != 0 && self.id != 0
    }
}

impl Reply for OpenTicket {
    fn valid(&self) -> bool {
        OpenTicket::valid(self)
    }
}

pub const OPEN_QUEUED: u8 = 1;
pub const OPEN_PENDING: u8 = 2;
pub const OPEN_CONFIRMED: u8 = 3;
pub const OPEN_REJECTED: u8 = 4;
pub const OPEN_EXPIRED: u8 = 5;
pub const OPEN_UNKNOWN_COMPLETION: u8 = 6;
pub const OPEN_CANCELLED: u8 = 7;

/// No authoritative value is available.
pub const UNKNOWN: u8 = 0;
pub const NO: u8 = 1;
pub const YES: u8 = 2;

crate::__gatekit_record! {
    /// A ticket observation. See [`OPEN_STATUS`] for state transitions.
    OpenStatus {
        /// An OPEN_* state. See [OpenStatus::state_name].
        state: u8,
        /// 1 once sent to the engine, otherwise 0.
        dispatched: u8,
        /// [YES] for UseStarted matching both participants, [NO] for a verified
        /// refusal, [UNKNOWN] without evidence. There is no engine ticket ID.
        answer: u8,
        /// 1 once the chosen container was observed opening, otherwise 0.
        world_seen: u8,
        /// 1 once the active contents UI was bound to this container and player.
        ui_seen: u8,
        /// Latest world sample of this container. [YES] if open, [NO] or [UNKNOWN].
        world_now: u8,
        /// Latest UI sample. [YES] if active for this player and target, [NO] or [UNKNOWN].
        ui_now: u8,
        /// Zero or the error code returned by [OpenStatus::reason].
        reason: u8,
        /// Microseconds from Host acceptance to dispatch, zero if absent.
        dispatch_micros: u64,
        /// Microseconds from acceptance to first observed opening, zero if absent.
        world_micros: u64,
        /// Microseconds from acceptance to first matching UI, zero if absent.
        ui_micros: u64,
        /// Microseconds from acceptance to first matching UseStarted, zero if absent.
        answer_micros: u64,
        /// Last explicit world read after completion, in microseconds from acceptance.
        /// Zero until sampled. The result can be [UNKNOWN] even after a read.
        world_sample_micros: u64,
        /// Last explicit UI read after completion, in microseconds from acceptance.
        /// Zero until sampled. The result can be [UNKNOWN] even after a read.
        ui_sample_micros: u64,
    }
}

impl OpenStatus {
    /// Stable state name used by the developer console.
    pub fn state_name(&self) -> &'static str {
        match self.state {
            OPEN_QUEUED => "Queued",
            OPEN_PENDING => "Pending",
            OPEN_CONFIRMED => "Confirmed",
            OPEN_REJECTED => "Rejected",
            OPEN_EXPIRED => "Expired",
            OPEN_UNKNOWN_COMPLETION => "UnknownCompletion",
            OPEN_CANCELLED => "Cancelled",
            _ => "Invalid",
        }
    }

    /// A specific reason only when known.
    pub fn reason(&self) -> Option<Error> {
        Error::from_status(self.reason)
    }

    /// Reject inconsistent state, evidence and timestamps.
    pub fn valid(&self) -> bool {
        let sent = self.dispatched == 1;
        // Late evidence can arrive after an explicit sample when the
        // caller stopped waiting before the engine finished.
        let earliest_sample = match self.state {
            OPEN_CANCELLED | OPEN_UNKNOWN_COMPLETION => self.dispatch_micros,
            _ => self
                .dispatch_micros
                .max(self.world_micros)
                .max(self.ui_micros)
                .max(self.answer_micros),
        };
        let sampled =
            |time| time == 0 || (sent && self.state != OPEN_PENDING && time >= earliest_sample);
        let stamp = |seen, micros| match seen {
            0 => micros == 0,
            1 => sent && micros >= self.dispatch_micros,
            _ => false,
        };
        self.dispatched == u8::from(self.dispatch_micros != 0)
            && stamp(self.world_seen, self.world_micros)
            && stamp(self.ui_seen, self.ui_micros)
            && stamp(u8::from(self.answer == YES), self.answer_micros)
            && sampled(self.world_sample_micros)
            && sampled(self.ui_sample_micros)
            && self.answer <= YES
            && (sent || self.answer == UNKNOWN)
            && self.world_now <= YES
            && self.ui_now <= YES
            && (self.reason == 0 || self.reason().is_some())
            && match self.state {
                OPEN_QUEUED | OPEN_EXPIRED => !sent,
                OPEN_PENDING | OPEN_UNKNOWN_COMPLETION => sent,
                OPEN_CONFIRMED => {
                    sent && self.answer == YES && self.world_seen == 1 && self.ui_seen == 1
                }
                OPEN_REJECTED | OPEN_CANCELLED => true,
                _ => false,
            }
    }
}

impl Reply for OpenStatus {
    fn valid(&self) -> bool {
        OpenStatus::valid(self)
    }
}

macro_rules! open_platform {
    () => {
        concat!(
            "Native Windows x64, Steam ",
            reference_build!(),
            ", Vulkan or DX11. Requires one local player offline after WORLD_ENTER returns."
        )
    };
}

macro_rules! open_errors {
    () => {
        "NoWorld means no running world. Stale means a changed identity, world or expired reference. Unavailable means a check or reply could not be verified. Never start a new action to recover a missing reply."
    };
}

macro_rules! open_conditions {
    () => {
        concat!(
            "Choose one closed, unlocked world container. Pass the current inapi.party.controlled result including player, then a containers row from inapi.world.nearby. Keep instance as a decimal string. ",
            "Requires the keyboard and mouse HUD outside dialogue, combat, turn mode or casting, with no other menu or container open. Distance alone grants no rights."
        )
    };
}

macro_rules! action_errors {
    () => {
        concat!(
            open_errors!(),
            " Ambiguous means no unique match. Invalid means invalid input. Capacity means Host cannot retain a new request. Busy can indicate occupied UI or a prior action. ",
            "NotControlled indicates lost control. AlreadyOpen indicates a prior opening. Locked means the lock was verified. No inventory key is used."
        )
    };
}

impl Controlled {
    fn prepare_open<'a>(
        &self,
        container: Target,
        key: Option<OpenKey>,
        buffer: &'a mut [u8; OpenRequest::SIZE + OpenKey::SIZE],
    ) -> Result<(u32, &'a [u8]), Error> {
        let request = OpenRequest {
            actor: self.target(),
            player: self.player,
            container,
        };
        request.validate()?;
        if let Some(key) = key {
            if !key.valid() {
                return Err(Error::Invalid);
            }
            if self.world != key.world {
                return Err(Error::Stale);
            }
            request.encode_with(key, buffer).ok_or(Error::Invalid)?;
            Ok((INAPI_CHARACTER_OPEN_WITH, buffer))
        } else {
            let bytes = &mut buffer[..OpenRequest::SIZE];
            request.encode(bytes).ok_or(Error::Invalid)?;
            Ok((INAPI_CHARACTER_OPEN, bytes))
        }
    }

    fn accepted(&self, ticket: OpenTicket) -> Result<OpenTicket, Error> {
        (ticket.world == self.world)
            .then_some(ticket)
            .ok_or(Error::Unavailable)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Character {
    fn submit_open(&self, container: Target, key: Option<OpenKey>) -> Result<OpenTicket, Error> {
        let mut buffer = [0; OpenRequest::SIZE + OpenKey::SIZE];
        let (op, bytes) = self.prepare_open(container, key, &mut buffer)?;
        self.accepted(read(self.client, op, bytes)?)
    }
}

#[cfg(feature = "guest")]
impl<T: guest::Transport> guest::Character<T> {
    async fn submit_open(
        &self,
        container: Target,
        key: Option<OpenKey>,
    ) -> Result<OpenTicket, Error> {
        let mut buffer = [0; OpenRequest::SIZE + OpenKey::SIZE];
        let (op, bytes) = self.prepare_open(container, key, &mut buffer)?;
        self.accepted(decode(&self.client.request(op, bytes).await?)?)
    }
}

macro_rules! choose_container {
    () => {
        concat!(
            selected!(),
            r#"let position = hero.position().await?;
let nearby = game.world().nearby(position, 30.0).await?;
let selected = 0xa0a59732_eb0c_489c_a8cb_488ab858de28_u128.to_be_bytes();
let mut matches = nearby.containers().into_iter().filter(|t| t.uuid == selected);
let chest = matches.next().ok_or("Container not found")?;
if matches.next().is_some() { return Err("Ambiguous container".into()); }
"#
        )
    };
}

macro_rules! keyed_open {
    () => {
        concat!(
            choose_container!(),
            r#"let key = game.open_key().await?;
emit(format!("player {} actor {} {} chest {} {} {key:?}",
    hero.player, hero.uuid(), hero.instance, chest.uuid(), chest.instance));
let ticket = hero.open_with(chest, key).await?;
emit(format!("{ticket:?}"));
"#
        )
    };
}

macro_rules! await_open {
    () => {
        r#"let result = game.open_wait(ticket).await?;
emit(format!("{} {result:?}", result.state_name()));"#
    };
}

query! {
    @emit OPEN, Character::open(&self, container: Target) -> OpenTicket {
        self.submit_open(container, None)
    }
    "inapi.character.open", "Fair", &["actor", "container"], OpenTicket,
    "Fair. Open a placed container with normal approach, checks, costs and consequences.",
    r#"let open_selected = |selected: [u8; 16]| {
    let hero = game.party().controlled()?;
    let nearby = game.world().nearby(hero.position()?, 30.0)?;
    let matches: Vec<_> = nearby.containers().into_iter()
        .filter(|target| target.uuid == selected && selected != [0; 16])
        .collect();
    let [chest] = matches.as_slice() else {
        return Err(gatekit_sdk::inapi::Error::Ambiguous);
    };
    hero.open(*chest)
};"#,
    open_platform!(),
    open_conditions!(),
    concat!(
        "Every call requests a new action, even for the same pair. Use inapi.open.key and inapi.character.open_with instead if delivery might repeat. ",
        "Host acceptance returns a ticket before dispatch. Keep it for inapi.open.status. Its id is a decimal string in JSON. ",
        "The game displays its context menu and may approach the target. Avoid competing interactions while pending. A menu may remain visible even if no Open command was sent."
    ),
    action_errors!(),
    r#"inapi.character.open [{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"108086395351860761"}]"#,
    guest: OpenTicket {
        self.submit_open(container, None).await
    },
    script: concat!(choose_container!(), "let ticket = hero.open(chest).await?;\nemit(format!(\"{ticket:?}\"));\n", await_open!())
}

query! {
    @emit OPEN_KEY, Game::open_key(&self) -> OpenKey {
        read(self.0, INAPI_OPEN_KEY, &[])
    }
    "inapi.open.key", "reserve", &[], OpenKey,
    "Reserve a retry key for one Fair Open without opening.",
    "let key = game.open_key()?;",
    open_platform!(),
    "Reserve once before the first delivery. Keep the key and the exact choice together. Developer tools and Console share a caller. Each native package has its own keys.",
    concat!(
        "Pass world, session and id to inapi.character.open_with. JSON represents session and id as decimal strings. ",
        "Host retains up to 128 unused reservations and 128 tickets in this world. Unused keys can be evicted. Discard all keys and tickets on world change or Host restart."
    ),
    concat!(open_errors!(), " Busy or Capacity means a key could not be reserved."),
    "inapi.open.key []",
    guest: OpenKey {
        decode(&self.0.request(INAPI_OPEN_KEY, &[]).await?)
    },
    script: "let key = game.open_key().await?;\nemit(format!(\"{key:?}\"));"
}

query! {
    @emit OPEN_WITH, Character::open_with(&self, container: Target, key: OpenKey) -> OpenTicket {
        self.submit_open(container, Some(key))
    }
    "inapi.character.open_with", "Fair", &["actor", "container", "key"], OpenTicket,
    "Fair. Request a normal Open with a reserved key so a lost reply can be recovered.",
    r#"let hero = game.party().controlled()?;
let nearby = game.world().nearby(hero.position()?, 30.0)?;
let selected = "11223344-5566-7788-99aa-bbccddeeff00";
let mut matches = nearby.containers().into_iter().filter(|t| t.uuid() == selected);
let (Some(chest), None) = (matches.next(), matches.next()) else {
    return Err(gatekit_sdk::inapi::Error::Ambiguous);
};
let key = game.open_key()?;
let deliver = || hero.open_with(chest, key);
// Keep this exact closure if the first reply is lost.
let first_reply = deliver();"#,
    open_platform!(),
    concat!(open_conditions!(), " Append the complete key from inapi.open.key."),
    concat!(
        "Host acceptance returns a ticket for inapi.open.status. After a missing reply or Busy without a ticket, retain the same key and arguments for any repeat delivery in the same session and world. ",
        "While retained, the accepted request returns its original ticket even after completion. A repeat never sends another game command. ",
        "Approach, checks, costs and consequences apply as for inapi.character.open. For a deliberate new attempt after a verified refusal or closure, reserve a new key."
    ),
    concat!(action_errors!(), " Conflict means a bound key was reused with a different actor, player or container. Stale includes an evicted key. Neither proves the previous action failed."),
    r#"inapi.character.open_with [{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"uuid":"11223344-5566-7788-99aa-bbccddeeff00","instance":"108086395351860761"},{"world":1,"session":"9007199254740993","id":"1"}]"#,
    guest: OpenTicket {
        self.submit_open(container, Some(key)).await
    },
    script: concat!(keyed_open!(), await_open!())
}

#[cfg(not(target_arch = "wasm32"))]
fn observe(client: Client, key: u32, ticket: OpenTicket) -> Result<OpenStatus, Error> {
    if !ticket.valid() {
        return Err(Error::Invalid);
    }
    let mut bytes = [0; OpenTicket::SIZE];
    ticket.encode(&mut bytes).ok_or(Error::Invalid)?;
    read(client, key, &bytes)
}

#[cfg(feature = "guest")]
impl<T: guest::Transport> guest::Game<T> {
    async fn observe_open(&self, op: u32, ticket: OpenTicket) -> Result<OpenStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        decode(&guest::request(self.0, op, ticket).await?)
    }

    /// Wait for a terminal outcome of this accepted request. A result already
    /// available is delivered immediately. Otherwise Host resumes the task
    /// on completion without polling the game from the script.
    ///
    /// Check [`OpenStatus::state_name`]. Only `Confirmed` establishes the
    /// matching answer, world opening and visible contents. Use
    /// [`Self::open_status`] for later observations. Ending the task detaches
    /// the wait without cancelling the request. A lost reply or an unknown
    /// outcome never justifies repeating the action under a new key.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, OpenStatus, OpenTicket, guest::{Game, Transport}};
    /// async fn finish(game: Game<impl Transport>, ticket: OpenTicket) -> Result<OpenStatus, Error> {
    ///     game.open_wait(ticket).await
    /// }
    /// ```
    ///
    /// A reservation cannot stand in for an accepted ticket.
    ///
    /// ```compile_fail,E0308
    /// # use gatekit_sdk::inapi::{OpenKey, guest::{Game, Transport}};
    /// # async fn wrong(game: Game<impl Transport>, key: OpenKey) {
    /// let outcome = game.open_wait(key).await;
    /// # }
    /// ```
    pub async fn open_wait(&self, ticket: OpenTicket) -> Result<OpenStatus, Error> {
        let result = self.observe_open(INAPI_OPEN_WAIT, ticket).await?;
        if matches!(result.state, OPEN_QUEUED | OPEN_PENDING) {
            return Err(Error::Unavailable);
        }
        Ok(result)
    }
}

query! {
    @emit OPEN_STATUS, Game::open_status(&self, ticket: OpenTicket) -> OpenStatus {
        observe(self.0, INAPI_OPEN_STATUS, ticket)
    }
    "inapi.open.status", "query", &["ticket"], OpenStatus,
    "Check Open status or use open_wait to await the result.",
    "let check = |ticket| game.open_status(ticket);",
    open_platform!(),
    "Pass the ticket from inapi.character.open or inapi.character.open_with in the same session and world.",
    concat!(
        "Queued awaits dispatch. Pending means sent. In a Console script use game.open_wait(ticket).await? to receive the terminal result. Confirmed requires a positive answer plus world_seen and ui_seen for this container and player. ",
        "A positive answer means UseStarted matched the actor and container. The game supplies no ticket ID, so another interaction by that same pair cannot be distinguished. ",
        "Seen flags persist after closure. world_now and ui_now report the latest independent observations. Reading a finished, dispatched ticket requests fresh owner samples without waiting. ",
        "All times are microseconds from acceptance. answer_micros marks the first matching UseStarted. world_sample_micros and ui_sample_micros mark the latest explicit reads after completion. ",
        "Zero means no such observation yet. An advanced sample time with null in JSON means a fresh read with an unknown result. Rejected records refusal and Cancelled ends the wait. ",
        "After 60 seconds from acceptance an unresolved request becomes Expired if never sent or UnknownCompletion if sent. Late evidence may update a dispatched Cancelled or UnknownCompletion ticket without changing its state. ",
        "A conflict can block a new action. Never replay an uncertain action under a new key."
    ),
    open_errors!(),
    r#"inapi.open.status [{"world":1,"id":"1"}]"#,
    guest: OpenStatus {
        self.observe_open(INAPI_OPEN_STATUS, ticket).await
    },
    script: r#"// Supply the ticket from this session.
let ticket = OpenTicket { world: 1, id: 1 };
let latest = game.open_status(ticket).await?;
emit(format!("{latest:?}"));"#
}

query! {
    @emit OPEN_CANCEL, Game::open_cancel(&self, ticket: OpenTicket) -> OpenStatus {
        observe(self.0, INAPI_OPEN_CANCEL, ticket)
    }
    "inapi.open.cancel", "cancel", &["ticket"], OpenStatus,
    "Cancel one open request before dispatch or stop waiting after dispatch.",
    "let cancel = |ticket| game.open_cancel(ticket);",
    open_platform!(),
    "Pass the original ticket in the same session and world.",
    "Returns the ticket status. Check dispatched. Cancelling after dispatch cannot reverse the action or make a retry safe. See inapi.open.status for late evidence.",
    open_errors!(),
    r#"inapi.open.cancel [{"world":1,"id":"1"}]"#,
    guest: OpenStatus {
        self.observe_open(INAPI_OPEN_CANCEL, ticket).await
    },
    script: r#"// Replace both zeros with the ticket you intend to cancel.
let ticket = OpenTicket { world: 0, id: 0 };
let status = game.open_cancel(ticket).await?;
emit(format!("{status:?}"));"#
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: OpenRequest = OpenRequest {
        actor: Target {
            world: u64::MAX,
            uuid: [1; 16],
            instance: 108086395351860760,
        },
        player: u32::MAX,
        container: Target {
            world: u64::MAX,
            uuid: [2; 16],
            instance: 108086395351860761,
        },
    };

    #[test]
    fn keyed_delivery_preserves_full_reservation_and_original_choice() {
        let key = OpenKey {
            world: REQUEST.actor.world,
            session: 1 << 53,
            id: (1 << 53) + 1,
        };
        let reply = encode(Ok(key));
        assert_eq!(reply.len(), 25);
        assert_eq!(reply[1..9], key.world.to_le_bytes());
        assert_eq!(reply[9..17], key.session.to_le_bytes());
        assert_eq!(reply[17..], key.id.to_le_bytes());
        assert_eq!(decode(&reply), Ok(key));
        for len in 0..reply.len() {
            assert_eq!(decode::<OpenKey>(&reply[..len]), Err(Error::Unavailable));
        }
        for bad in [
            OpenKey { world: 0, ..key },
            OpenKey { session: 0, ..key },
            OpenKey { id: 0, ..key },
        ] {
            assert_eq!(decode::<OpenKey>(&encode(Ok(bad))), Err(Error::Unavailable));
        }
        let mut bytes = [0; 92];
        REQUEST.encode_with(key, &mut bytes).unwrap();
        assert_eq!(OpenRequest::decode(&bytes[..68]), Some(REQUEST));
        assert_eq!(bytes[68..], reply[1..]);
        assert_eq!(OpenRequest::decode_with(&bytes), Some((REQUEST, key)));
        for len in 0..bytes.len() {
            assert_eq!(OpenRequest::decode_with(&bytes[..len]), None);
            assert_eq!(REQUEST.encode_with(key, &mut bytes[..len]), None);
        }
        assert_eq!(OpenRequest::decode_with(&[0; 93]), None);
        assert_eq!(REQUEST.encode_with(key, &mut [0; 93]), None);
    }

    #[test]
    fn request_wire_keeps_both_complete_client_instances_and_player() {
        assert_eq!(REQUEST.validate(), Ok(()));
        let mut raw = [0; 68];
        REQUEST.encode(&mut raw).unwrap();
        assert_eq!(Target::decode(&raw[..32]), Some(REQUEST.actor));
        assert_eq!(raw[32..36], REQUEST.player.to_le_bytes());
        assert_eq!(Target::decode(&raw[36..]), Some(REQUEST.container));
        assert_eq!(OpenRequest::decode(&raw), Some(REQUEST));
        for n in 0..68 {
            assert_eq!(OpenRequest::decode(&raw[..n]), None);
            assert_eq!(REQUEST.encode(&mut raw[..n]), None);
        }
        assert_eq!(OpenRequest::decode(&[0; 69]), None);
        let ticket = OpenTicket {
            world: REQUEST.actor.world,
            id: (1 << 53) + 1,
        };
        let reply = encode(Ok(ticket));
        assert_eq!(reply.len(), 17);
        assert_eq!(reply[1..9], ticket.world.to_le_bytes());
        assert_eq!(reply[9..], ticket.id.to_le_bytes());
        assert_eq!(decode(&reply), Ok(ticket));
        for bad in [
            OpenTicket { id: 0, ..ticket },
            OpenTicket { world: 0, ..ticket },
        ] {
            assert_eq!(
                decode::<OpenTicket>(&encode(Ok(bad))),
                Err(Error::Unavailable)
            );
        }
    }

    #[test]
    fn reject_cross_world_or_incomplete_choices() {
        let mut request = REQUEST;
        request.container.world -= 1;
        assert_eq!(request.validate(), Err(Error::Stale));
        for container in [
            REQUEST.actor,
            Target {
                instance: REQUEST.actor.instance,
                ..REQUEST.container
            },
            Target {
                uuid: REQUEST.actor.uuid,
                ..REQUEST.container
            },
            Target {
                uuid: [0; 16],
                ..REQUEST.container
            },
            Target {
                instance: 0,
                ..REQUEST.container
            },
        ] {
            assert_eq!(
                OpenRequest {
                    container,
                    ..REQUEST
                }
                .validate(),
                Err(Error::Invalid)
            );
        }
        assert_eq!(
            OpenRequest {
                player: 0,
                ..REQUEST
            }
            .validate(),
            Err(Error::Invalid)
        );
    }

    const OBSERVED: OpenStatus = OpenStatus {
        state: OPEN_CONFIRMED,
        dispatched: 1,
        answer: YES,
        world_seen: 1,
        ui_seen: 1,
        world_now: NO,
        ui_now: NO,
        reason: 0,
        dispatch_micros: 42,
        world_micros: 45,
        ui_micros: 43,
        answer_micros: 44,
        world_sample_micros: 101,
        ui_sample_micros: 99,
    };

    #[test]
    fn preserve_prior_effects_after_close_and_independent_answer() {
        let bytes = encode(Ok(OBSERVED));
        assert_eq!(bytes.len(), 57);
        assert_eq!(bytes[..9], [0, 3, 1, 2, 1, 1, 1, 1, 0]);
        assert_eq!(bytes[9..17], 42u64.to_le_bytes());
        assert_eq!(bytes[17..25], 45u64.to_le_bytes());
        assert_eq!(bytes[25..33], 43u64.to_le_bytes());
        assert_eq!(bytes[33..41], 44u64.to_le_bytes());
        assert_eq!(bytes[41..49], 101u64.to_le_bytes());
        assert_eq!(bytes[49..], 99u64.to_le_bytes());
        assert_eq!(decode(&bytes), Ok(OBSERVED));
        let waiting = OpenStatus {
            answer: UNKNOWN,
            state: OPEN_PENDING,
            ui_micros: 47,
            answer_micros: 0,
            world_sample_micros: 0,
            ui_sample_micros: 0,
            ..OBSERVED
        };
        assert_eq!(decode(&encode(Ok(waiting))), Ok(waiting));
        let late = OpenStatus {
            state: OPEN_CONFIRMED,
            answer: YES,
            answer_micros: 55,
            ..waiting
        };
        assert_eq!(decode(&encode(Ok(late))), Ok(late));
        let partial = OpenStatus {
            state: OPEN_UNKNOWN_COMPLETION,
            ui_seen: 0,
            ui_micros: 0,
            ui_now: UNKNOWN,
            ..OBSERVED
        };
        assert_eq!(decode(&encode(Ok(partial))), Ok(partial));
        assert_eq!(partial.state_name(), "UnknownCompletion");
        assert!(
            !OpenStatus {
                state: OPEN_CONFIRMED,
                ..partial
            }
            .valid()
        );
    }

    #[test]
    fn explicit_samples_are_independent_of_each_other_and_their_result() {
        let fresh = OpenStatus {
            world_now: UNKNOWN,
            ui_sample_micros: 0,
            ..OBSERVED
        };
        assert_eq!(decode(&encode(Ok(fresh))), Ok(fresh));
        let unpaired = OpenStatus {
            state: OPEN_UNKNOWN_COMPLETION,
            answer: UNKNOWN,
            ..fresh
        };
        assert!(!unpaired.valid());
        let unpaired = OpenStatus {
            answer_micros: 0,
            ..unpaired
        };
        assert!(unpaired.valid());
        assert!(
            !OpenStatus {
                state: OPEN_PENDING,
                ..unpaired
            }
            .valid()
        );
    }

    #[test]
    fn late_evidence_after_a_terminal_sample_still_requires_dispatch() {
        for state in [OPEN_UNKNOWN_COMPLETION, OPEN_CANCELLED] {
            let status = OpenStatus {
                state,
                world_sample_micros: OBSERVED.dispatch_micros,
                ui_sample_micros: OBSERVED.dispatch_micros,
                ..OBSERVED
            };
            assert_eq!(decode(&encode(Ok(status))), Ok(status));
            for bad in [
                OpenStatus {
                    world_sample_micros: status.dispatch_micros - 1,
                    ..status
                },
                OpenStatus {
                    ui_sample_micros: status.dispatch_micros - 1,
                    ..status
                },
                OpenStatus {
                    dispatched: 0,
                    dispatch_micros: 0,
                    ..status
                },
            ] {
                assert_eq!(
                    decode::<OpenStatus>(&encode(Ok(bad))),
                    Err(Error::Unavailable)
                );
            }
        }
    }

    #[test]
    fn reject_corrupt_status_flags_codes_and_timestamps() {
        let reply = encode(Ok(OBSERVED));
        for n in 0..reply.len() {
            assert_eq!(decode::<OpenStatus>(&reply[..n]), Err(Error::Unavailable));
        }
        for (offset, value) in [
            (1, 0),
            (1, 5),
            (1, 8),
            (2, 0),
            (2, 2),
            (3, 0),
            (3, 1),
            (3, 3),
            (4, 0),
            (5, 0),
            (6, 3),
            (7, 3),
            (8, 255),
            (9, 0),
            (17, 41),
            (25, 0),
            (33, 0),
            (33, 41),
            (41, 44),
            (49, 44),
        ] {
            let mut bytes = reply.clone();
            bytes[offset] = value;
            assert_eq!(decode::<OpenStatus>(&bytes), Err(Error::Unavailable));
        }
        for (code, reason) in [
            (8, Error::NotControlled),
            (9, Error::AlreadyOpen),
            (10, Error::Busy),
            (11, Error::Locked),
            (12, Error::Conflict),
        ] {
            let bytes = encode::<OpenTicket>(Err(reason));
            assert_eq!(bytes[0], code);
            assert_eq!(decode::<OpenTicket>(&bytes), Err(reason));
        }
    }

    #[test]
    fn discover_fair_action_and_independent_ticket_commands() {
        for op in [OPEN, OPEN_WITH] {
            assert_eq!(op.kind, "Fair");
            assert!(op.summary.starts_with("Fair"));
        }
        assert!(OPEN.example.contains("hero.open("));
        assert!(OPEN_WITH.example.contains("hero.open_with("));
        assert!(OPEN_KEY.example.contains("game.open_key()"));
        assert!(OPEN_STATUS.result.contains("UnknownCompletion"));
        for op in [OPEN, OPEN_STATUS, OPEN_CANCEL, OPEN_KEY, OPEN_WITH] {
            assert_eq!(
                OPERATIONS
                    .iter()
                    .filter(|item| item.name == op.name)
                    .count(),
                1
            );
            assert!(op.console_example.starts_with(op.name));
            let script = op.script.unwrap();
            assert!(script.contains(&format!(".{}(", op.script_method.unwrap())));
            if op.kind != "Fair" {
                assert!(!script.contains("hero.open"));
            }
        }
    }

    #[cfg(feature = "guest")]
    mod transport {
        use super::*;
        use std::{
            cell::Cell,
            future::poll_fn,
            pin::pin,
            task::{Context, Poll, Waker},
        };

        const KEY: OpenKey = OpenKey {
            world: REQUEST.actor.world,
            session: u64::MAX,
            id: (1 << 53) + 1,
        };
        const TICKET: OpenTicket = OpenTicket {
            world: KEY.world,
            id: 1 << 53,
        };

        // A transport for one expected guest request. No automatic retry,
        // even if the caller polls again or receives a corrupt reply.
        #[derive(Clone, Copy)]
        struct Once<'a> {
            op: u32,
            input: &'a [u8],
            called: &'a Cell<bool>,
            reply: &'a Cell<Option<Vec<u8>>>,
        }

        impl guest::Transport for Once<'_> {
            async fn request(self, op: u32, input: &[u8]) -> Result<Vec<u8>, Error> {
                assert_eq!((op, input), (self.op, self.input));
                assert!(!self.called.replace(true));
                poll_fn(|_| match self.reply.take() {
                    Some(bytes) => Poll::Ready(Ok(bytes)),
                    None => Poll::Pending,
                })
                .await
            }
        }

        fn ready<F: Future>(f: F) -> F::Output {
            let Poll::Ready(value) = pin!(f).poll(&mut Context::from_waker(Waker::noop())) else {
                panic!("Expected a buffered reply");
            };
            value
        }

        #[test]
        fn guest_search_keeps_world_and_full_instance_and_rejects_partial_lists() {
            let sphere = Sphere {
                x: 1.,
                y: 2.,
                z: 3.,
                radius: 5.,
            };
            let mut input = [0; Sphere::SIZE];
            sphere.encode(&mut input).unwrap();
            let chest = Found {
                instance: REQUEST.container.instance,
                uuid: REQUEST.container.uuid,
                kind: CONTAINER,
                x: 1.,
                y: 2.,
                z: 8.,
            };
            let found = Nearby {
                world: REQUEST.container.world,
                revision: 1,
                age_micros: 0,
                rows: vec![
                    Found {
                        kind: CHARACTER,
                        instance: REQUEST.actor.instance,
                        uuid: REQUEST.actor.uuid,
                        ..chest
                    },
                    chest,
                ],
            };
            let mut reply = encode_nearby(Ok(found));
            let transport = Once {
                op: crate::INAPI_WORLD_NEARBY,
                input: &input,
                called: &Cell::new(false),
                reply: &Cell::new(Some(reply.clone())),
            };
            let world = guest::Game(transport).world();
            let centre = [sphere.x, sphere.y, sphere.z];
            assert_eq!(ready(world.nearby(centre, f32::NAN)), Err(Error::Invalid));
            assert!(!transport.called.get());
            let found = ready(world.nearby(centre, sphere.radius)).unwrap();
            assert_eq!(found.containers(), [REQUEST.container]);
            reply.pop();
            transport.called.set(false);
            transport.reply.set(Some(reply));
            assert_eq!(
                ready(world.nearby(centre, sphere.radius)),
                Err(Error::Unavailable)
            );
            transport.called.set(false);
            transport
                .reply
                .set(Some(encode_nearby(Err(Error::Capacity))));
            assert_eq!(
                ready(world.nearby(centre, sphere.radius)),
                Err(Error::Capacity)
            );
        }

        #[test]
        fn stale_intent_never_reaches_transport_and_damaged_reply_is_not_retried() {
            let mut input = [0; OpenRequest::SIZE + OpenKey::SIZE];
            REQUEST.encode_with(KEY, &mut input).unwrap();
            let transport = Once {
                op: INAPI_CHARACTER_OPEN_WITH,
                input: &input,
                called: &Cell::new(false),
                reply: &Cell::new(Some(encode(Ok(OpenTicket { world: 1, ..TICKET })))),
            };
            let hero = guest::Character {
                client: transport,
                selection: Controlled {
                    world: REQUEST.actor.world,
                    uuid: REQUEST.actor.uuid,
                    instance: REQUEST.actor.instance,
                    player: REQUEST.player,
                    revision: 1,
                    age_micros: 0,
                },
            };
            let chest = REQUEST.container;
            assert_eq!(
                ready(hero.open_with(chest, OpenKey { world: 1, ..KEY })),
                Err(Error::Stale)
            );
            assert_eq!(
                ready(hero.open_with(chest, OpenKey { id: 0, ..KEY })),
                Err(Error::Invalid)
            );
            assert_eq!(
                ready(hero.open(Target { world: 1, ..chest })),
                Err(Error::Stale)
            );
            assert!(!transport.called.get());
            assert_eq!(ready(hero.open_with(chest, KEY)), Err(Error::Unavailable));
            assert!(transport.called.get());
            transport.called.set(false);
            transport
                .reply
                .set(Some(encode::<OpenTicket>(Err(Error::Conflict))));
            assert_eq!(ready(hero.open_with(chest, KEY)), Err(Error::Conflict));
            transport.called.set(false);
            transport.reply.set(Some(encode(Ok(TICKET))));
            let unkeyed = guest::Character {
                client: Once {
                    op: INAPI_CHARACTER_OPEN,
                    input: &input[..OpenRequest::SIZE],
                    ..transport
                },
                ..hero
            };
            assert_eq!(ready(unkeyed.open(chest)), Ok(TICKET));
        }

        #[test]
        fn waiting_sends_once_and_keeps_late_or_incomplete_evidence_distinct() {
            let mut input = [0; OpenTicket::SIZE];
            TICKET.encode(&mut input).unwrap();
            let transport = Once {
                op: INAPI_OPEN_WAIT,
                input: &input,
                called: &Cell::new(false),
                reply: &Cell::new(None),
            };
            let game = guest::Game(transport);
            assert_eq!(
                ready(game.open_wait(OpenTicket { id: 0, ..TICKET })),
                Err(Error::Invalid)
            );
            let mut wait = pin!(game.open_wait(TICKET));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(wait.as_mut().poll(&mut cx).is_pending());
            assert!(transport.called.get());
            assert!(wait.as_mut().poll(&mut cx).is_pending());
            transport.reply.set(Some(encode(Ok(OBSERVED))));
            assert_eq!(wait.as_mut().poll(&mut cx), Poll::Ready(Ok(OBSERVED)));

            let missed = OpenStatus {
                answer: UNKNOWN,
                answer_micros: 0,
                world_sample_micros: 0,
                ui_sample_micros: 0,
                ..OBSERVED
            };
            let unknown = OpenStatus {
                state: OPEN_UNKNOWN_COMPLETION,
                ..missed
            };
            for (bytes, expected) in [
                (encode(Ok(unknown)), Ok(unknown)),
                (encode(Ok(missed)), Err(Error::Unavailable)),
                (
                    encode(Ok(OpenStatus {
                        state: OPEN_PENDING,
                        ..missed
                    })),
                    Err(Error::Unavailable),
                ),
                (
                    encode::<OpenStatus>(Err(Error::Capacity)),
                    Err(Error::Capacity),
                ),
                (encode::<OpenStatus>(Err(Error::Stale)), Err(Error::Stale)),
                (vec![0], Err(Error::Unavailable)),
            ] {
                transport.called.set(false);
                transport.reply.set(Some(bytes));
                assert_eq!(ready(game.open_wait(TICKET)), expected);
            }
        }
    }
}
