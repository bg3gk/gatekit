//! On the Appearance page, use Next Identity and then Previous Identity.
//! The example observes both choices and repeats the same round trip once.
mod flow;

use flow::Editor;
use gatekit_sdk::inapi::{Creation, Error};

fn repeat(editor: &Editor, original: &Creation, alternate: &Creation) -> Result<(), Error> {
    let changed = editor.step(original, "NextIdentity", alternate)?;
    editor.step(&changed, "PrevIdentity", original)?;
    Ok(())
}

/// # Safety
/// Host supplies its immutable, process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const gatekit_sdk::Api) -> i32 {
    // SAFETY: the host owns the API table for the lifetime of this plugin.
    unsafe { flow::init(api, repeat) }
}
