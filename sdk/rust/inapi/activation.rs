use super::*;
use crate::{INAPI_UI_ACTIVATE, INAPI_UI_CANCEL, INAPI_UI_KEY, INAPI_UI_STATUS};

/// Guest transport only. Deliver one terminal [ActivationStatus] or an
/// error for the encoded [ActivationTicket] using [encode].
pub const INAPI_UI_WAIT: u32 = 51;

reference!(
    ActivationKey,
    "Reservation for one UI activation by this caller in this world.",
    "keep the key with the original target and controlled character"
);
reference!(
    ActivationTicket,
    "Host accepted this activation. Use `game.ui().status(ticket)` to check the outcome.",
    "keep the ticket for game.ui().status(ticket)"
);

mod wire {
    crate::__gatekit_record! {
        #[derive(Default)]
        Row { kind: u8, generation: u64, index: u32, uuid: [u8; 16], from: u32, to: u32, count: u32 }
    }
}

/// Move the full stack within one inventory. Slots can differ from list indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InventoryMove {
    /// Copy the model key from [UiItem::key].
    pub item: UiItemKey,
    /// Expected occupied inventory slot from [UiItem::slot].
    pub from: u32,
    /// A distinct empty inventory slot.
    pub to: u32,
    /// Expected full stack size from [UiItem::count].
    pub count: u32,
}

impl InventoryMove {
    /// Highest supported source or destination slot, inclusive.
    pub const MAX_SLOT: u32 = 16;
}

/// The UI target and the local player's separate control identity.
/// The observation revision and sample age are excluded from replay matching.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActivationRequest {
    /// The button or list owner.
    pub button: UiKey,
    pub actor: Target,
    pub player: u32,
    /// A model address within the exact list named by `button`.
    pub reveal: Option<UiItemKey>,
    /// The exact inventory change, mutually exclusive with a reveal.
    pub move_item: Option<InventoryMove>,
}

impl ActivationRequest {
    pub const SIZE: usize = UiKey::SIZE + Target::SIZE + size_of::<u32>() + wire::Row::SIZE;

    /// Check shape only. Host checks the current route, binding and control.
    pub fn validate(&self) -> Result<(), Error> {
        if !self.button.valid()
            || self
                .reveal
                .is_some_and(|item| !item.valid() || item.owner != self.button)
            || self.move_item.is_some_and(|m| {
                self.reveal.is_some()
                    || !m.item.valid()
                    || m.item.owner != self.button
                    || m.from == m.to
                    || m.from > InventoryMove::MAX_SLOT
                    || m.to > InventoryMove::MAX_SLOT
                    || !(1..=i32::MAX as u32).contains(&m.count)
            })
            || self.actor.world == 0
            || self.actor.instance == 0
            || self.actor.uuid == [0; 16]
            || self.player == 0
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    /// Encode one exact request and reservation in native ABI order.
    pub fn encode_with(&self, key: ActivationKey, bytes: &mut [u8]) -> Option<()> {
        self.validate().ok()?;
        let (request, reservation) = bytes.split_at_mut_checked(Self::SIZE)?;
        let (button, tail) = request.split_at_mut(UiKey::SIZE);
        let (actor, tail) = tail.split_at_mut(Target::SIZE);
        let (player, row) = tail.split_at_mut(size_of::<u32>());
        self.button.encode(button)?;
        self.actor.encode(actor)?;
        player.copy_from_slice(&self.player.to_le_bytes());
        self.reveal
            .or(self.move_item.map(|m| m.item))
            .map(|item| wire::Row {
                kind: if self.move_item.is_some() { 2 } else { 1 },
                generation: item.generation,
                index: item.index,
                uuid: item.uuid,
                from: self.move_item.map_or(0, |m| m.from),
                to: self.move_item.map_or(0, |m| m.to),
                count: self.move_item.map_or(0, |m| m.count),
            })
            .unwrap_or_default()
            .encode(row)?;
        key.encode(reservation)
    }

    /// Decode the request without consulting the live UI or world.
    pub fn decode_with(bytes: &[u8]) -> Option<(Self, ActivationKey)> {
        let (request, reservation) = bytes.split_at_checked(Self::SIZE)?;
        let (button, tail) = request.split_at(UiKey::SIZE);
        let (actor, tail) = tail.split_at(Target::SIZE);
        let (player, row) = tail.split_at(size_of::<u32>());
        let button = UiKey::decode(button)?;
        let row = wire::Row::decode(row)?;
        let item = UiItemKey {
            owner: button,
            generation: row.generation,
            index: row.index,
            uuid: row.uuid,
        };
        let (reveal, move_item) = match row.kind {
            0 if row == wire::Row::default() => (None, None),
            1 if (row.from, row.to, row.count) == (0, 0, 0) => (Some(item), None),
            2 => (
                None,
                Some(InventoryMove {
                    item,
                    from: row.from,
                    to: row.to,
                    count: row.count,
                }),
            ),
            _ => return None,
        };
        let request = Self {
            button,
            actor: Target::decode(actor)?,
            player: u32::from_le_bytes(player.try_into().ok()?),
            reveal,
            move_item,
        };
        request.validate().ok()?;
        Some((request, ActivationKey::decode(reservation)?))
    }
}

impl ActivationKey {
    fn prepare(
        self,
        button: UiKey,
        actor: Controlled,
        reveal: Option<UiItemKey>,
        move_item: Option<InventoryMove>,
    ) -> Result<[u8; ActivationRequest::SIZE + Self::SIZE], Error> {
        let request = ActivationRequest {
            button,
            actor: actor.target(),
            player: actor.player,
            reveal,
            move_item,
        };
        if !self.valid() {
            return Err(Error::Invalid);
        }
        if actor.world != self.world {
            return Err(Error::Stale);
        }
        let mut input = [0; ActivationRequest::SIZE + Self::SIZE];
        request
            .encode_with(self, &mut input)
            .ok_or(Error::Invalid)?;
        Ok(input)
    }

