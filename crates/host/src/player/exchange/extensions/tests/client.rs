//! Independent consumer compiled by the Wasmi integration test.
mod shop;
use gatekit_sdk::{
    self as sdk,
    extensions::{
        Contract,
        provider::{Context, Provider},
    },
    inapi::Error,
};
use shop::*;
use std::sync::atomic::{AtomicBool, Ordering};

sdk::service! {
    pub mod order {
        operation: "sample/a/order", generation: 1,
        side: "client", phase: "action", description: "Order twelve items.",
        request Mode { fault: i32 }, response Received { quantity: i32 }
    }
}
const ORDER: Contract<order::Mode, order::Received> =
    sdk::extension!(order, Fair, r#"{"fault":0}"#);
static TRUNCATE: AtomicBool = AtomicBool::new(false);

async fn buy(_: Context, mode: order::Mode) -> Result<order::Received, Error> {
    let read = STOCK.acquire().await?;
    let receipt = SUPPLY.request(supply::Add { amount: 12 }).await?;
    match mode.fault {
        1 => core::arch::wasm32::unreachable(),
        2 => loop {
            std::hint::spin_loop();
        },
        3 => TRUNCATE.store(true, Ordering::Relaxed),
        4 => loop {
            let _ = read.send(stock::Bin { id: 1 }).await?;
        },
        _ => (),
    }
    let quantity = read.send(stock::Bin { id: 1 }).await?.quantity;
    if quantity != receipt.quantity {
        return Err(Error::Changed);
    }
    Ok(order::Received { quantity })
}

fn client() -> Provider<()> {
    let mut p = Provider::new(|_| ());
    p.relay(ORDER, buy);
    p
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_provider(length: i32) -> i32 {
    let n = sdk::wasm_provider!(length, (), client, [order], [stock, supply]);
    n - i32::from(TRUNCATE.swap(false, Ordering::Relaxed))
}
