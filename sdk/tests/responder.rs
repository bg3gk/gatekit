//! Compile twice as a cdylib. The resident imports the example service.
//! The replacement exports just its pure function and layout declaration.
include!("../examples/first/lamp.rs");

fn adjust(input: lamp::Lamp) -> lamp::Adjustment {
    let scale = if cfg!(resident) { 0.5 } else { 0.25 };
    lamp::Adjustment {
        brightness: input.brightness * scale,
    }
}

#[cfg(resident)]
#[unsafe(no_mangle)]
/// # Safety
/// Host supplies a process-lifetime API table during initialization.
pub unsafe extern "C" fn GateKitPluginInit(api: *const gatekit_sdk::Api) -> i32 {
    let Some(client) = (unsafe { gatekit_sdk::Client::new(api) }) else {
        return 1;
    };
    let service = gatekit_sdk::import_service!(lamp, "Startup brightness");
    i32::from(!client.respond(service, gatekit_sdk::replaceable_handler!(lamp, adjust)))
}

#[cfg(not(resident))]
gatekit_sdk::native_responder!(lamp, adjust);