    fn accepted(self, ticket: ActivationTicket) -> Result<ActivationTicket, Error> {
        ((ticket.world, ticket.session) == (self.world, self.session))
            .then_some(ticket)
            .ok_or(Error::Unavailable)
    }
}

pub const ACTIVATION_QUEUED: u8 = 1;
pub const ACTIVATION_PENDING: u8 = 2;
pub const ACTIVATION_CONFIRMED: u8 = 3;
pub const ACTIVATION_REJECTED: u8 = 4;
pub const ACTIVATION_UNKNOWN_COMPLETION: u8 = 6;
pub const ACTIVATION_CANCELLED: u8 = 7;

crate::__gatekit_record! {
    /// One ticket observation. See [UI_STATUS] for confirmation conditions.
    ActivationStatus {
        /// An ACTIVATION_* state. See [ActivationStatus::state_name].
        state: u8,
        /// Zero or the error code returned by [ActivationStatus::reason].
        reason: u8,
        /// Number of engine submissions, zero or one.
        /// A reveal can confirm an already visible row without a submission.
        dispatched: u8,
        /// Microseconds from acceptance to the UI phase.
        queue_micros: u64,
        /// Microseconds checking the request on the UI thread before submission or refusal.
        ui_micros: u64,
        /// Microseconds spent checking and issuing an inventory move on the client thread.
        /// Excludes time waiting for the client phase.
        client_micros: u64,
        /// Microseconds from acceptance to dispatch. Zero until sent.
        dispatch_micros: u64,
        /// Microseconds from acceptance to confirmation. Zero without confirmation.
        confirmed_micros: u64,
    }
}

impl ActivationStatus {
    /// State name used by the developer console.
    pub fn state_name(&self) -> &'static str {
        match self.state {
            ACTIVATION_QUEUED => "Queued",
            ACTIVATION_PENDING => "Pending",
            ACTIVATION_CONFIRMED => "Confirmed",
            ACTIVATION_REJECTED => "Rejected",
            ACTIVATION_UNKNOWN_COMPLETION => "UnknownCompletion",
            ACTIVATION_CANCELLED => "Cancelled",
            _ => "Invalid",
        }
    }

    /// A known reason for refusal or loss of confirmation.
    pub fn reason(&self) -> Option<Error> {
        Error::from_status(self.reason)
    }

    /// Check the evidence carried by a wire reply.
    pub fn valid(&self) -> bool {
        let sent = self.dispatched == 1;
        self.dispatched == u8::from(self.dispatch_micros != 0)
            && (self.state == ACTIVATION_CONFIRMED) == (self.confirmed_micros != 0)
            && match self.state {
                ACTIVATION_QUEUED => !sent && self.reason == 0,
                ACTIVATION_PENDING => sent && self.reason == 0,
                ACTIVATION_CONFIRMED => {
                    self.reason == 0 && self.confirmed_micros >= self.dispatch_micros
                }
                ACTIVATION_REJECTED => !sent && self.reason().is_some(),
                ACTIVATION_UNKNOWN_COMPLETION => sent && self.reason().is_some(),
                ACTIVATION_CANCELLED => self.reason == 0,
                _ => false,
            }
    }
}

