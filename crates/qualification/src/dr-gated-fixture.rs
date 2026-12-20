// Build this file directly with rustc. The client form links the pinned
// DynamoRIO import library and has no role in the ordinary Cargo build.
#[cfg(not(gatekit_dr_client))]
fn main() -> std::io::Result<()> {
    for _ in 0..10 {
        gatekit_fixture_work();
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == "--interactive")
    {
        return interactive();
    }
    gatekit_fixture_start();
    for _ in 0..32 {
        gatekit_fixture_work();
    }
    gatekit_fixture_stop();
    for _ in 0..12 {
        gatekit_fixture_work();
    }
    Ok(())
}

#[cfg(not(gatekit_dr_client))]
fn interactive() -> std::io::Result<()> {
    use std::io::{self, Write};
    let mut input = String::new();
    let steps = [
        ("begin", "active"),
        ("work", "window_work_complete"),
        ("end", "inactive"),
        ("finish", "finished"),
    ];
    println!("gatekit_operator pid={} phase=ready", std::process::id());
    io::stdout().flush()?;
    for (expected, phase) in steps {
        input.clear();
        let length = io::stdin().read_line(&mut input)?;
        if length == 0 || input.trim_end_matches(['\r', '\n']) != expected {
            return Err(io::Error::other(format!("Expected command {expected}")));
        }
        match expected {
            "begin" => gatekit_fixture_start(),
            "work" => {
                for _ in 0..32 {
                    gatekit_fixture_work();
                }
            }
            "end" => gatekit_fixture_stop(),
            "finish" => {
                for _ in 0..12 {
                    gatekit_fixture_work();
                }
            }
            _ => unreachable!(),
        }
        println!("gatekit_operator phase={phase}");
        io::stdout().flush()?;
    }
    Ok(())
}

#[cfg(not(gatekit_dr_client))]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_fixture_start() {
    std::hint::black_box(1);
}

#[cfg(not(gatekit_dr_client))]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_fixture_work() {
    std::hint::black_box(2);
}

#[cfg(not(gatekit_dr_client))]
#[unsafe(no_mangle)]
#[inline(never)]
extern "C" fn gatekit_fixture_stop() {
    std::hint::black_box(3);
}

#[cfg(gatekit_dr_client)]
mod client {
    use std::ffi::{c_char, c_void};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    type Opaque = *mut c_void;
    type Block = unsafe extern "C" fn(Opaque, Opaque, Opaque, bool, bool) -> u32;
    static START: AtomicUsize = AtomicUsize::new(0);
    static WORK: AtomicUsize = AtomicUsize::new(0);
    static STOP: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static HITS: AtomicUsize = AtomicUsize::new(0);
    static OUTSIDE: AtomicUsize = AtomicUsize::new(0);
    static READY: AtomicBool = AtomicBool::new(false);

    // DynamoRIO 11.3.0 headers, Windows x64. module_data_t starts with
    // a union whose handle member is a pointer on Windows.
    #[link(name = "dynamorio")]
    unsafe extern "C" {
        fn dr_get_main_module() -> *mut Opaque;
        fn dr_free_module_data(data: *mut Opaque);
        fn dr_get_proc_address(module: Opaque, name: *const c_char) -> Opaque;
        fn dr_register_bb_event(callback: Block);
        fn dr_register_exit_event(callback: extern "C" fn());
        fn instrlist_first_app(list: Opaque) -> Opaque;
        fn dr_insert_clean_call(
            context: Opaque,
            list: Opaque,
            where_: Opaque,
            callee: Opaque,
            save_float: bool,
            num_args: u32,
            ...
        );
        fn dr_printf(format: *const c_char, ...);
    }

    #[unsafe(no_mangle)]
    pub static _USES_DR_VERSION_: i32 = 1103;

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn dr_client_main(_: u32, _: i32, _: *const *const c_char) {
        // DR owns the process state and returns an allocated module descriptor.
        unsafe {
            dr_register_exit_event(report);
            let module = dr_get_main_module();
            if module.is_null() {
                return;
            }
            let handle = module.read();
            let start = dr_get_proc_address(handle, c"gatekit_fixture_start".as_ptr()) as usize;
            let work = dr_get_proc_address(handle, c"gatekit_fixture_work".as_ptr()) as usize;
            let stop = dr_get_proc_address(handle, c"gatekit_fixture_stop".as_ptr()) as usize;
            dr_free_module_data(module);
            if start == 0
                || work == 0
                || stop == 0
                || start == work
                || start == stop
                || work == stop
            {
                return;
            }
            START.store(start, Relaxed);
            WORK.store(work, Relaxed);
            STOP.store(stop, Relaxed);
            READY.store(true, Relaxed);
            dr_register_bb_event(block);
        }
    }

    unsafe extern "C" fn block(
        context: Opaque,
        tag: Opaque,
        list: Opaque,
        for_trace: bool,
        _: bool,
    ) -> u32 {
        let address = tag as usize;
        let callback = if address == START.load(Relaxed) {
            start
        } else if address == WORK.load(Relaxed) {
            work
        } else if address == STOP.load(Relaxed) {
            stop
        } else {
            return 0;
        };
        if !for_trace {
            // These are live DR callback objects. All callee functions take no arguments.
            unsafe {
                let instruction = instrlist_first_app(list);
                if !instruction.is_null() {
                    dr_insert_clean_call(context, list, instruction, callback as Opaque, false, 0);
                }
            }
        }
        0 // DR_EMIT_DEFAULT
    }

    extern "C" fn start() {
        ACTIVE.store(true, Relaxed);
    }

    extern "C" fn work() {
        if ACTIVE.load(Relaxed) {
            HITS.fetch_add(1, Relaxed);
        } else {
            OUTSIDE.fetch_add(1, Relaxed);
        }
    }

    extern "C" fn stop() {
        ACTIVE.store(false, Relaxed);
    }

    extern "C" fn report() {
        // The printf format matches the promoted argument types.
        unsafe {
            dr_printf(
                c"gatekit_fixture ready=%d active=%d in_window=%llu out_of_window=%llu\n".as_ptr(),
                READY.load(Relaxed) as i32,
                ACTIVE.load(Relaxed) as i32,
                HITS.load(Relaxed) as u64,
                OUTSIDE.load(Relaxed) as u64,
            );
        }
    }
}
