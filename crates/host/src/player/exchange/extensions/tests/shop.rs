//! One shared declaration for the native and Wasm fixtures.
use gatekit_sdk::{
    self as sdk,
    extensions::{Contract, Watched},
};

sdk::service! {
    pub mod adjust {
        operation: "sample/shop/adjust", generation: 1,
        side: "client", phase: "transform", description: "Replace the signed unit change.",
        request Change { original: i32 }, response Vote { kind: u8, value: i32 }
    }
}
sdk::service! {
    pub mod supply {
        operation: "sample/shop/supply", generation: 1,
        side: "client", phase: "action", description: "Add units of stock.",
        request Add { amount: i32 }, response Receipt { quantity: i32 }
    }
}
sdk::service! {
    pub mod stock {
        operation: "sample/shop/stock", generation: 1,
        side: "client", phase: "query", description: "Read the unit count for one bin.",
        request Bin { id: u32 }, response Count { quantity: i32 }
    }
}
pub const ADJUST: Contract<adjust::Change, adjust::Vote> =
    sdk::extension!(adjust, Fair, r#"{"original":12}"#, cancel);
pub const SUPPLY: Contract<supply::Add, supply::Receipt> =
    sdk::extension!(supply, Fair, r#"{"amount":12}"#);
pub const STOCK: Contract<stock::Bin, stock::Count> = sdk::extension!(stock, Fair, r#"{"id":1}"#);
sdk::service! {
    pub mod supplied {
        operation: "sample/shop/supplied", generation: 1,
        side: "client", phase: "event", description: "Units added to a bin.",
        request Bin { id: u32 }, response Fact { delta: i32 }
    }
}
pub const SUPPLIED: Watched<supplied::Bin, supplied::Fact, stock::Bin, stock::Count> =
    sdk::extension!(supplied, Fair, r#"{"id":1}"#).with_query(STOCK);