impl Reply for ActivationStatus {
    fn valid(&self) -> bool {
        ActivationStatus::valid(self)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Ui {
    fn observe(&self, op: u32, ticket: ActivationTicket) -> Result<ActivationStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut input = [0; ActivationTicket::SIZE];
        ticket.encode(&mut input).ok_or(Error::Invalid)?;
        read(self.0, op, &input)
    }
}

#[cfg(feature = "guest")]
impl<T: guest::Transport> guest::Ui<T> {
    async fn observe(&self, op: u32, ticket: ActivationTicket) -> Result<ActivationStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        decode(&guest::request(self.0, op, ticket).await?)
    }

    /// Await one buffered or future terminal outcome. Check [ActivationStatus::state_name].
    /// Ending this task detaches the wait without undoing an activation.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{Error, ActivationStatus, guest::{Game, Transport}};
    /// async fn resume(game: Game<impl Transport>) -> Result<ActivationStatus, Error> {
    ///     let ui = game.ui();
    ///     let hero = game.party().controlled().await?;
    ///     let matches = ui.find("GameMenu", "ResumeButton", "button").await?;
    ///     let button = matches.unique()?.ok_or(Error::Unavailable)?.key;
    ///     let key = ui.key().await?;
    ///     let ticket = ui.activate(button, *hero, key).await?;
    ///     ui.wait(ticket).await
    /// }
    /// ```
    pub async fn wait(&self, ticket: ActivationTicket) -> Result<ActivationStatus, Error> {
        let status = self.observe(INAPI_UI_WAIT, ticket).await?;
        if matches!(status.state, ACTIVATION_QUEUED | ACTIVATION_PENDING) {
            return Err(Error::Unavailable);
        }
        Ok(status)
    }
}

macro_rules! platform {
    () => {
        concat!(
            "Steam ",
            reference_build!(),
            ", Vulkan or DX11. Requires one offline local player after WORLD_ENTER returns."
        )
    };
}

macro_rules! errors {
    () => {
        "NoWorld means no running world. Invalid indicates malformed input. Stale indicates an expired or mismatched identity. Unavailable means the operation or reply could not be verified. Never retry an uncertain outcome with a new reservation."
    };
}

query! {
    @emit UI_KEY, Ui::key(&self) -> ActivationKey {
        read(self.0, INAPI_UI_KEY, &[])
    }
    "inapi.ui.key", "reserve", &[], ActivationKey,
    "Reserve one UI activation for repeatable delivery.",
    "let key = game.ui().key()?;",
    platform!(),
    "Keep this reservation with the exact button, tab or model row key and controlled character before submitting.",
    "Use the reservation with inapi.ui.activate, inapi.ui.reveal or inapi.ui.move_item in the same session and world. JSON preserves session and id as decimal strings.",
    concat!(errors!(), " Capacity means Host cannot retain another reservation."),
    "inapi.ui.key",
    guest: ActivationKey {
        decode(&self.0.request(INAPI_UI_KEY, &[]).await?)
    },
    script: "let key = game.ui().key().await?;\nemit(format!(\"{key:?}\"));"
}

