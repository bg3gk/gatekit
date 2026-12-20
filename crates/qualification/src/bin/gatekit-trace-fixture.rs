//! Owned deterministic target for instruction and memory trace qualification.

use std::{
    ffi::c_void,
    io::{self, Write},
    ptr,
};

const ITERATIONS: u32 = 256;
const SEED: u64 = 7;
const EXPECTED_FINAL: u64 = 903;
const EXPECTED_SUM: u64 = 116_736;

#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_trace_fixture_even(value: u64) -> u64 {
    value.wrapping_add(2)
}

#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_trace_fixture_odd(value: u64) -> u64 {
    value.wrapping_add(5)
}

#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_trace_fixture_action(value: u32) -> u32 {
    std::hint::black_box(value).rotate_left(13)
}

#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_trace_fixture_loop(value: &mut u64, iterations: u32) -> u64 {
    let address = ptr::from_mut(value);
    let mut checksum = 0u64;
    for index in 0..iterations {
        // The unique mutable borrow supplies live, aligned storage, and each
        // operation stays within that one u64 for the duration of the call.
        let prior = unsafe { ptr::read_volatile(address) };
        let next = if std::hint::black_box(index & 1) == 0 {
            gatekit_trace_fixture_even(prior)
        } else {
            gatekit_trace_fixture_odd(prior)
        };
        unsafe { ptr::write_volatile(address, next) };
        checksum = checksum.wrapping_add(next);
    }
    checksum
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetCurrentThreadId() -> u32;
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => run_fixture(false),
        [mode] if mode == "--wait" => run_fixture(true),
        [mode] if mode == "--worker-thread" => {
            let main_tid = unsafe { GetCurrentThreadId() };
            println!("main_thread_id={main_tid}");
            std::thread::Builder::new()
                .spawn(|| run_fixture(false))?
                .join()
                .map_err(|_| io::Error::other("Trace worker panicked"))?
        }
        [mode] if mode == "--two-windows" => {
            wait_for_line("first-ready")?;
            run_fixture(false)?;
            wait_for_line("first-complete")?;
            wait_for_line("second-ready")?;
            std::thread::Builder::new()
                .spawn(|| run_fixture(false))?
                .join()
                .map_err(|_| io::Error::other("Trace worker panicked"))??;
            wait_for_line("second-complete")
        }
        [mode] if mode == "--ab-windows" => ab_windows(),
        _ => Err(io::Error::other(
            "Expected no arguments, --wait, --worker-thread, --two-windows, or --ab-windows",
        )),
    }
}

fn ab_windows() -> io::Result<()> {
    let pc = gatekit_trace_fixture_action as *const () as usize;
    println!("action_pc={pc:x}");
    for pair in 1..=3 {
        for (label, action) in [("control", false), ("action", true)] {
            wait_for_line(&format!("{label}-{pair}-ready"))?;
            run_fixture(false)?;
            if action {
                for value in 0..64 {
                    std::hint::black_box(gatekit_trace_fixture_action(value));
                }
            }
            wait_for_line(&format!("{label}-{pair}-complete"))?;
        }
    }
    Ok(())
}

fn run_fixture(wait: bool) -> io::Result<()> {
    let mut value = SEED;
    // A null name selects this executable, which remains mapped for its
    // lifetime. GetCurrentThreadId takes no pointers and runs on this thread.
    let (base, tid) = unsafe { (GetModuleHandleW(ptr::null()) as usize, GetCurrentThreadId()) };
    if base == 0 {
        return Err(io::Error::last_os_error());
    }
    println!(
        "schema=gatekit-trace-fixture-v1\npid={}\nthread_id={tid}\nloaded_image_base=0x{base:x}\ndata_address={:p}\naccess_width=8\nexpected_loads={ITERATIONS}\nexpected_stores={ITERATIONS}\nexpected_even={}\nexpected_odd={}\nexpected_final={EXPECTED_FINAL}\nexpected_checksum={EXPECTED_SUM}",
        std::process::id(),
        ptr::from_ref(&value),
        ITERATIONS / 2,
        ITERATIONS / 2
    );
    for (name, address) in [
        ("loop", gatekit_trace_fixture_loop as *const () as usize),
        ("even", gatekit_trace_fixture_even as *const () as usize),
        ("odd", gatekit_trace_fixture_odd as *const () as usize),
    ] {
        let rva = address
            .checked_sub(base)
            .ok_or_else(|| io::Error::other("Fixture code is outside its image"))?;
        println!("{name}_pc=0x{address:x}\n{name}_rva=0x{rva:x}");
    }
    if wait {
        wait_for_line("ready")?;
    }
    let checksum = gatekit_trace_fixture_loop(&mut value, ITERATIONS);
    println!("actual_final={value}\nactual_checksum={checksum}");
    if (value, checksum) != (EXPECTED_FINAL, EXPECTED_SUM) {
        return Err(io::Error::other(
            "Fixture checksum or final value differs from the expected result",
        ));
    }
    if wait {
        wait_for_line("complete")?;
    }
    Ok(())
}

fn wait_for_line(phase: &str) -> io::Result<()> {
    println!("phase={phase}");
    io::stdout().flush()?;
    if io::stdin().read_line(&mut String::new())? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Fixture control input closed",
        ));
    }
    Ok(())
}
