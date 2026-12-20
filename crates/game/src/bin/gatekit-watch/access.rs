//! Real-time Kernel-File observation. Retain only BG3 path classes and PIDs.
//! Open requests include failed attempts. Reads and writes are file object
//! events observed after an open, not evidence of a remote synchronization.
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    fs::File,
    io::{self, Write},
    path::PathBuf,
    ptr::null,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{Win32::System::Diagnostics::Etw::*, core::GUID};
#[path = "audit.rs"]
mod audit;

const PROVIDER: GUID = GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289);
const MAX_OBJECTS: usize = 65536;
const MAX_ROWS: usize = 8192;

fn category(path: &str) -> Option<&'static str> {
    let path = path.to_ascii_lowercase().replace('/', "\\");
    let save = path.ends_with(".lsv");
    if path.split('\\').any(|part| part == "1086940")
        || path.contains(r"\remote\_save_public")
        || path.contains(r"\remote\_profile_public")
    {
        return Some(if save { "mirror-save" } else { "mirror" });
    }
    if path.split('\\').any(|part| part == "userdata") {
        return Some("userdata");
    }
    if path.contains(r"\packages\gatekit.player.") {
        return Some(if save { "private-save" } else { "private" });
    }
    if path.contains(r"\larian studios\baldur's gate 3") || path.contains(r"\playerprofiles\") {
        if path.contains(r"\gameview\") {
            return Some("game-view");
        }
        if path.contains(r"\home\documents\") {
            return Some("home-documents");
        }
        if path.contains(r"\home\appdata\local\") {
            return Some("home-local");
        }
        if path.contains(r"\home\") {
            return Some("home-other");
        }
        if path.contains(r"\documents\") {
            return Some("external-documents");
        }
        if path.contains(r"\appdata\local\") {
            return Some("external-local");
        }
        if path.contains(r"\users\") {
            return Some("external-user");
        }
        return Some(if save { "other-save" } else { "other-profile" });
    }
    None
}

#[derive(Default)]
struct Stats {
    audit: Option<audit::Audit>,
    opens: u64,
    invalid: u64,
    objects: HashMap<u64, &'static str>,
    pending: HashMap<u64, (u32, &'static str)>,
    rows: BTreeMap<(u32, &'static str, &'static str), (u64, i64, i64)>,
}

impl Stats {
    fn record(&mut self, header: &EVENT_HEADER, data: &[u8]) -> Option<()> {
        let event = header.EventDescriptor;
        let width = if u32::from(header.Flags) & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 {
            4
        } else {
            8
        };
        let pointer = |offset: usize| -> Option<u64> {
            let mut bytes = [0; 8];
            bytes[..width].copy_from_slice(data.get(offset..offset + width)?);
            Some(u64::from_le_bytes(bytes))
        };
        // OperationEnd can be emitted in a different thread's context.
        if event.Id == 24 {
            if let Some((pid, class)) = self.pending.remove(&pointer(0)?) {
                let status =
                    u32::from_le_bytes(data.get(2 * width..2 * width + 4)?.try_into().ok()?);
                let result = match status {
                    0 => "success",
                    0xc0000022 => "denied",
                    0xc0000034 | 0xc000003a => "missing",
                    _ => "other-result",
                };
                self.count(pid, class, result, header.TimeStamp)?;
            }
            return Some(());
        }
        let op = match event.Id {
            12 | 30 => "open",
            14 => "close",
            15 => "read",
            16 => "write",
            20 => "enumerate",
            22 => "query",
            _ => return Some(()),
        };
        // Microsoft-Windows-Kernel-File manifest. V0 includes a pointer-sized
        // thread ID before FileObject. V1 moves a DWORD thread ID after it.
        let object_offset = match event.Version {
            0 => 2 * width,
            1 => width,
            _ => return None,
        } + if matches!(event.Id, 15 | 16) { 8 } else { 0 };
        let object = pointer(object_offset)?;
        let class = match event.Id {
            12 | 30 => {
                self.opens += 1;
                self.objects.remove(&object);
                let irp = pointer(0)?;
                self.pending.remove(&irp);
                let offset = object_offset + width + if event.Version == 0 { 12 } else { 16 };
                let name = data.get(offset..)?;
                if !name.len().is_multiple_of(2) || !name.ends_with(&[0, 0]) {
                    return None;
                }
                let units: Vec<_> = name
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes(*pair))
                    .take_while(|&c| c != 0)
                    .collect();
                let Some(class) = category(&String::from_utf16_lossy(&units)) else {
                    return Some(());
                };
                if irp != 0 {
                    if self.pending.len() >= MAX_OBJECTS {
                        return None;
                    }
                    self.pending.insert(irp, (header.ProcessId, class));
                }
                if object != 0 {
                    if self.objects.len() >= MAX_OBJECTS {
                        return None;
                    }
                    self.objects.insert(object, class);
                }
                class
            }
            14 => {
                self.objects.remove(&object);
                return Some(());
            }
            _ => match self.objects.get(&object) {
                Some(&class) => class,
                None => return Some(()),
            },
        };
        self.count(header.ProcessId, class, op, header.TimeStamp)
    }

