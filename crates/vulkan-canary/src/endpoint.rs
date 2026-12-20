use crate::cell::{Cell, CellRequest};
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};

use crate::process_image as present_stack;
#[path = "image_read.rs"]
mod image_read;
#[path = "present_trace.rs"]
mod present_trace;

const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(250);
const PRESENT_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_RECEIPTS: usize = 4096;
const MAX_REQUEST: usize = 192;
static ARMED: AtomicU32 = AtomicU32::new(0);
static OBSERVED: Mutex<Option<(u32, present_stack::Stack)>> = Mutex::new(None);
static IMAGE: OnceLock<present_stack::Image> = OnceLock::new();

pub(super) fn presented() {
    if ARMED.load(Ordering::Acquire) == 0 {
        return;
    }
    let armed = ARMED.swap(0, Ordering::AcqRel);
    if armed != 0
        && let Some(image) = IMAGE.get()
    {
        let stack = image.capture();
        if let Ok(mut observed) = OBSERVED.lock()
            && observed.as_ref().is_none_or(|(latest, _)| *latest < armed)
        {
            *observed = Some((armed, stack));
        }
    }
}

pub(super) fn trace_present_result(result: i32) {
    present_trace::record(result);
}

pub(super) fn start() {
    static START: OnceLock<()> = OnceLock::new();
    let Some(nonce) = std::env::var("GATEKIT_VULKAN_CANARY")
        .ok()
        .filter(|value| valid_hex(value, 64))
    else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(profile) = private_profile(&exe) else {
        return;
    };
    START.get_or_init(|| {
        let mut module = std::ptr::null_mut();
        // FROM_ADDRESS interprets the address as code in this DLL. PIN keeps
        // the worker's code valid even if the Vulkan loader unloads its reference.
        let pinned = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                start as *const () as *const u16,
                &mut module,
            )
        } != 0;
        if !pinned {
            eprintln!(
                "GateKit Vulkan canary could not pin its module: {}",
                io::Error::last_os_error()
            );
            return;
        }
        let sessions = profile.join("Sessions");
        if let Err(error) = thread::Builder::new()
            .name("GateKit Vulkan canary".into())
            .spawn(move || {
                if let Err(error) = serve(sessions, &nonce) {
                    eprintln!("GateKit Vulkan canary endpoint: {error}");
                }
            })
        {
            eprintln!("GateKit Vulkan canary worker: {error}");
        }
    });
}

fn private_profile(exe: &Path) -> Option<&Path> {
    let bin = exe.parent()?;
    let game = bin.parent()?;
    let profile = game.parent()?;
    if exe.file_name()?.to_str()? != "bg3.exe"
        || bin.file_name()?.to_str()? != "bin"
        || game.file_name()?.to_str()? != "Game"
        || !profile.join("workspace.id").is_file()
    {
        return None;
    }
    Some(profile)
}

fn valid_hex(value: &str, max: usize) -> bool {
    (16..=max).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn serve(sessions: PathBuf, nonce: &str) -> io::Result<()> {
    let image = present_stack::Image::current()?;
    let _ = IMAGE.set(image);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let pid = std::process::id();
    let output = sessions.join(format!("vulkan-canary-{pid}-{nonce}.txt"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    writeln!(
        file,
        "schema=gatekit-vulkan-canary-v3\npid={pid}\nnonce={nonce}\nphase=vkCreateInstance.success\nport={port}\nprocess_creation_filetime={}\nready=true",
        image.creation
    )?;
    drop(file);

    let until = Instant::now() + LIFETIME;
    let mut replies = HashMap::new();
    let mut image_reader = image_read::Reader::default();
    let mut cell = Cell::default();
    while Instant::now() < until {
        present_trace::expire();
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = reply(
                    stream,
                    nonce,
                    until,
                    &mut replies,
                    &mut image_reader,
                    &mut cell,
                    image.creation,
                );
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10))
            }
            Err(error) => return Err(error),
        }
    }
    present_trace::expire();
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Command {
    Status,
    Present,
    TracePresent,
    TracePresentBegin { duration_ms: u64 },
    TracePresentEnd { ticket: u128 },
    ReadImage { rva: u32, length: u32 },
    Cell(CellRequest),
}

