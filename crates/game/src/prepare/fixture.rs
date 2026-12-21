//! Rust guest compiled by the Prepare integration test.
#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

static mut SCRATCH: [u8; 65536] = [0; 65536];
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn undeclared() -> u32;
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_buffer() -> u32 {
    (&raw mut SCRATCH).cast::<u8>() as u32
}

#[cfg_attr(optional, unsafe(export_name = "gatekit:prepare@1?conditional"))]
#[cfg_attr(ordinary, unsafe(export_name = "gatekit:example@1"))]
#[cfg_attr(
    not(any(optional, ordinary)),
    unsafe(export_name = "gatekit:prepare@1")
)]
pub extern "C" fn prepare(len: u32) -> u32 {
    let expected = include_bytes!(env!("EXPECTED"));
    let output = include_bytes!(env!("OUTPUT"));
    // SAFETY: the host lends the guest its complete scratch area during this call.
    let bytes = unsafe { &mut *(&raw mut SCRATCH) };
    if &bytes[..len as usize] != expected {
        core::arch::wasm32::unreachable();
    }
    match option_env!("FAULT") {
        // Deliberately rejected by static validation.
        Some("import") => return unsafe { undeclared() },
        Some("loop") => loop {
            core::hint::spin_loop()
        },
        Some("grow") => {
            return core::arch::wasm32::memory_grow::<0>(256) as u32;
        }
        Some("oversize") => return 65537,
        Some("compute") => {
            for _ in 0..1_000_000 {
                // SAFETY: this byte remains inside the current scratch loan.
                unsafe { core::ptr::read_volatile(bytes.as_ptr()) };
            }
        }
        _ => {}
    }
    bytes[..output.len()].copy_from_slice(output);
    output.len() as u32
}