    fn count(&mut self, pid: u32, class: &'static str, op: &'static str, time: i64) -> Option<()> {
        let key = (pid, class, op);
        if self.rows.len() >= MAX_ROWS && !self.rows.contains_key(&key) {
            return None;
        }
        let row = self.rows.entry(key).or_insert((0, time, time));
        row.0 += 1;
        row.1 = row.1.min(time);
        row.2 = row.2.max(time);
        Some(())
    }
}

fn same(a: GUID, b: GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

unsafe extern "system" fn observe(event: *mut EVENT_RECORD) {
    // One ProcessTrace consumer owns these callbacks. Its context and the
    // event payload remain live until the callback returns.
    let event = unsafe { &*event };
    let id = event.EventHeader.ProviderId;
    if !same(id, PROVIDER)
        && !same(id, audit::REGISTRY)
        && !same(id, audit::PROCESS)
        && !same(id, audit::KERNEL_REGISTRY)
    {
        return;
    }
    let stats = unsafe { &mut *event.UserContext.cast::<Stats>() };
    if event.UserData.is_null() {
        stats.invalid += 1;
        return;
    }
    let data = unsafe {
        std::slice::from_raw_parts(event.UserData.cast::<u8>(), event.UserDataLength.into())
    };
    let result = match &mut stats.audit {
        Some(audit) => audit.record(event, data),
        None => stats.record(&event.EventHeader, data),
    };
    if result.is_none() {
        stats.invalid += 1;
    }
}

#[repr(C)]
struct Properties {
    data: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}
fn check(status: u32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn trace(
    log: &mut File,
    stop: impl Fn() -> io::Result<bool>,
    seconds: u64,
    audit: Option<audit::Audit>,
) -> io::Result<()> {
    let mut name: Vec<_> = format!("GateKit-BG3-Access-{}\0", std::process::id())
        .encode_utf16()
        .collect();
    let mut properties = Properties {
        data: Default::default(),
        name: [0; 128],
    };
    let p = &mut properties.data;
    p.Wnode.BufferSize = size_of::<Properties>() as u32;
    p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    p.Wnode.ClientContext = 1;
    p.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    p.BufferSize = 128;
    p.MinimumBuffers = 64;
    p.MaximumBuffers = 256;
    p.FlushTimer = 1;
    let mut session = CONTROLTRACE_HANDLE::default();
    let detailed = audit.is_some();
    if detailed {
        // A unique system logger supplies the key-control-block rundown
        // for registry handles opened before the selected application.
        p.Wnode.Guid = windows_sys::core::GUID::from_u128(0xf30aafb0_fea3_4ab5_91f0_5aee15a465e1);
        p.LogFileMode |= EVENT_TRACE_SYSTEM_LOGGER_MODE;
        p.EnableFlags = EVENT_TRACE_FLAG_REGISTRY;
    }
    let mut stats = Box::new(Stats {
        audit,
        ..Default::default()
    });
    let mut input = EVENT_TRACE_LOGFILEW {
        LoggerName: name.as_mut_ptr(),
        Context: (&raw mut *stats).cast(),
        ..Default::default()
    };
    input.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    input.Anonymous2.EventRecordCallback = Some(observe);
    // Start a new session only. Never attach to or stop another recorder.
    check(unsafe { StartTraceW(&mut session, name.as_ptr(), &mut properties.data) })?;
    let consumer = unsafe { OpenTraceW(&mut input) };
    let mut result = if consumer.Value == u64::MAX {
        Err(io::Error::last_os_error())
    } else {
        let enable = |provider: &GUID, keywords| {
            check(unsafe {
                EnableTraceEx2(
                    session,
                    provider,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                    5,
                    keywords,
                    0,
                    5000,
                    null(),
                )
            })
        };
        if detailed {
            enable(&audit::PROCESS, 0x50)
                .and_then(|_| enable(&audit::REGISTRY, 0xffff))
                .and_then(|_| enable(&PROVIDER, 0x1ff0))
        } else {
            enable(&PROVIDER, 0x13e0)
        }
    };
    thread::scope(|scope| {
        let reader = result.is_ok().then(|| {
            scope.spawn(move || {
                // The session controller never touches Stats until this thread
                // has consumed the final buffers and exited.
                check(unsafe { ProcessTrace(&consumer, 1, null(), null()) })
            })
        });
        if let Some(reader) = &reader {
            result = (|| {
                writeln!(log, "ready pid={} seconds={seconds}", std::process::id())?;
                log.flush()?;
                let end = Instant::now() + Duration::from_secs(seconds);
                while !reader.is_finished() && Instant::now() < end && !stop()? {
                    thread::sleep(Duration::from_millis(250));
                }
                Ok(())
            })();
        }
        let stopped = check(unsafe {
            ControlTraceW(
                session,
                null(),
                &mut properties.data,
                EVENT_TRACE_CONTROL_STOP,
            )
        });
        if stopped.is_err() && consumer.Value != u64::MAX {
            unsafe { CloseTrace(consumer) };
        }
        if let Some(reader) = reader {
            result = result.and(
                reader
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("Trace reader failed"))),
            );
        }
        if stopped.is_ok() && consumer.Value != u64::MAX {
            result = result.and(check(unsafe { CloseTrace(consumer) }));
        }
        result.and(stopped)
    })?;
    if let Some(audit) = stats.audit.as_mut() {
        let p = &properties.data;
        writeln!(
            log,
            "invalid={} events_lost={} buffers_lost={}",
            stats.invalid, p.EventsLost, p.RealTimeBuffersLost
        )?;
        audit.finish(log)?;
        if stats.invalid > 0 || p.EventsLost > 0 || p.RealTimeBuffersLost > 0 {
            return Err(io::Error::other("Lost application events"));
        }
        return Ok(());
    }
    writeln!(
        log,
        "pid\tcategory\toperation\tcount\tfirst_filetime\tlast_filetime"
    )?;
    for ((pid, class, op), (count, first, last)) in &stats.rows {
        writeln!(log, "{pid}\t{class}\t{op}\t{count}\t{first}\t{last}")?;
    }
    let p = &properties.data;
    writeln!(
        log,
        "opens={} invalid={} events_lost={} buffers_lost={}",
        stats.opens, stats.invalid, p.EventsLost, p.RealTimeBuffersLost
    )?;
    if stats.opens == 0 || stats.invalid != 0 || p.EventsLost != 0 || p.RealTimeBuffersLost != 0 {
        return Err(io::Error::other("Incomplete file trace"));
    }
    Ok(())
}

