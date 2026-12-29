use gatekit_sdk::{extension, extensions::Contract, service};

service! {
    pub mod vote {
        operation: "gatekit/reputation/vote",
        generation: 1, side: "client", phase: "query",
        description: "Read a recorded proposal by key and zero-based index. Owner is zero-padded ASCII. Kinds 0 to 3 mean abstain, replace, cancel or invalid.",
        request Lookup { key: u64, index: u32 },
        response Vote { owner: [u8; 128], token: u64, kind: u8, value: i32 }
    }
}

pub const VOTE: Contract<vote::Lookup, vote::Vote> =
    extension!(vote, Fair, r#"{"key":"1","index":0}"#);
