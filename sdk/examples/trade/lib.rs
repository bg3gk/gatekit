//! In an empty Barter, double-click one positive-price, single trader item.
//! Double-click it again in the offer, then let the example repeat both moves.
mod flow;

use flow::{Barter, action, empty, note, single_offer};
use gatekit_sdk::inapi::Error;

fn repeat(barter: &Barter) -> Result<(), Error> {
    let mut base = loop {
        if let Some(page) = barter.observation()?.filter(empty) {
            break page;
        }
    };
    note("Double-click a single item in the trader's inventory.");
    let offered = barter.wait_for(&mut base, true, None)?;
    let item = single_offer(&offered).ok_or(Error::Changed)?;
    note("Double-click the same item in the trader's offer.");
    let mut page = barter.wait_for(&mut base, false, Some(item))?;
    for add in [true, false] {
        let ticket = barter.api.submit(action(&page, item)?)?;
        barter.dispatched(ticket)?;
        page = barter.wait_for(&mut base, add, Some(item))?;
    }
    note("Returned the item and checked both inventories and balances.");
    Ok(())
}

/// # Safety
/// Host supplies its immutable, process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const gatekit_sdk::Api) -> i32 {
    // SAFETY: the table comes directly from Host.
    unsafe { flow::init(api, repeat) }
}
