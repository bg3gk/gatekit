//! Shared by the Host test and two separately compiled guest packages.
pub const STATUS: u8 = 0;
pub const EVENTS: u8 = 1;
pub const WATCH: u8 = 2;
pub const STOP_EVENTS: u8 = 3;
pub const STOP_WATCH: u8 = 4;
pub const CANCEL_IN_FLIGHT: u8 = 5;
pub const OTHER_BIN: u8 = 6;
pub const TRAP: u8 = 7;
pub const FUEL: u8 = 8;
pub const MEMORY: u8 = 9;
pub const QUERY: u8 = 10;
pub const WRITE_THEN_TRAP: u8 = 11;
pub const ANOTHER_KEY: u8 = 12;
pub const BEFORE_PARK: u8 = 13;
pub const OLD_POSITION: u8 = 14;
pub const WRITE_ONCE: u8 = 15;
pub const AFTER_REJECTION: u8 = 16;

macro_rules! declare {
    ($id:literal) => {
        gatekit_sdk::service! {
            pub mod follow {
                operation: $id, generation: 1, side: "client", phase: "action",
                description: "Observe stock notifications or inspect the listener.",
                request Command { mode: u8 },
                response Status {
                    facts: u32, total: i32, entries: u32, exits: u32,
                    initial: i32, transition: i32, fresh: i32,
                    token: u64, position: u64, call: u64,
                    drops: u32, error: u8,
                }
            }
        }
    };
}
pub(super) use declare;
