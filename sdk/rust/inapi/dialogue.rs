//! Native, nonblocking observations of the local player's dialogue.
use super::*;
use crate::{
    INAPI_DIALOGUE_NEXT, INAPI_DIALOGUE_READ, INAPI_DIALOGUE_STATUS, INAPI_DIALOGUE_STOP,
    INAPI_DIALOGUE_SUBMIT, INAPI_DIALOGUE_WATCH,
};

/// One observed state of the controlled actor's dialogue.
#[derive(Clone, Debug, PartialEq)]
pub struct Dialogue {
    /// Opaque Host key for this state. Request at most one action against it.
    pub revision: u64,
    pub actor: Target,
    pub player: u32,
    /// The game can reuse an instance across multiple questions.
    pub instance: i32,
    /// Current node UUID in canonical order, or all zero when unavailable.
    pub node: [u8; 16],
    pub show_answers: bool,
    /// A single skip is eligible at this observation. Dispatch checks again.
    pub can_skip: bool,
    /// A separate modal page blocks dialogue input.
    pub modal: bool,
    /// An ActiveRoll is present for this participant. It may still be blocked.
    pub roll: bool,
    /// Verified check for this actor, instance and node. Presence of the
    /// roll page alone does not establish its identity or readiness.
    pub check: Option<ActiveRoll>,
    pub text: String,
    /// Rows can exist before presentation. Check show_answers and enabled.
    pub answers: Vec<DialogueAnswer>,
}

/// One answer in a single dialogue revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogueAnswer {
    /// The model's AnswerIdx. An index may be reused by a later question.
    pub index: u32,
    /// Use this exact UUID with the enclosing revision to answer.
    pub node: [u8; 16],
    pub enabled: bool,
    pub text: String,
}

crate::__gatekit_record! {
    /// A reader owned by this package generation. Release with [DialogueClient::stop].
    #[must_use]
    DialogueWatch { id: u64 }
}
crate::__gatekit_record! {
    /// Admission receipt. Read [DialogueClient::status] for dispatch evidence.
    #[must_use]
    DialogueTicket { id: u64 }
}

impl Reply for DialogueWatch {
    fn valid(&self) -> bool {
        self.id != 0
    }
}
impl Reply for DialogueTicket {
    fn valid(&self) -> bool {
        self.id != 0
    }
}

/// A dialogue check at one UI observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveRoll {
    /// Native phase. Use the advertised action for eligibility.
    pub phase: u8,
    /// Difficulty Class.
    pub difficulty: u8,
    /// Localized skill label. Compare the node key for identity.
    pub skill: String,
    /// Localized ability label, empty when absent.
    pub ability: String,
    /// Whether the game reports that the animation was skipped.
    pub skipped: bool,
    /// The supported command currently available, if any.
    pub action: Option<RollAction>,
    /// The game's outcome, once known.
    pub result: Option<RollResult>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RollResult {
    pub total: i32,
    /// Use this directly. Comparing the total to the DC can miss critical rolls.
    pub success: bool,
}

/// One player decision on the active check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RollAction {
    /// Acknowledge the blocking tutorial.
    Tutorial = 1,
    /// Roll once.
    Start = 2,
    /// Shorten the animation without choosing a follow-up.
    Accelerate = 3,
    /// Accept the observed outcome and continue the conversation.
    Continue = 4,
}

impl RollAction {
    /// Required native phase. This alone gives no permission to act.
    pub const fn phase(self) -> u8 {
        match self {
            Self::Tutorial | Self::Start => 1,
            Self::Accelerate => 3,
            Self::Continue => 5,
        }
    }

    fn decode(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Tutorial,
            2 => Self::Start,
            3 => Self::Accelerate,
            4 => Self::Continue,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogueCommand {
    Skip,
    /// The selected answer node in canonical UUID order.
    Answer([u8; 16]),
    Roll(RollAction),
}

/// Request one command against the given observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DialogueAction {
    pub revision: u64,
    pub command: DialogueCommand,
}

impl DialogueAction {
    pub const SIZE: usize = 25;

    /// Decode one dialogue revision and command, including the node when required.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (rev, rest) = bytes.split_at_checked(8)?;
        let revision = u64::from_le_bytes(rev.try_into().ok()?);
        let (&tag, node) = rest.split_first()?;
        let node: [u8; 16] = node.try_into().ok()?;
        let command = match (tag, node == [0; 16]) {
            (0, true) => DialogueCommand::Skip,
            (5, false) => DialogueCommand::Answer(node),
            (_, true) => DialogueCommand::Roll(RollAction::decode(tag)?),
            _ => return None,
        };
        (revision != 0).then_some(Self { revision, command })
    }

    fn bytes(self) -> Result<[u8; Self::SIZE], Error> {
        if self.revision == 0 || self.command == DialogueCommand::Answer([0; 16]) {
            return Err(Error::Invalid);
        }
        let mut input = [0; Self::SIZE];
        input[..8].copy_from_slice(&self.revision.to_le_bytes());
        match self.command {
            DialogueCommand::Skip => {}
            DialogueCommand::Answer(node) => {
                input[8] = 5;
                input[9..].copy_from_slice(&node);
            }
            DialogueCommand::Roll(action) => input[8] = action as u8,
        }
        Ok(input)
    }
}