query! {
    @emit UI_ACTIVATE, Ui::activate(&self, button: UiKey, actor: Controlled, key: ActivationKey) -> ActivationTicket {
        let input = key.prepare(button, actor, None, None)?;
        key.accepted(read(self.0, INAPI_UI_ACTIVATE, &input)?)
    }
    "inapi.ui.activate", "Fair", &["button", "actor", "key"], ActivationTicket,
    "Fair. Activate Resume or select a Character Panel tab through its Noesis command.",
    r#"let ui = game.ui();
let hero = game.party().controlled()?;
let matches = ui.find("GameMenu", "ResumeButton", "button")?;
if let Some(node) = matches.unique()? {
    let key = ui.key()?;
    let ticket = ui.activate(node.key, *hero, key)?;
    client.log(&format!("{ticket:?}"));
}"#,
    platform!(),
    concat!(
        "For Resume, open the stock keyboard pause menu from an unobstructed HUD and pass the exact visual key from inapi.ui.find. For Inventory, Spellbook or Alchemy, pass the exact row key from inapi.ui.tabs on the open Character Panel. Illithid Powers is observation-only. An ordinary visual search cannot identify a tab option. ",
        "Pass the inapi.party.controlled result including player and the reservation from inapi.ui.key. ",
        "Player zero on the shared visual grants no authority. Host checks the current control, route, visibility, enabled state and blocking windows again on the UI thread."
    ),
    concat!(
        "A ticket records acceptance. Check inapi.ui.status for dispatch and confirmation. ",
        "Repeat delivery with the same reservation and identities retrieves the retained ticket without another submission. Keep JSON generation, id, instance and session as decimal strings."
    ),
    concat!(errors!(), " Selecting an already active tab with a fresh reservation is rejected as Invalid without dispatch. Conflict means a different intent used this reservation or a previous submission remains unresolved. NotControlled indicates lost control. Busy means the action registry is in use."),
    r#"inapi.ui.activate [{"generation":"9007199254740993","id":"4","player":0},{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]"#,
    guest: ActivationTicket {
        let input = key.prepare(button, actor, None, None)?;
        key.accepted(decode(&self.0.request(INAPI_UI_ACTIVATE, &input).await?)?)
    },
    script: concat!(selected!(), r#"let ui = game.ui();
let matches = ui.find("GameMenu", "ResumeButton", "button").await?;
let button = matches.unique()?.ok_or("Resume unavailable")?.key;
let key = ui.key().await?;
emit(format!("{button:?} {:?} {key:?}", *hero));
let ticket = ui.activate(button, *hero, key).await?;
emit(format!("{ticket:?}"));
let result = ui.wait(ticket).await?;
emit(format!("{} {result:?}", result.state_name()));"#)
}

query! {
    @emit UI_REVEAL, Ui::reveal(&self, item: UiItemKey, actor: Controlled, key: ActivationKey) -> ActivationTicket {
        let input = key.prepare(item.owner, actor, Some(item), None)?;
        key.accepted(read(self.0, INAPI_UI_ACTIVATE, &input)?)
    }
    "inapi.ui.reveal", "Fair", &["item", "actor", "key"], ActivationTicket,
    "Fair. Scroll a supported inventory list to a model row by its exact key.",
    r#"use gatekit_sdk::inapi::{UiItemKey, UiKey};
// Replace the entire example key with one returned by ui.items.
let item = UiItemKey {
    owner: UiKey { generation: 9007199254740993, id: 4, player: 0 },
    generation: 9007199254740994, index: 4, uuid: [1; 16],
};
let hero = game.party().controlled()?;
let ui = game.ui();
let key = ui.key()?;
client.log(&format!("{item:?} {:?} {key:?}", *hero));
let ticket = ui.reveal(item, *hero, key)?;
client.log(&format!("{ticket:?}"));"#,
    platform!(),
    concat!(
        "Open the controlled character's keyboard Character Panel with a supported virtualized inventory list. Copy the full model key from inapi.ui.items, the actor from inapi.party.controlled and a reservation from inapi.ui.key. ",
        "The UI owner rechecks control, route, visibility, blocking windows, the current list binding, generation, position and UUID. A container ID cannot identify the target."
    ),
    concat!(
        "The ticket records acceptance. Check inapi.ui.status or await ui.wait(ticket) in a task. Confirmed requires a container bound to the requested row fully inside the list viewport. This is a layout observation, independent of visible pixels. An already visible row can confirm with zero submissions. ",
        "Repeat delivery with the same reservation and identities retrieves the retained ticket. Keep both generations, id, instance and session as decimal strings in JSON."
    ),
    concat!(errors!(), " Conflict means another intent used this reservation or a prior action remains unresolved. NotControlled indicates lost control. Busy means the action registry is in use."),
    r#"inapi.ui.reveal [{"owner":{"generation":"9007199254740993","id":"4","player":0},"generation":"9007199254740994","index":4,"uuid":"01010101-0101-0101-0101-010101010101"},{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]"#,
    guest: ActivationTicket {
        let input = key.prepare(item.owner, actor, Some(item), None)?;
        key.accepted(decode(&self.0.request(INAPI_UI_ACTIVATE, &input).await?)?)
    },
    script: concat!(selected!(), r#"// Replace the entire example key with one returned by ui.items.
let item = UiItemKey {
    owner: UiKey { generation: 9007199254740993, id: 4, player: 0 },
    generation: 9007199254740994, index: 4, uuid: [1; 16],
};
let ui = game.ui();
let key = ui.key().await?;
emit(format!("{item:?} {:?} {key:?}", *hero));
let ticket = ui.reveal(item, *hero, key).await?;
emit(format!("{ticket:?}"));
let result = ui.wait(ticket).await?;
emit(format!("{} {result:?}", result.state_name()));"#)
}

query! {
    @emit UI_MOVE_ITEM, Ui::move_item(&self, item: UiItemKey, from: u32, to: u32, count: u32, actor: Controlled, key: ActivationKey) -> ActivationTicket {
        let input = key.prepare(item.owner, actor, None, Some(InventoryMove { item, from, to, count }))?;
        key.accepted(read(self.0, INAPI_UI_ACTIVATE, &input)?)
    }
    "inapi.ui.move_item", "Fair", &["item", "from", "to", "count", "actor", "key"], ActivationTicket,
    "Fair. Move a full stack to an empty slot in the same inventory.",
    r#"use gatekit_sdk::inapi::{UiItemKey, UiKey};
// Replace the key, source slot and count with one observed row. Choose an empty slot.
let item = UiItemKey {
    owner: UiKey { generation: 9007199254740993, id: 4, player: 0 },
    generation: 9007199254740994, index: 4, uuid: [1; 16],
};
let (from, to, count) = (7, 16, 1);
let hero = game.party().controlled()?;
let ui = game.ui();
let key = ui.key()?;
client.log(&format!("{item:?} {from} {to} {count} {:?} {key:?}", *hero));
let ticket = ui.move_item(item, from, to, count, *hero, key)?;
client.log(&format!("{ticket:?}"));
// Keep the ticket for ui.status on a later callback."#,
    platform!(),
    concat!(
        "Open the controlled character's Inventory tab in the keyboard Character Panel. Use the main inventory's Source or an unfiltered View containing every source row. Leave text fields and close blocking windows. Finish any active drag. Copy the full key, slot and count from one inapi.ui.items row. The key's index identifies a row in the current list. Use its slot for from. Choose a different empty slot for to. Both slots must be in 0..=16. ",
        "Use inapi.party.controlled and inapi.ui.key. Keep both generations, id, instance and session as decimal strings in JSON. No split, merge, swap, trade, hotbar or transfer between inventories."
    ),
    concat!(
        "Check inapi.ui.status or await ui.wait(ticket) in a task. Confirmed requires the client, server and UI to agree on ownership and all positions, including the occupied destination and vacated source. Every count must stay unchanged. Host compares UI counts with the client and server Stack components. A missing Stack is valid only for a count of one. ",
        "Identical delivery with the original reservation returns the retained ticket. To move back after confirmation, read a fresh row for the same UUID and reserve a new key."
    ),
    concat!(errors!(), " Invalid can also indicate an occupied destination or a mismatched stack. Changed indicates conflicting observations. Conflict indicates a reused reservation with different arguments or an unresolved action. NotControlled indicates lost control. Busy indicates contention or an active drag."),
    r#"inapi.ui.move_item [{"owner":{"generation":"9007199254740993","id":"4","player":0},"generation":"9007199254740994","index":4,"uuid":"01010101-0101-0101-0101-010101010101"},7,16,1,{"world":1,"player":1,"uuid":"00112233-4455-6677-8899-aabbccddeeff","instance":"108086395351860760"},{"world":1,"session":"9007199254740993","id":"1"}]"#,
    guest: ActivationTicket {
        let input = key.prepare(item.owner, actor, None, Some(InventoryMove { item, from, to, count }))?;
        key.accepted(decode(&self.0.request(INAPI_UI_ACTIVATE, &input).await?)?)
    },
    script: concat!(selected!(), r#"// Supply a current row key, its slot and count, and an empty destination.
let item = UiItemKey {
    owner: UiKey { generation: 9007199254740993, id: 4, player: 0 },
    generation: 9007199254740994, index: 4, uuid: [1; 16],
};
let (from, to, count) = (7, 16, 1);
let ui = game.ui();
let key = ui.key().await?;
emit(format!("{item:?} {from} {to} {count} {:?} {key:?}", *hero));
let ticket = ui.move_item(item, from, to, count, *hero, key).await?;
emit(format!("{ticket:?}"));
let status = ui.wait(ticket).await?;
emit(format!("{} {status:?}", status.state_name()));
if status.state != ACTIVATION_CONFIRMED || status.dispatched != 1 {
    emit("Move unconfirmed. Do not retry or move back.");
}"#)
}

query! {
    @emit UI_STATUS, Ui::status(&self, ticket: ActivationTicket) -> ActivationStatus {
        self.observe(INAPI_UI_STATUS, ticket)
    }
    "inapi.ui.status", "query", &["ticket"], ActivationStatus,
    "Read the outcome of an activation or use ui.wait in a task.",
    "let check = |ticket| game.ui().status(ticket);",
    platform!(),
    "Use the original ticket in the same session and world.",
    concat!(
        "Queued means accepted. Pending means dispatched. For Resume, Confirmed requires the menu to close, the HUD to return and the keyboard UI to leave Paused with the same controlled hero. For tab selection, Confirmed requires the requested selection and its visible content on the same panel for the same controlled hero. This checks UI state only, independent of simulation time. ",
        "For reveal, Confirmed requires the requested row's bound container fully inside the list viewport. When the row is already in view, dispatched is zero. ",
        "For a move, Confirmed requires one dispatch, the same item and count at the new slot, an empty old slot and unchanged ownership. ",
        "Rejected indicates refusal before dispatch. UnknownCompletion means confirmation was lost after dispatch. Cancelled stops the wait. Check dispatched for the number of submissions. ",
        "After 60 seconds without confirmation the outcome remains unknown. An unresolved submission blocks another activation even across visual generations until positive evidence or world retirement. ",
        "Queue, dispatch and confirmation times are microseconds from acceptance. ui_micros measures UI checks. For a move, client_micros measures client checks and the call, excluding the wait for that phase. Zero means no measurement."
    ),
    errors!(),
    r#"inapi.ui.status [{"world":1,"session":"9007199254740993","id":"2"}]"#,
    guest: ActivationStatus {
        self.observe(INAPI_UI_STATUS, ticket).await
    },
    script: r#"// Supply the original ticket.
let ticket = ActivationTicket { world: 1, session: 1, id: 2 };
let status = game.ui().status(ticket).await?;
emit(format!("{status:?}"));"#
}

query! {
    @emit UI_CANCEL, Ui::cancel(&self, ticket: ActivationTicket) -> ActivationStatus {
        self.observe(INAPI_UI_CANCEL, ticket)
    }
    "inapi.ui.cancel", "cancel", &["ticket"], ActivationStatus,
    "Cancel a queued activation or stop waiting after dispatch.",
    "let cancel = |ticket| game.ui().cancel(ticket);",
    platform!(),
    "Use the original ticket in the same session and world.",
    "Returns the ticket status. Check dispatched. Cancellation after submission cannot undo the command or make a repeat safe.",
    errors!(),
    r#"inapi.ui.cancel [{"world":1,"session":"9007199254740993","id":"2"}]"#,
    guest: ActivationStatus {
        self.observe(INAPI_UI_CANCEL, ticket).await
    },
    script: r#"// Replace all three zeros with the ticket you intend to cancel.
let ticket = ActivationTicket { world: 0, session: 0, id: 0 };
let status = game.ui().cancel(ticket).await?;
emit(format!("{status:?}"));"#
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ActivationKey = ActivationKey {
        world: 1 << 53,
        session: u64::MAX,
        id: (1 << 53) + 1,
    };
    const BUTTON: UiKey = UiKey {
        generation: u64::MAX,
        id: KEY.id + 1,
        player: 0,
    };
    const ACTOR: Controlled = Controlled {
        world: KEY.world,
        instance: KEY.id + 2,
        player: 7,
        uuid: [42; 16],
        revision: 12,
        age_micros: 3,
    };

    #[test]
    fn delivery_binds_both_identities_and_the_reservation_without_sample_metadata() {
        let bytes = KEY.prepare(BUTTON, ACTOR, None, None).unwrap();
        let later = Controlled {
            revision: 13,
            age_micros: 4,
            ..ACTOR
        };
        assert_eq!(KEY.prepare(BUTTON, later, None, None).unwrap(), bytes);
        let request = ActivationRequest {
            button: BUTTON,
            actor: ACTOR.target(),
            player: ACTOR.player,
            reveal: None,
            move_item: None,
        };
        assert_eq!(ActivationRequest::decode_with(&bytes), Some((request, KEY)));
        assert_eq!(&bytes[..8], &BUTTON.generation.to_le_bytes());
        assert_eq!(&bytes[8..16], &BUTTON.id.to_le_bytes());
        assert_eq!(&bytes[16..20], &BUTTON.player.to_le_bytes());
        assert_eq!(&bytes[20..28], &ACTOR.world.to_le_bytes());
        assert_eq!(&bytes[28..44], &ACTOR.uuid);
        assert_eq!(&bytes[44..52], &ACTOR.instance.to_le_bytes());
        assert_eq!(&bytes[52..56], &ACTOR.player.to_le_bytes());
        assert_eq!(&bytes[56..97], &[0; 41]);
        assert_eq!(ActivationKey::decode(&bytes[97..]), Some(KEY));
        for n in 0..bytes.len() {
            assert_eq!(ActivationRequest::decode_with(&bytes[..n]), None);
        }
        assert_eq!(
            ActivationRequest::decode_with(&[&bytes[..], &[0]].concat()),
            None
        );
        assert_eq!(
            KEY.prepare(UiKey { id: 0, ..BUTTON }, ACTOR, None, None),
            Err(Error::Invalid)
        );
        assert_eq!(
            KEY.prepare(BUTTON, Controlled { player: 0, ..ACTOR }, None, None),
            Err(Error::Invalid)
        );
        assert_eq!(
            KEY.prepare(
                BUTTON,
                Controlled {
                    world: KEY.world + 1,
                    ..ACTOR
                },
                None,
                None
            ),
            Err(Error::Stale)
        );
        assert_eq!(
            KEY.accepted(ActivationTicket {
                world: KEY.world,
                session: KEY.session - 1,
                id: KEY.id + 1
            }),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn reveal_binds_owner_and_model_and_rejects_ambiguous_payloads() {
        let item = UiItemKey {
            owner: BUTTON,
            generation: KEY.id + 1,
            index: u32::MAX,
            uuid: [9; 16],
        };
        let bytes = KEY.prepare(BUTTON, ACTOR, Some(item), None).unwrap();
        let (request, reservation) = ActivationRequest::decode_with(&bytes).unwrap();
        assert_eq!(reservation, KEY);
        assert_eq!(request.button, BUTTON);
        assert_eq!(request.reveal, Some(item));
        assert_eq!(request.actor, ACTOR.target());
        assert_eq!(request.player, ACTOR.player);
        assert_eq!(bytes[56], 1);
        assert_eq!(&bytes[57..65], &item.generation.to_le_bytes());
        assert_eq!(&bytes[65..69], &item.index.to_le_bytes());
        assert_eq!(&bytes[69..85], &item.uuid);
        assert_eq!(&bytes[85..97], &[0; 12]);
        assert_eq!(ActivationKey::decode(&bytes[97..]), Some(KEY));
        for n in 0..bytes.len() {
            assert!(ActivationRequest::decode_with(&bytes[..n]).is_none());
        }
        for tag in [0, 2, 255] {
            let mut malformed = bytes;
            malformed[56] = tag;
            assert!(ActivationRequest::decode_with(&malformed).is_none());
        }
        for range in [57..65, 69..85] {
            let mut malformed = bytes;
            malformed[range].fill(0);
            assert!(ActivationRequest::decode_with(&malformed).is_none());
        }
        for changed in [
            UiItemKey {
                owner: UiKey {
                    id: BUTTON.id + 1,
                    ..BUTTON
                },
                ..item
            },
            UiItemKey {
                owner: UiKey {
                    player: 1,
                    ..BUTTON
                },
                ..item
            },
            UiItemKey {
                owner: UiKey {
                    generation: 1,
                    ..BUTTON
                },
                ..item
            },
            UiItemKey {
                generation: 0,
                ..item
            },
            UiItemKey {
                uuid: [0; 16],
                ..item
            },
        ] {
            assert_eq!(
                KEY.prepare(BUTTON, ACTOR, Some(changed), None),
                Err(Error::Invalid)
            );
        }
    }

    #[test]
    fn move_preserves_real_slots_and_refuses_ambiguous_actions() {
        let item = UiItemKey {
            owner: BUTTON,
            generation: KEY.id + 1,
            index: 2,
            uuid: [9; 16],
        };
        let movement = InventoryMove {
            item,
            from: 0,
            to: 16,
            count: 6,
        };
        let bytes = KEY.prepare(BUTTON, ACTOR, None, Some(movement)).unwrap();
        let (request, key) = ActivationRequest::decode_with(&bytes).unwrap();
        assert_eq!(key, KEY);
        assert_eq!(request.move_item, Some(movement));
        assert_eq!(request.reveal, None);
        assert_eq!(bytes[56], 2);
        assert_eq!(&bytes[85..97], &[0, 0, 0, 0, 16, 0, 0, 0, 6, 0, 0, 0]);
        for tag in [0, 1, 3, 255] {
            let mut bad = bytes;
            bad[56] = tag;
            assert!(ActivationRequest::decode_with(&bad).is_none());
        }
        for (from, to, count) in [
            (0, 0, 6),
            (0, 16, 0),
            (0, 16, u32::MAX),
            (17, 16, 6),
            (0, 17, 6),
        ] {
            let bad = InventoryMove {
                item,
                from,
                to,
                count,
            };
            assert_eq!(
                KEY.prepare(BUTTON, ACTOR, None, Some(bad)),
                Err(Error::Invalid)
            );
        }
        assert_eq!(
            KEY.prepare(BUTTON, ACTOR, Some(item), Some(movement)),
            Err(Error::Invalid)
        );
        assert_eq!(
            KEY.prepare(
                UiKey {
                    player: 1,
                    ..BUTTON
                },
                ACTOR,
                None,
                Some(movement)
            ),
            Err(Error::Invalid)
        );
    }

    #[test]
    fn only_consistent_evidence_can_confirm_an_activation() {
        let sent = ActivationStatus {
            state: ACTIVATION_PENDING,
            reason: 0,
            dispatched: 1,
            queue_micros: 9,
            ui_micros: 3,
            client_micros: 0,
            dispatch_micros: 12,
            confirmed_micros: 0,
        };
        let queued = ActivationStatus {
            state: ACTIVATION_QUEUED,
            dispatched: 0,
            dispatch_micros: 0,
            queue_micros: 0,
            ui_micros: 0,
            ..sent
        };
        let confirmed = ActivationStatus {
            state: ACTIVATION_CONFIRMED,
            client_micros: 9,
            confirmed_micros: u64::MAX,
            ..sent
        };
        let already_visible = ActivationStatus {
            state: ACTIVATION_CONFIRMED,
            confirmed_micros: 12,
            queue_micros: 9,
            ui_micros: 3,
            ..queued
        };
        let refused = ActivationStatus {
            state: ACTIVATION_REJECTED,
            reason: Error::Stale as u8,
            ..queued
        };
        let unknown = ActivationStatus {
            state: ACTIVATION_UNKNOWN_COMPLETION,
            reason: Error::Unavailable as u8,
            ..sent
        };
        for status in [
            queued,
            sent,
            confirmed,
            already_visible,
            refused,
            unknown,
            ActivationStatus {
                state: ACTIVATION_CANCELLED,
                ..queued
            },
            ActivationStatus {
                state: ACTIVATION_CANCELLED,
                ..sent
            },
        ] {
            assert_eq!(decode(&encode(Ok(status))), Ok(status));
        }
        for invalid in [
            ActivationStatus {
                confirmed_micros: 0,
                ..already_visible
            },
            ActivationStatus {
                dispatch_micros: 12,
                ..already_visible
            },
            ActivationStatus {
                reason: Error::Stale as u8,
                ..already_visible
            },
            ActivationStatus {
                dispatched: 2,
                ..confirmed
            },
            ActivationStatus {
                confirmed_micros: 11,
                ..confirmed
            },
            ActivationStatus {
                confirmed_micros: 0,
                ..confirmed
            },
            ActivationStatus {
                reason: Error::Busy as u8,
                ..confirmed
            },
            ActivationStatus {
                state: ACTIVATION_PENDING,
                ..confirmed
            },
            ActivationStatus {
                state: ACTIVATION_QUEUED,
                ..sent
            },
            ActivationStatus {
                dispatch_micros: 0,
                ..sent
            },
            ActivationStatus {
                reason: 0,
                ..refused
            },
            ActivationStatus {
                reason: 255,
                ..unknown
            },
            ActivationStatus {
                state: ACTIVATION_REJECTED,
                ..unknown
            },
            ActivationStatus {
                state: ACTIVATION_UNKNOWN_COMPLETION,
                ..refused
            },
            ActivationStatus {
                state: 255,
                ..queued
            },
        ] {
            assert_eq!(
                decode::<ActivationStatus>(&encode(Ok(invalid))),
                Err(Error::Unavailable)
            );
        }
    }
}