fn reply(
    mut stream: TcpStream,
    nonce: &str,
    until: Instant,
    replies: &mut HashMap<String, (Command, String)>,
    image_reader: &mut image_read::Reader,
    cell: &mut Cell,
    creation: u64,
) -> io::Result<()> {
    let pid = std::process::id();
    let deadline = until.min(Instant::now() + REQUEST_TIMEOUT);
    let mut line = Vec::with_capacity(MAX_REQUEST);
    let mut chunk = [0u8; MAX_REQUEST];
    loop {
        stream.set_read_timeout(Some(remaining(deadline)?))?;
        let count = stream.read(&mut chunk)?;
        if count == 0 || line.len() + count > MAX_REQUEST {
            return Ok(());
        }
        line.extend_from_slice(&chunk[..count]);
        if line.contains(&b'\n') {
            break;
        }
    }
    let Some((command, request)) = std::str::from_utf8(&line)
        .ok()
        .and_then(|line| parse_request(line, nonce))
    else {
        return Ok(());
    };
    let generation = replies.len() + 1;
    if generation > MAX_RECEIPTS && !replies.contains_key(request) {
        stream.set_write_timeout(Some(remaining(
            until.min(Instant::now() + REQUEST_TIMEOUT),
        )?))?;
        return write!(
            stream,
            "schema=gatekit-status-v1\nrequest={request}\npid={pid}\naccepted=false\nreason=receipt-capacity\n"
        );
    }
    let entry = replies.entry(request.to_owned()).or_insert_with(|| {
        let reply = match command {
            Command::Status => "executed=status\nobserved=in-process-worker\n".into(),
            Command::Present => observe_present(generation as u32, until),
            Command::TracePresent => present_trace::run(until),
            Command::TracePresentBegin { duration_ms } => {
                present_trace::begin(request, duration_ms, until, creation)
            }
            Command::TracePresentEnd { ticket } => {
                present_trace::end(&format!("{ticket:032x}"), creation)
            }
            Command::Cell(request) => cell.execute(request, creation),
            Command::ReadImage { rva, length } => match IMAGE.get() {
                Some(image) => image_reader.report(*image, rva, length),
                None => "executed=unknown\nobserved=primary-image-unavailable\n".into(),
            },
        };
        (
            command,
            format!(
                "schema=gatekit-status-v1\nrequest={request}\npid={pid}\naccepted=true\n{reply}"
            ),
        )
    });
    if entry.0 != command {
        return Ok(());
    }
    stream.set_write_timeout(Some(remaining(
        until.min(Instant::now() + REQUEST_TIMEOUT),
    )?))?;
    stream.write_all(entry.1.as_bytes())
}

fn observe_present(generation: u32, until: Instant) -> String {
    let deadline = until.min(Instant::now() + PRESENT_TIMEOUT);
    ARMED.store(generation, Ordering::Release);
    while Instant::now() < deadline {
        if let Ok(mut observed) = OBSERVED.lock()
            && observed
                .as_ref()
                .is_some_and(|(current, _)| *current == generation)
            && let Some((_, stack)) = observed.take()
        {
            return stack.report();
        }
        thread::sleep(Duration::from_millis(2));
    }
    let _ = ARMED.compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire);
    "executed=unknown\nobserved=timeout\n".into()
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::ErrorKind::TimedOut.into());
    }
    Ok(left)
}

