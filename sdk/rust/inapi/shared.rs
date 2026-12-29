/// Maximum packed section response length in bytes.
pub const SUMMARY_VALUE: usize = 128;

crate::__gatekit_record! {
    /// Reserved routing key for a summary event. Zero status denotes a value.
    SummaryKey { summary_world: u64, uuid: [u8; 16], instance: u64, status: u8 }
}

crate::__gatekit_record! {
    /// Through this position the reader has received a snapshot or updates.
    ReactionCursor { world: u64, session: u64, id: u64, position: u64 }
}

crate::__gatekit_record! {
    /// A single reader owned by the subscribing package or developer client.
    ReactionSubscription { world: u64, session: u64, id: u64 }
}

impl ReactionSubscription {
    /// Check for nonzero world, session and reader IDs. Host checks lifetime.
    pub fn valid(&self) -> bool {
        self.world != 0 && self.session != 0 && self.id != 0
    }
}

impl ReactionCursor {
    /// Identify the reader independently of its current position.
    pub fn subscription(self) -> ReactionSubscription {
        ReactionSubscription {
            world: self.world,
            session: self.session,
            id: self.id,
        }
    }

    /// Check the reader identity. A position of zero is allowed.
    pub fn valid(&self) -> bool {
        self.subscription().valid()
    }
}

crate::__gatekit_record! {
    /// An entity identity scoped to the current session and world.
    Target {
        world: u64,
        uuid: [u8; 16],
        instance: u64,
    }
}

impl Target {
    /// Format the entity UUID for comparison with game data.
    pub fn uuid(&self) -> String {
        format_uuid(self.uuid)
    }
}

/// Format canonical UUID bytes returned by a game query.
pub fn format_uuid(uuid: [u8; 16]) -> String {
    let n = u128::from_be_bytes(uuid);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        n >> 96,
        (n >> 80) as u16,
        (n >> 64) as u16,
        (n >> 48) as u16,
        n & 0xffff_ffff_ffff
    )
}

/// Why a request failed or an observation could not be verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Error {
    NoWorld = 1,
    Unavailable = 2,
    Ambiguous = 3,
    /// A saved identity or its world no longer matches.
    Stale = 4,
    /// Two samples differ despite matching identity, or an extension
    /// stream lost history. No values are returned.
    Changed = 5,
    /// A list would exceed its row limit or no more tickets can be retained.
    Capacity = 6,
    /// Invalid query arguments, such as a negative radius.
    Invalid = 7,
    /// The player no longer controls this actor.
    NotControlled = 8,
    /// The container was already open before dispatch.
    AlreadyOpen = 9,
    /// A previous request prevents safe dispatch.
    Busy = 10,
    /// A verified lock prevented this action.
    Locked = 11,
    /// A reserved key already identifies a different request.
    Conflict = 12,
    /// A downstream action may have committed before delivery failed.
    /// Read the provider's receipt by key. Never resubmit automatically.
    OutcomeUnknown = 13,
    /// The operation produced an inconsistent reply or failed internally.
    Internal = 14,
}

impl Error {
    /// Recognized nonzero status codes on the native wire.
    pub fn from_status(code: u8) -> Option<Self> {
        Some(match code {
            1 => Self::NoWorld,
            2 => Self::Unavailable,
            3 => Self::Ambiguous,
            4 => Self::Stale,
            5 => Self::Changed,
            6 => Self::Capacity,
            7 => Self::Invalid,
            8 => Self::NotControlled,
            9 => Self::AlreadyOpen,
            10 => Self::Busy,
            11 => Self::Locked,
            12 => Self::Conflict,
            13 => Self::OutcomeUnknown,
            14 => Self::Internal,
            _ => return None,
        })
    }

    /// Stable diagnostic used by the developer console.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoWorld => "NoWorld",
            Self::Unavailable => "Unavailable",
            Self::Ambiguous => "Ambiguous",
            Self::Stale => "Stale",
            Self::Changed => "Changed",
            Self::Capacity => "Capacity",
            Self::Invalid => "Invalid",
            Self::NotControlled => "NotControlled",
            Self::AlreadyOpen => "AlreadyOpen",
            Self::Busy => "Busy",
            Self::Locked => "Locked",
            Self::Conflict => "Conflict",
            Self::OutcomeUnknown => "OutcomeUnknown",
            Self::Internal => "Internal",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for Error {}

impl From<Error> for String {
    fn from(error: Error) -> Self {
        error.as_str().to_owned()
    }
}
