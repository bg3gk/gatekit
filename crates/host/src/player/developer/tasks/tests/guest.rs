//! Minimal Rust task fixture. Only the Host fixtures send these exact rows.
use std::ptr;

static mut BUFFER: [u8; 65536] = [0; 65536];
static mut COUNT: u32 = 0;

#[cfg(wasi_fixture)]
#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    fn sched_yield() -> i32;
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_buffer() -> *mut u8 {
    ptr::addr_of_mut!(BUFFER).cast()
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_task(len: i32) -> i32 {
    #[cfg(wasi_fixture)]
    unsafe {
        sched_yield();
    }
    #[cfg(memory_fixture)]
    assert_ne!(core::arch::wasm32::memory_grow::<0>(65), usize::MAX);
    // The test instance has no imports, threads or reentrant calls.
    let input = unsafe { std::slice::from_raw_parts(gatekit_buffer(), len as usize) };
    let resumed = input.first() == Some(&0);
    let row = if resumed {
        ""
    } else {
        std::str::from_utf8(input).unwrap()
    };
    if cfg!(fast_loop) || cfg!(bad_read) && !resumed || cfg!(resume_loop) && resumed {
        return send(r#"{"wait":"inapi","args":[11,[]],"output":""}"#);
    }
    let count;
    let (wait, output) = if resumed {
        if cfg!(bad_read) {
            assert!(input.starts_with(&[0, 11, 0, 0, 0, 2]));
            ("error", "Unavailable")
        } else if cfg!(exhaust_action) {
            panic!("trap on action completion")
        } else if cfg!(exhaust) {
            loop {
                std::hint::spin_loop();
            }
        } else {
            ("done", "observed")
        }
    } else if row.contains("\"event\":\"Start\"") {
        ("world", "")
    } else if row.contains("\"event\":\"Ready\"") {
        ("next", "")
    } else if row.contains("\"event\":\"WorldEntered\"") {
        ("world", "entered")
    } else if row.contains("\"event\":\"WorldLeft\"") {
        ("world", "left")
    } else if row.contains("\"event\":\"Gap\"") {
        ("error", "history gap")
    } else if row.contains("\"amount\":2") {
        panic!("expected trap")
    } else if row.contains("\"amount\":3") {
        loop {
            std::hint::spin_loop()
        }
    } else {
        assert!(row.contains("\"event\":\"Fact\""));
        count = unsafe {
            COUNT += 1;
            { COUNT }.to_string()
        };
        ("next", count.as_str())
    };
    let response = format!(r#"{{"wait":"{wait}","output":"{output}"}}"#);
    send(&response)
}

fn send(response: &str) -> i32 {
    assert!(response.len() <= 65536);
    unsafe {
        ptr::copy_nonoverlapping(response.as_ptr(), gatekit_buffer(), response.len());
    }
    response.len() as i32
}