/// Dispatch status. A subsequent dialogue observation establishes the effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogueStatus {
    Pending,
    Dispatched,
    Rejected(Error),
    /// Delivery may have occurred. Do not resubmit.
    Unknown,
}

#[doc(hidden)]
pub fn encode_dialogue_status(result: Result<DialogueStatus, Error>) -> Vec<u8> {
    match result {
        Err(error) => vec![error as u8],
        Ok(DialogueStatus::Pending) => vec![0, 0, 0],
        Ok(DialogueStatus::Dispatched) => vec![0, 1, 0],
        Ok(DialogueStatus::Rejected(error)) => vec![0, 2, error as u8],
        Ok(DialogueStatus::Unknown) => vec![0, 3, 0],
    }
}

fn decode_status(bytes: &[u8]) -> Result<DialogueStatus, Error> {
    Ok(match payload(bytes)? {
        [0, 0] => DialogueStatus::Pending,
        [1, 0] => DialogueStatus::Dispatched,
        [2, code] => DialogueStatus::Rejected(Error::from_status(*code).ok_or(Error::Unavailable)?),
        [3, 0] => DialogueStatus::Unknown,
        _ => return Err(Error::Unavailable),
    })
}

mod wire;
pub use wire::{DIALOGUE_MAX_BYTES, encode_dialogue};

/// Access to a single local user's keyboard dialogue on the reference Steam build.
///
/// After world entry, keep the [DialogueWatch] between native callbacks.
/// Runs offline with the keyboard UI on Vulkan and DX11.
///
/// | Method | Use |
/// | --- | --- |
/// | [Self::read] | Request an independent UI sample, then collect it on a later callback. |
/// | [Self::watch] | Subscribe to the current state and later changes. |
/// | [Self::next] | Consume one update, including the game's [RollResult] when available. |
/// | [Self::submit] | Request one [DialogueCommand] for the observed revision. |
/// | [Self::status] | Check dispatch independently of the observed effect. |
/// | [Self::stop] | Release the subscription and discard unread updates. |
///
/// Compare actor, player, instance and node on each update. Check
/// [ActiveRoll::action] again after [RollAction::Tutorial]. The first
/// observation can precede the modal. [RollAction::Accelerate] is optional.
/// Wait for the player's decision before requesting [RollAction::Continue].
#[derive(Clone, Copy)]
pub struct DialogueClient(Client);

impl Game {
    /// Read, follow or act on the current conversation.
    pub fn dialogue(&self) -> DialogueClient {
        DialogueClient(self.0)
    }
}

impl DialogueClient {
    fn sample(&self, key: u32, input: &[u8]) -> Result<Option<Dialogue>, Error> {
        let mut bytes = vec![0; DIALOGUE_MAX_BYTES];
        wire::decode(request(self.0, key, input, &mut bytes)?)
    }

    /// Request an independent UI observation. Busy means pending or occupied.
    /// Collect on a later callback. None means no active dialogue was observed.
    pub fn read(&self) -> Result<Option<Dialogue>, Error> {
        self.sample(INAPI_DIALOGUE_READ, &[])
    }

    /// Register for the initial sample and subsequent changes at the UI source.
    pub fn watch(&self) -> Result<DialogueWatch, Error> {
        read(self.0, INAPI_DIALOGUE_WATCH, &[])
    }

    /// Consume one observation. Busy means no delivery yet or contention.
    /// After a gap (Changed), start over with a fresh reader.
    pub fn next(&self, watch: DialogueWatch) -> Result<Option<Dialogue>, Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        self.sample(INAPI_DIALOGUE_NEXT, &watch.id.to_le_bytes())
    }

    /// Release this reader and discard queued updates.
    pub fn stop(&self, watch: DialogueWatch) -> Result<(), Error> {
        if !watch.valid() {
            return Err(Error::Invalid);
        }
        let echo: DialogueWatch = read(self.0, INAPI_DIALOGUE_STOP, &watch.id.to_le_bytes())?;
        if echo != watch {
            return Err(Error::Stale);
        }
        Ok(())
    }

    /// Request one native command. Never resubmit after a lost reply.
    pub fn submit(&self, action: DialogueAction) -> Result<DialogueTicket, Error> {
        let input = action.bytes()?;
        let mut bytes = [0; 1 + DialogueTicket::SIZE];
        let reply = request(self.0, INAPI_DIALOGUE_SUBMIT, &input, &mut bytes)
            .map_err(|_| Error::OutcomeUnknown)?;
        decode_fixed(reply).ok_or(Error::OutcomeUnknown)?
    }

    /// Inspect a ticket independently of the watch. Dispatched means the
    /// command ran. Check the next observed phase before taking another action.
    pub fn status(&self, ticket: DialogueTicket) -> Result<DialogueStatus, Error> {
        if !ticket.valid() {
            return Err(Error::Invalid);
        }
        let mut bytes = [0; 3];
        decode_status(request(
            self.0,
            INAPI_DIALOGUE_STATUS,
            &ticket.id.to_le_bytes(),
            &mut bytes,
        )?)
    }
}

#[cfg(test)]
mod tests;
