//! Lab only. No game API. Return the PID which actually executes this export.
#[unsafe(no_mangle)]
pub extern "system" fn GateKitHostPid() -> u32 {
    std::process::id()
}
