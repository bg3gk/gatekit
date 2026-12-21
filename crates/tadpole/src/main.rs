mod cli;
mod ghidra;
use clap::Parser;
use gatekit_tadpole::protocol::Session;
use std::io::{self, BufRead, Read, Write};
type AppResult<T> = gatekit_tadpole::Result<T>;
fn main() {
    match entry() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1)
        }
    }
}
fn entry() -> AppResult<bool> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--ghidra-worker"] {
        ghidra::run()?;
        return Ok(true);
    }
    let mut session = Session::default();
    if args
        .first()
        .is_some_and(|s| s.trim_start().starts_with('{'))
    {
        return Ok(run(&mut session, &args.join(" "), false));
    }
    let cli = cli::Cli::parse();
    if cli.fixture || cli.fixture_warm {
        fixture(cli.fixture_warm);
        return Ok(true);
    }
    if cli.fixture_patch {
        return fixture_patch();
    }
    let write = cli.write || cli.command.as_ref().is_some_and(cli::Command::needs_write);
    if let Some(pid) = cli.pid {
        session.execute(serde_json::json!({"op":"attach","pid":pid,"write":write}))?;
    }
    if let Some(path) = cli.load {
        session.execute(serde_json::json!({"op":"load","path":path}))?;
    }
    if let Some(path) = cli.candlekeep {
        session.execute(serde_json::json!({"op":"candlekeep_open","path":path}))?;
    }
    let successful = match cli.command {
        None => read_session(&mut session, io::stdin().lock(), cli.pretty),
        Some(cli::Command::Run { path }) if path.as_os_str() == "-" => {
            read_session(&mut session, io::stdin().lock(), cli.pretty)
        }
        Some(cli::Command::Run { path }) => read_session(
            &mut session,
            io::BufReader::new(std::fs::File::open(path)?),
            cli.pretty,
        ),
        Some(command) => {
            if let cli::Command::InspectFile { view, .. } = &command
                && view != "json"
            {
                let result = session.execute(command.into_request()?)?;
                let text = result["text"]
                    .as_str()
                    .ok_or("Missing rendered inspection")?;
                io::stdout().lock().write_all(text.as_bytes())?;
                Ok(true)
            } else {
                let request = command.into_request()?;
                Ok(reply(&mut session, Ok(request), cli.pretty))
            }
        }
    }?;
    if let Some(path) = cli.save {
        session.execute(serde_json::json!({"op":"save","path":path}))?;
    }
    Ok(successful)
}
fn read_session(session: &mut Session, mut reader: impl BufRead, pretty: bool) -> AppResult<bool> {
    const MAX_LINE: u64 = 64 * 1024 * 1024;
    let mut successful = true;
    loop {
        let mut line = vec![];
        let count = reader
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if count == 0 {
            break;
        }
        if count as u64 > MAX_LINE {
            if line.last() != Some(&b'\n') {
                loop {
                    let pending = reader.fill_buf()?;
                    if pending.is_empty() {
                        break;
                    }
                    let end = pending.iter().position(|v| *v == b'\n');
                    let consumed = end.map_or(pending.len(), |i| i + 1);
                    reader.consume(consumed);
                    if end.is_some() {
                        break;
                    }
                }
            }
            successful = reply(
                session,
                Err(gatekit_tadpole::error("JSONL request line exceeds 64MiB")),
                pretty,
            ) && successful;
            continue;
        }
        match std::str::from_utf8(&line) {
            Ok(text) if !text.trim().is_empty() => {
                successful = run(session, text.trim_start_matches('\u{feff}'), pretty) && successful
            }
            Ok(_) => {}
            Err(e) => successful = reply(session, Err(e.into()), pretty) && successful,
        }
    }
    Ok(successful)
}

