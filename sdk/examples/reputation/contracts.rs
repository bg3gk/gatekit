use gatekit_sdk::{
    extension,
    extensions::{Contract, Watched},
    service,
};

service! {
    pub mod read {
        operation: "gatekit/reputation/read",
        generation: 1, side: "client", phase: "query",
        description: "Read the controlled character's points in the Lantern Guild (faction 1).",
        request Read { faction: u8 },
        response Score { world: u64, uuid: [u8; 16], instance: u64, value: i32, revision: u64 }
    }
}

pub const READ: Contract<read::Read, read::Score> = extension!(read, Fair, r#"{"faction":1}"#);

service! {
    pub mod score {
        operation: "gatekit/reputation/score",
        generation: 1, side: "client", phase: "query",
        description: "Read Lantern Guild points for one ledger key from read. Unwritten keys start at zero. This does not check character existence.",
        request Target { uuid: [u8; 16], instance: u64 },
        response Score { value: i32, revision: u64 }
    }
}

const TARGET: &str = r#"{"uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1"}"#;
pub const SCORE: Contract<score::Target, score::Score> = extension!(score, Fair, TARGET);

service! {
    pub mod written {
        operation: "gatekit/reputation/written",
        generation: 1, side: "client", phase: "event",
        description: "One Lantern Guild write for the target from read. A zero award also advances revision. Match key and ticket to result.",
        request Target { uuid: [u8; 16], instance: u64 },
        response Fact {
            world: u64, uuid: [u8; 16], instance: u64, before: i32, value: i32,
            revision: u64, key: u64, ticket: u64
        }
    }
}

pub const WRITTEN: Watched<written::Target, written::Fact, score::Target, score::Score> =
    extension!(written, Fair, TARGET).with_query(SCORE);

service! {
    pub mod change {
        operation: "gatekit/reputation/change",
        generation: 1, side: "client", phase: "action",
        description: "Change Lantern Guild points. Copy the target and revision from read. Use a fresh nonzero world key, then check result.",
        request Change {
            world: u64, uuid: [u8; 16], instance: u64,
            revision: u64, amount: i32, key: u64
        },
        response Ticket { ticket: u64 }
    }
}

pub const CHANGE: Contract<change::Change, change::Ticket> = extension!(
    change,
    Cheat,
    r#"{"world":"1","uuid":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1],"instance":"1","revision":"0","amount":12,"key":"1"}"#
);

service! {
    pub mod result {
        operation: "gatekit/reputation/result",
        generation: 1, side: "client", phase: "query",
        description: "Inspect a change by key. Reasons 0 to 5 mean original, replaced, conflict, cancelled, invalid or overflow. Read again for current points.",
        request Lookup { key: u64 },
        response Outcome {
            ticket: u64, before: i32, original: i32, decided: i32,
            reason: u8, applied: u8, value: i32, revision: u64, votes: u32
        }
    }
}

pub const RESULT: Contract<result::Lookup, result::Outcome> =
    extension!(result, Fair, r#"{"key":"1"}"#);