pub(super) fn run(args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let args: Vec<_> = args.collect();
    let (output, seconds, audit) = match args.as_slice() {
        [output, seconds] => (output, seconds, None),
        [output, seconds, exe] => (
            output,
            seconds,
            Some(audit::Audit::new(
                exe.to_str()
                    .ok_or_else(|| io::Error::other("Invalid image name"))?
                    .into(),
            )?),
        ),
        _ => {
            return Err(io::Error::other(
                "Expected access NEW_REPORT SECONDS [IMAGE.exe]",
            ));
        }
    };
    let seconds = seconds
        .to_str()
        .and_then(|n| n.parse().ok())
        .filter(|n| (1..=600).contains(n))
        .ok_or_else(|| io::Error::other("Expected 1 to 600 seconds"))?;
    let path = PathBuf::from(output);
    let stop = path.with_extension("stop");
    if stop == path || stop.try_exists()? {
        return Err(io::Error::other("Choose a fresh trace path"));
    }
    let mut file = File::create_new(path)?;
    if let Err(e) = trace(&mut file, || stop.try_exists(), seconds, audit) {
        writeln!(file, "error {e}")?;
        return Err(e);
    }
    writeln!(file, "complete")
}

#[path = "session.rs"]
mod session;
pub(super) use session::session;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_app_data_from_private_and_ordinary_paths() {
        assert_eq!(
            category(r"\Steam\USERDATA\42\1086940\remote\a.LSV"),
            Some("mirror-save")
        );
        assert_eq!(category(r"\Steam\userdata\42\1086940"), Some("mirror"));
        assert_eq!(
            category(r"\Steam\userdata\42\11086940\a.lsv"),
            Some("userdata")
        );
        assert_eq!(category(r"\test\10869401\slot.lsv"), None);
        assert_eq!(
            category(r"\Packages\GateKit.Player.a\PlayerProfiles\save.lsv"),
            Some("private-save")
        );
        assert_eq!(
            category(r"\A\Home\Documents\Larian Studios\Baldur's Gate 3"),
            Some("home-documents")
        );
        assert_eq!(
            category(r"\Users\test\AppData\Local\Larian Studios\Baldur's Gate 3"),
            Some("external-local")
        );
    }

    #[test]
    fn matches_completion_to_issuer_and_retires_closed_objects() {
        let mut stats = Stats::default();
        let mut header = EVENT_HEADER {
            ProcessId: 42,
            Flags: EVENT_HEADER_FLAG_64_BIT_HEADER as u16,
            ..Default::default()
        };
        header.EventDescriptor.Version = 1;
        header.EventDescriptor.Id = 12;
        let mut open = vec![0; 32];
        open[0] = 5;
        open[8] = 8;
        open.extend(
            "X:\\1086940\\remote\\slot.lsv\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        assert_eq!(stats.record(&header, &open[..open.len() - 1]), None);
        stats.record(&header, &open).unwrap();
        let mut completion = [0; 20];
        completion[0] = 5;
        header.EventDescriptor.Id = 24;
        header.ProcessId = 4;
        stats.record(&header, &completion).unwrap();
        assert_eq!(stats.rows[&(42, "mirror-save", "success")].0, 1);
        let mut io = [0; 48];
        io[16] = 8;
        header.ProcessId = 42;
        for id in [15, 16] {
            header.EventDescriptor.Id = id;
            stats.record(&header, &io).unwrap();
        }
        header.EventDescriptor.Id = 14;
        stats.record(&header, &open[..32]).unwrap();
        header.EventDescriptor.Id = 15;
        stats.record(&header, &io).unwrap();
        for op in ["open", "read", "write"] {
            assert_eq!(stats.rows[&(42, "mirror-save", op)].0, 1);
        }
        header.EventDescriptor.Id = 30;
        stats.record(&header, &open).unwrap();
        header.EventDescriptor.Id = 24;
        header.ProcessId = 4;
        completion[16..].copy_from_slice(&0xc0000034u32.to_le_bytes());
        stats.record(&header, &completion).unwrap();
        assert_eq!(stats.rows[&(42, "mirror-save", "missing")].0, 1);
    }
}