fn run(session: &mut Session, line: &str, pretty: bool) -> bool {
    reply(
        session,
        serde_json::from_str(line).map_err(Into::into),
        pretty,
    )
}
fn reply(session: &mut Session, request: AppResult<serde_json::Value>, pretty: bool) -> bool {
    let id = request
        .as_ref()
        .ok()
        .and_then(|v| v.get("id"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let reply = match request.and_then(|v| session.execute(v)) {
        Ok(result) => serde_json::json!({"id":id,"ok":true,"result":result}),
        Err(e) => serde_json::json!({"id":id,"ok":false,"error":e.to_string()}),
    };
    if pretty {
        println!("{}", serde_json::to_string_pretty(&reply).unwrap());
    } else {
        println!("{reply}");
    }
    let _ = io::stdout().flush();
    reply["ok"] == true
}
fn fixture(warm: bool) {
    let cell = Box::new(std::sync::atomic::AtomicU64::new(1));
    let address = (&*cell as *const std::sync::atomic::AtomicU64) as u64;
    let action = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let action_address = (&*action as *const std::sync::atomic::AtomicU64) as u64;
    let watch_cells = Box::new(std::array::from_fn::<_, 4, _>(|_| {
        std::sync::atomic::AtomicU64::new(0)
    }));
    let watch_addresses =
        std::array::from_fn::<_, 4, _>(|index| &watch_cells[index] as *const _ as u64);
    let action_tid = Box::new(std::sync::atomic::AtomicU32::new(0));
    let hello = serde_json::json!({"address":address,"pid":std::process::id(), "code":fixture_tick as *const () as u64,"action_address":action_address,"action_code":fixture_action as *const () as u64,"action_tid_address":&*action_tid as *const _ as u64,"block_code":fixture_block as *const () as u64,"block_done_address":&BLOCK_DONE as *const _ as u64,"short_code":fixture_short as *const () as u64,"load_code":fixture_load as *const () as u64,"watch_addresses":watch_addresses});
    if !warm {
        println!("{hello}");
        io::stdout().flush().unwrap();
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        ready_tx.send(()).ok();
        for command in io::stdin().lock().lines() {
            match command.as_deref() {
                Ok("worker-id") => {
                    println!("{tid}");
                    io::stdout().flush().unwrap();
                }
                Ok("action") => {
                    action_tid.store(tid, std::sync::atomic::Ordering::SeqCst);
                    fixture_action(&action);
                }
                Ok("read") => {
                    std::hint::black_box(fixture_load(&action));
                }
                Ok("multi-watch") => {
                    for cell in &*watch_cells {
                        fixture_action(cell);
                    }
                }
                Ok("block") => {
                    std::thread::spawn(fixture_block);
                }
                Ok("short") => {
                    std::thread::spawn(fixture_short);
                }
                Ok("quit") | Err(_) => std::process::exit(0),
                _ => {}
            }
        }
        std::process::exit(0);
    });
    if warm {
        ready_rx.recv().unwrap();
        println!("{hello}");
        io::stdout().flush().unwrap();
    }
    loop {
        fixture_tick(&cell);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
fn fixture_patch() -> AppResult<bool> {
    use windows_sys::Win32::System::Memory::*;
    fn executable(bytes: &[u8]) -> AppResult<*mut std::ffi::c_void> {
        unsafe {
            let allocation = VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            );
            if allocation.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), allocation.cast(), bytes.len());
            let mut previous = 0;
            if VirtualProtect(allocation, 4096, PAGE_EXECUTE_READ, &mut previous) == 0 {
                let error = io::Error::last_os_error();
                VirtualFree(allocation, 0, MEM_RELEASE);
                return Err(error.into());
            }
            Ok(allocation)
        }
    }

    let address = executable(&[0xb8, 41, 0, 0, 0, 0xc3])?; // mov eax, 41; ret
    let busy_address = executable(&[0xeb, 0xfe])?; // jmp to self
    let run: unsafe extern "C" fn() -> u32 = unsafe { std::mem::transmute(address) };
    let busy: unsafe extern "C" fn() = unsafe { std::mem::transmute(busy_address) };
    println!(
        "{}",
        serde_json::json!({"pid":std::process::id(),"code":address as u64,"busy":busy_address as u64})
    );
    io::stdout().flush()?;
    let mut looping = false;
    for line in io::stdin().lock().lines() {
        match line?.as_str() {
            "run" => {
                println!("{}", unsafe { run() });
                io::stdout().flush()?;
            }
            "busy" if !looping => {
                looping = true;
                let (started, ready) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    if started.send(()).is_ok() {
                        unsafe { busy() };
                    }
                });
                ready.recv()?;
                println!("ready");
                io::stdout().flush()?;
            }
            "quit" => break,
            _ => {}
        }
    }
    unsafe {
        VirtualFree(address, 0, MEM_RELEASE);
        if !looping {
            VirtualFree(busy_address, 0, MEM_RELEASE);
        }
    }
    Ok(true)
}

static BLOCK_DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[inline(never)]
fn fixture_block() {
    unsafe {
        windows_sys::Win32::System::Threading::Sleep(5000);
    }
    BLOCK_DONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[inline(never)]
fn fixture_tick(cell: &std::sync::atomic::AtomicU64) {
    cell.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[inline(never)]
fn fixture_action(cell: &std::sync::atomic::AtomicU64) {
    cell.fetch_add(7, std::sync::atomic::Ordering::SeqCst);
}

#[inline(never)]
fn fixture_short() {
    BLOCK_DONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[inline(never)]
fn fixture_load(cell: &std::sync::atomic::AtomicU64) -> u64 {
    cell.load(std::sync::atomic::Ordering::SeqCst)
}