fn parse_request<'a>(line: &'a str, expected_nonce: &str) -> Option<(Command, &'a str)> {
    let mut words = line.strip_suffix('\n')?.split(' ');
    let (command, nonce, request) = (words.next()?, words.next()?, words.next()?);
    if nonce != expected_nonce || !valid_hex(request, 32) {
        return None;
    }
    if command == "CELL" {
        return Some((Command::Cell(CellRequest::parse(words)?), request));
    }
    let command = match command {
        "STATUS" => Command::Status,
        "PRESENT" => Command::Present,
        "TRACE_PRESENT" => Command::TracePresent,
        "TRACE_PRESENT_BEGIN" if exact_ticket(request) => {
            let duration_ms = words.next()?.parse().ok()?;
            if !(1..=present_trace::MAX_WINDOW_MS).contains(&duration_ms) {
                return None;
            }
            Command::TracePresentBegin { duration_ms }
        }
        "TRACE_PRESENT_END" if exact_ticket(request) => {
            let ticket = words.next().filter(|ticket| exact_ticket(ticket))?;
            Command::TracePresentEnd {
                ticket: u128::from_str_radix(ticket, 16).ok()?,
            }
        }
        "READ_IMAGE" => {
            let rva = words.next()?;
            if !(1..=8).contains(&rva.len()) || !rva.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let rva = u32::from_str_radix(rva, 16).ok()?;
            let length = words.next()?.parse().ok()?;
            if !(1..=image_read::MAX_LENGTH).contains(&length) || rva.checked_add(length).is_none()
            {
                return None;
            }
            Command::ReadImage { rva, length }
        }
        _ => return None,
    };
    words.next().is_none().then_some((command, request))
}

fn exact_ticket(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_only_status_with_the_session_nonce_and_bounded_challenge() {
        let nonce = "11aabbccddeeff11";
        let id = "2233445566778899";
        assert_eq!(
            parse_request(&format!("STATUS {nonce} {id}\n"), nonce),
            Some((Command::Status, id))
        );
        assert_eq!(
            parse_request(&format!("PRESENT {nonce} {id}\n"), nonce),
            Some((Command::Present, id))
        );
        assert_eq!(
            parse_request(&format!("TRACE_PRESENT {nonce} {id}\n"), nonce),
            Some((Command::TracePresent, id))
        );
        assert_eq!(
            parse_request(&format!("CELL {nonce} {id} acquire 1 2 3\n"), nonce),
            Some((
                Command::Cell(CellRequest::Acquire {
                    expected: 1,
                    generation: 2,
                    value: 3
                }),
                id
            ))
        );
        assert_eq!(
            parse_request(&format!("CELL {nonce} {id} replace 1 2 3 extra\n"), nonce),
            None
        );
        assert_eq!(
            parse_request(&format!("READ_IMAGE {nonce} {id} 10fe 256\n"), nonce),
            Some((
                Command::ReadImage {
                    rva: 0x10fe,
                    length: 256
                },
                id
            ))
        );
        for selection in ["10fe 513", "ffffffff 1", "10fe 2 trailing"] {
            assert_eq!(
                parse_request(&format!("READ_IMAGE {nonce} {id} {selection}\n"), nonce),
                None
            );
        }
        assert_eq!(parse_request(&format!("STATUS {nonce} {id}\n"), id), None);
        assert_eq!(
            parse_request(&format!("INVOKE {nonce} {id}\n"), nonce),
            None
        );
        assert_eq!(
            parse_request(&format!("STATUS {nonce} {id}\n\n"), nonce),
            None
        );
    }

    #[test]
    fn present_windows_require_session_nonce_and_canonical_ticket() {
        let nonce = "11aabbccddeeff11";
        let request = "0123456789abcdef0123456789abcdef";
        let begin = format!("TRACE_PRESENT_BEGIN {nonce} {request} 10000\n");
        assert_eq!(
            parse_request(&begin, nonce),
            Some((Command::TracePresentBegin { duration_ms: 10000 }, request))
        );
        assert_eq!(parse_request(&begin, request), None);
        let end = format!("TRACE_PRESENT_END {nonce} {request} {request}\n");
        assert_eq!(
            parse_request(&end, nonce),
            Some((
                Command::TracePresentEnd {
                    ticket: 0x0123456789abcdef0123456789abcdef
                },
                request
            ))
        );
        for duration in ["0", "10001", "10000 trailing"] {
            assert_eq!(
                parse_request(
                    &format!("TRACE_PRESENT_BEGIN {nonce} {request} {duration}\n"),
                    nonce
                ),
                None
            );
        }
        assert_eq!(
            parse_request(
                &format!("TRACE_PRESENT_END {nonce} {request} 0123\n"),
                nonce
            ),
            None
        );
        assert_eq!(
            parse_request(
                &format!(
                    "TRACE_PRESENT_END {nonce} {request} {}\n",
                    request.to_uppercase()
                ),
                nonce
            ),
            None
        );
    }
}
