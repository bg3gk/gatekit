use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read},
    mem::size_of,
    os::windows::{
        ffi::OsStringExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{FILETIME, WAIT_TIMEOUT},
    System::{Diagnostics::Debug::ReadProcessMemory, Memory::*, ProcessStatus::*, Threading::*},
};

const STOCK: &str = include_str!("../../session/fixtures/stock-bin-27290467.sha256");

pub fn stock_dll(name: &str) -> Option<(&'static str, &'static str)> {
    stock_dlls().find(|(_, stock)| stock.eq_ignore_ascii_case(name))
}

fn stock_dlls() -> impl Iterator<Item = (&'static str, &'static str)> {
    STOCK
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter(|(_, name)| name.ends_with(".dll"))
}

pub(crate) fn stock_dll_for_digest(digest: &str) -> Option<&'static str> {
    let mut matches = stock_dlls().filter(|(hash, _)| *hash == digest);
    let (_, name) = matches.next()?;
    matches.next().is_none().then_some(name)
}

pub(crate) enum ReadRequest {
    Identity,
    DosHeader,
    Section { rva: u32, len: u32 },
}

pub(crate) enum ReadResult {
    Identity,
    DosHeader([u8; 64]),
    Section { name: String, spans: Vec<Span> },
}

pub(crate) struct Span {
    pub start: u32,
    pub len: u32,
    pub bytes: Option<Vec<u8>>,
}

#[derive(PartialEq, Eq)]
struct ImageRangeIdentity {
    renderer: String,
    image: String,
    module: String,
    section: String,
    start: u32,
}

fn parse_range_report(text: &str) -> io::Result<(ImageRangeIdentity, Vec<Option<u8>>)> {
    let invalid = || unsupported("Malformed image range report");
    if text.lines().next() != Some("schema=gatekit-image-range-v1") {
        return Err(invalid());
    }
    let unique = |prefix: &str| {
        let mut rows = text.lines().filter_map(|line| line.strip_prefix(prefix));
        let value = rows.next().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
        if rows.next().is_some() {
            return Err(invalid());
        }
        Ok(value.to_owned())
    };
    let renderer = unique("renderer=")?;
    let image = unique("executable_sha256=")?;
    let module = if text.lines().any(|line| line.starts_with("module_sha256=")) {
        unique("module_sha256=")?
    } else {
        image.clone()
    };
    let section = unique("section=")?;
    if !matches!(renderer.as_str(), "dx11" | "vulkan")
        || [&image, &module]
            .into_iter()
            .any(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(invalid());
    }
    let mut start = None;
    let mut next = None;
    let mut data = Vec::new();
    for line in text.lines().filter(|line| line.starts_with("rva=")) {
        if line.contains(" u32le=") {
            continue;
        }
        let mut parts = line.split_ascii_whitespace();
        let offset = parts
            .next()
            .and_then(|v| v.strip_prefix("rva=0x"))
            .and_then(|v| u32::from_str_radix(v, 16).ok())
            .ok_or_else(invalid)?;
        let len = parts
            .next()
            .and_then(|v| v.strip_prefix("len="))
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| (1..=4096).contains(v))
            .ok_or_else(invalid)?;
        let payload = parts.next().ok_or_else(invalid)?;
        if parts.next().is_some()
            || data.len() + len > 4096
            || next.is_some_and(|end| end != offset)
        {
            return Err(invalid());
        }
        start.get_or_insert(offset);
        next = Some(offset.checked_add(len as u32).ok_or_else(invalid)?);
        if payload == "unreadable" {
            data.resize(data.len() + len, None);
        } else {
            let hex = payload
                .strip_prefix("hex=")
                .filter(|s| s.len() == len * 2 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(invalid)?;
            for i in 0..len {
                data.push(Some(
                    u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(io::Error::other)?,
                ));
            }
        }
    }
    Ok((
        ImageRangeIdentity {
            renderer,
            image,
            module,
            section,
            start: start.ok_or_else(invalid)?,
        },
        data,
    ))
}

/// Replay exact stock primary .text observations. The file is evidence, not a live process handle.
pub fn captured_primary_text(text: &str, card: &str) -> io::Result<Vec<u8>> {
    let (identity, bytes) = parse_range_report(text)?;
    let image = if identity.renderer == "dx11" {
        "bg3_dx11.exe"
    } else {
        "bg3.exe"
    };
    if identity.section != ".text"
        || identity.module != identity.image
        || card != format!("sampled-frame.{}.{:08x}", identity.image, identity.start)
        || !STOCK
            .lines()
            .any(|line| line.split_once(' ') == Some((identity.image.as_str(), image)))
    {
        return Err(unsupported(
            "Observed range and stock primary card disagree",
        ));
    }
    for field in ["pid=", "process_creation_filetime=", "captured_unix_ns="] {
        let mut rows = text.lines().filter_map(|line| line.strip_prefix(field));
        if !rows
            .next()
            .is_some_and(|value| value.parse::<u128>().is_ok_and(|n| n > 0))
            || rows.next().is_some()
        {
            return Err(unsupported("Capture identity is missing"));
        }
    }
    bytes
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| unsupported("Capture is incomplete"))
}

pub(crate) fn compare_ranges(before: &Path, after: &Path) -> io::Result<()> {
    fn load(path: &Path) -> io::Result<(ImageRangeIdentity, Vec<Option<u8>>)> {
        let mut text = String::new();
        if File::open(path)?.take(65_537).read_to_string(&mut text)? > 65_536 {
            return Err(unsupported("Image range report exceeds 64 KiB"));
        }
        parse_range_report(&text)
    }
    let (a, before) = load(before)?;
    let (b, after) = load(after)?;
    if a != b || before.len() != after.len() {
        return Err(unsupported(
            "Image range renderer, build, section or extent differs",
        ));
    }
    let mut changed = 0;
    let mut unknown = 0;
    for (index, (left, right)) in before.into_iter().zip(after).enumerate() {
        match (left, right) {
            (Some(left), Some(right)) if left != right => {
                changed += 1;
                println!("{:#x} {left:02x} -> {right:02x}", a.start + index as u32);
            }
            (None, _) | (_, None) => unknown += 1,
            _ => {}
        }
    }
    println!("{changed} changed bytes; {unknown} unavailable for comparison");
    Ok(())
}

fn section_name(data: &[u8], image: &Header, rva: u32, len: u32) -> io::Result<String> {
    let denied =
        || unsupported("Range must fit in one nonwritable PE section, with length 1..4096");
    let end = rva
        .checked_add(len)
        .filter(|end| *end <= image.image_size)
        .ok_or_else(denied)?;
    if len == 0 || len > 4096 {
        return Err(denied());
    }
    // The caller has already parsed and validated the PE and optional headers.
    let pe = u32::from_le_bytes(data[60..64].try_into().unwrap()) as usize;
    let word = |offset| u16::from_le_bytes(data[offset..offset + 2].try_into().unwrap()) as usize;
    let table = pe + 24 + word(pe + 20);
    let count = word(pe + 6);
    let table = data.get(table..table + count * 40).ok_or_else(denied)?;
    let mut candidates = table.as_chunks::<40>().0.iter().filter(|row| {
        let field = |offset| u32::from_le_bytes(row[offset..offset + 4].try_into().unwrap());
        let (start, length) = (field(12), field(8));
        start <= rva && start.checked_add(length).is_some_and(|limit| end <= limit)
    });
    let row = candidates.next().ok_or_else(denied)?;
    if candidates.next().is_some() || row[39] & 0x80 != 0 {
        return Err(denied());
    }
    let name = &row[..row[..8].iter().position(|byte| *byte == 0).unwrap_or(8)];
    Ok(String::from_utf8_lossy(name)
        .chars()
        .filter(|c| !c.is_control())
        .collect())
}

pub(crate) fn validate_text_range(file: File, rva: u32, len: u32) -> io::Result<()> {
    preferred_text_address(file, rva, len).map(|_| ())
}

pub(crate) fn preferred_text_address(file: File, rva: u32, len: u32) -> io::Result<u64> {
    let mut bytes = Vec::new();
    file.take(65536).read_to_end(&mut bytes)?;
    if section_name(&bytes, &header(&bytes)?, rva, len)? != ".text" {
        return Err(unsupported("Sample range must be within .text"));
    }
    let pe = u32::from_le_bytes(bytes[60..64].try_into().expect("validated DOS header")) as usize;
    let base = u64::from_le_bytes(
        bytes[pe + 48..pe + 56]
            .try_into()
            .expect("validated PE32+ header"),
    );
    base.checked_add(u64::from(rva))
        .ok_or_else(|| unsupported("Preferred image address overflow"))
}

pub(crate) fn compare(before: &Path, after: &Path) -> io::Result<()> {
    fn read(path: &Path) -> io::Result<(Vec<String>, [u8; 64])> {
        let mut text = String::new();
        if File::open(path)?.take(8193).read_to_string(&mut text)? > 8192
            || text.lines().next() != Some("schema=gatekit-image-snapshot-v1")
        {
            return Err(unsupported("Invalid image snapshot"));
        }
        let field = |name| -> io::Result<&str> {
            let mut values = text
                .lines()
                .filter_map(|line| line.split_once('='))
                .filter_map(|(key, value)| (key == name).then_some(value));
            let value = values
                .next()
                .ok_or_else(|| unsupported("Incomplete image snapshot"))?;
            if value.is_empty() || values.next().is_some() {
                return Err(unsupported("Invalid image snapshot field"));
            }
            Ok(value)
        };
        let identity = ["renderer", "executable_sha256", "image_range"]
            .into_iter()
            .map(|key| field(key).map(str::to_owned))
            .collect::<io::Result<Vec<_>>>()?;
        let hex = field("hex")?;
        if !matches!(identity[0].as_str(), "dx11" | "vulkan")
            || identity[1].len() != 64
            || !identity[1].bytes().all(|b| b.is_ascii_hexdigit())
            || identity[2] != "0..64"
            || hex.len() != 128
            || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(unsupported("Invalid image snapshot identity or byte range"));
        }
        let mut bytes = [0; 64];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(io::Error::other)?;
        }
        Ok((identity, bytes))
    }
    let (binding, before) = read(before)?;
    let (other, after) = read(after)?;
    if binding != other {
        return Err(unsupported("Snapshot renderer, build or range differs"));
    }
    println!("{} {} RVA {}", binding[0], binding[1], binding[2]);
    let mut changed = 0;
    for (i, (a, b)) in before.into_iter().zip(after).enumerate() {
        if a != b {
            changed += 1;
            println!("{i:#04x} {a:02x} -> {b:02x}");
        }
    }
    println!("{changed} changed bytes");
    Ok(())
}

fn unsupported(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message.into())
}

#[derive(Debug, PartialEq)]
struct Header {
    image_size: u32,
    entry: u32,
}

fn header(data: &[u8]) -> io::Result<Header> {
    let range = |offset: usize, len: usize| data.get(offset..offset.checked_add(len)?);
    let invalid = || unsupported("Unsupported or truncated AMD64 PE32+ header");
    let word = |offset| {
        range(offset, 2)
            .and_then(|v| v.try_into().ok())
            .map(u16::from_le_bytes)
            .ok_or_else(invalid)
    };
    let dword = |offset| {
        range(offset, 4)
            .and_then(|v| v.try_into().ok())
            .map(u32::from_le_bytes)
            .ok_or_else(invalid)
    };
    if range(0, 2) != Some(b"MZ") {
        return Err(invalid());
    }
    let pe = dword(60)? as usize;
    if pe < 64 || pe > data.len() || range(pe, 4) != Some(b"PE\0\0") || word(pe + 4)? != 0x8664 {
        return Err(invalid());
    }
    let size = word(pe + 20)? as usize;
    let opt = pe + 24;
    if size < 64 || range(opt, size).is_none() || word(opt)? != 0x20b {
        return Err(invalid());
    }
    let entry = dword(opt + 16)?;
    let image_size = dword(opt + 56)?;
    if entry == 0 || entry >= image_size {
        return Err(invalid());
    }
    Ok(Header { image_size, entry })
}

pub(crate) struct Observation {
    pub base: u64,
    pub created: u64,
    pub size: u32,
}

#[cfg(test)]
fn observe(pid: u32, expected: &Path) -> io::Result<Observation> {
    observe_image(pid, expected, ReadRequest::Identity).map(|(observation, _)| observation)
}

pub(crate) fn observe_image(
    pid: u32,
    expected: &Path,
    request: ReadRequest,
) -> io::Result<(Observation, ReadResult)> {
    observe_module(pid, expected, request, None)
}

pub(crate) fn observe_module(
    pid: u32,
    expected: &Path,
    request: ReadRequest,
    dll: Option<&str>,
) -> io::Result<(Observation, ReadResult)> {
    let mut bytes = Vec::new();
    File::open(expected)?.take(65536).read_to_end(&mut bytes)?;
    let disk = header(&bytes)?;
    // These are the documented minimum rights for GetModuleInformation plus
    // SYNCHRONIZE for the final liveness check. No handle escapes this function.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    let failed = || {
        unsupported(format!(
            "Loader metadata unavailable: {}",
            io::Error::last_os_error()
        ))
    };
    if raw.is_null() {
        return Err(failed());
    }
    // OpenProcess transferred a single non-inheritable owned reference.
    let _held = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut module = ptr::null_mut();
    let mut needed = 0;
    let one = size_of_val(&module) as u32;
    // Capacity is exactly one module. Validate that module against the previously
    // pinned expected image before asking for any header-derived metadata.
    if unsafe { K32EnumProcessModules(raw, &mut module, one, &mut needed) } == 0 {
        return Err(failed());
    }
    if module.is_null() || needed < one {
        return Err(unsupported("Primary module unavailable"));
    }
    let mut name = vec![0; 32768];
    if let Some(dll) = dll {
        let mut loaded = vec![ptr::null_mut(); 1024];
        let capacity = size_of_val(loaded.as_slice()) as u32;
        // Refuse a truncated module table rather than guessing uniqueness.
        if unsafe { K32EnumProcessModules(raw, loaded.as_mut_ptr(), capacity, &mut needed) } == 0 {
            return Err(failed());
        }
        if needed > capacity || needed % one != 0 {
            return Err(unsupported("Loader module list exceeds diagnostic limit"));
        }
        let mut matched = None;
        for &candidate in &loaded[..(needed / one) as usize] {
            let path = module_path(raw, candidate, &mut name)?;
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(dll))
                && matched.replace(candidate).is_some()
            {
                return Err(unsupported("Ambiguous loaded module"));
            }
        }
        module = matched.ok_or_else(|| unsupported("Pinned stock DLL is not loaded"))?;
    }
    // The returned count excludes NUL on success. Reject empty and truncated paths.
    let path = module_path(raw, module, &mut name)?;
    if path.canonicalize()? != expected.canonicalize()? {
        return Err(unsupported("Loader reports another image"));
    }
    let mut info = MODULEINFO::default();
    // PSAPI supplies its fixed-size header summary. Neither remote pointer is
    // dereferenced locally or returned. Comparing RVAs accounts for ASLR.
    if unsafe { K32GetModuleInformation(raw, module, &mut info, size_of::<MODULEINFO>() as u32) }
        == 0
    {
        return Err(failed());
    }
    if info.lpBaseOfDll != module
        || info.SizeOfImage != disk.image_size
        || (info.EntryPoint as usize).checked_sub(info.lpBaseOfDll as usize)
            != Some(disk.entry as usize)
    {
        return Err(unsupported("Loader header fields differ from pinned PE"));
    }
    if dll.is_some() {
        let mut loaded = [0; 64];
        let mut count = 0;
        // The queried module base belongs to the exact pinned DLL. The output buffer is local.
        if unsafe {
            ReadProcessMemory(
                raw,
                module,
                loaded.as_mut_ptr().cast(),
                loaded.len(),
                &mut count,
            )
        } == 0
            || count != loaded.len()
            || loaded != bytes[..64]
        {
            return Err(unsupported(
                "Loaded DLL header differs from the pinned disk image",
            ));
        }
    }
    let result = match request {
        ReadRequest::Identity => ReadResult::Identity,
        ReadRequest::DosHeader => {
            let mut buffer = [0u8; 64];
            let mut count = 0;
            // The verified primary module base is the DOS header. The local buffer
            // is exactly the requested size. No remote pointer is dereferenced locally.
            let ok = unsafe {
                ReadProcessMemory(
                    raw,
                    info.lpBaseOfDll,
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    &mut count,
                )
            };
            if ok == 0 || count != buffer.len() {
                return Err(unsupported(
                    "Primary image header unavailable or incomplete",
                ));
            }
            if buffer != bytes[..64] {
                return Err(unsupported(
                    "Loaded DOS header differs from the pinned disk image",
                ));
            }
            ReadResult::DosHeader(buffer)
        }
        ReadRequest::Section { rva, len } => {
            let name = section_name(&bytes, &disk, rva, len)?;
            let base = info.lpBaseOfDll as usize;
            let mut start = rva;
            let mut spans = Vec::new();
            while start < rva + len {
                let address = base
                    .checked_add(start as usize)
                    .ok_or_else(|| unsupported("Address overflow"))?;
                let mut region = MEMORY_BASIC_INFORMATION::default();
                // The query writes only to the initialized local region buffer.
                if unsafe { VirtualQueryEx(raw, address as _, &mut region, size_of_val(&region)) }
                    == 0
                {
                    spans.push(Span {
                        start,
                        len: rva + len - start,
                        bytes: None,
                    });
                    break;
                }
                let region_end = (region.BaseAddress as usize)
                    .checked_add(region.RegionSize)
                    .and_then(|end| end.checked_sub(address))
                    .filter(|length| *length > 0)
                    .ok_or_else(|| unsupported("Invalid image region boundary"))?;
                let len = region_end.min((rva + len - start) as usize);
                let mut data = None;
                if region.AllocationBase == info.lpBaseOfDll
                    && region.State == MEM_COMMIT
                    && region.Type == MEM_IMAGE
                    && region.Protect & PAGE_GUARD == 0
                    && matches!(region.Protect & 0xff, PAGE_READONLY | PAGE_EXECUTE_READ)
                {
                    let mut bytes = vec![0; len];
                    let mut count = 0;
                    // This span is confined to an admitted image region and bounded local buffer.
                    let ok = unsafe {
                        ReadProcessMemory(
                            raw,
                            address as _,
                            bytes.as_mut_ptr().cast(),
                            len,
                            &mut count,
                        )
                    };
                    if ok != 0 && count == len {
                        data = Some(bytes);
                    }
                }
                spans.push(Span {
                    start,
                    len: len as u32,
                    bytes: data,
                });
                start += len as u32;
            }
            ReadResult::Section { name, spans }
        }
    };
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // Each out parameter names a distinct valid FILETIME. Poll without blocking.
    if unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(failed());
    }
    if unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT {
        return Err(unsupported("Renderer exited during observation"));
    }
    Ok((
        Observation {
            base: info.lpBaseOfDll as usize as u64,
            created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
            size: info.SizeOfImage,
        },
        result,
    ))
}

fn module_path(
    raw: windows_sys::Win32::Foundation::HANDLE,
    module: windows_sys::Win32::Foundation::HMODULE,
    name: &mut [u16],
) -> io::Result<PathBuf> {
    // The returned count excludes NUL when the caller-provided buffer fits.
    let count =
        unsafe { K32GetModuleFileNameExW(raw, module, name.as_mut_ptr(), name.len() as u32) }
            as usize;
    if count == 0 || count >= name.len() {
        return Err(unsupported("Loader image path unavailable"));
    }
    Ok(PathBuf::from(OsString::from_wide(&name[..count])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_cards_require_the_matching_stock_renderer() -> io::Result<()> {
        for (renderer, file, other) in [
            ("dx11", "bg3_dx11.exe", "vulkan"),
            ("vulkan", "bg3.exe", "dx11"),
        ] {
            let (digest, _) = STOCK
                .lines()
                .filter_map(|row| row.split_once(' '))
                .find(|(_, name)| *name == file)
                .unwrap();
            let card = format!("sampled-frame.{digest}.00001000");
            let report = format!(
                "schema=gatekit-image-range-v1\nrenderer={renderer}\nexecutable_sha256={digest}\n\
                 section=.text\npid=1\nprocess_creation_filetime=1\ncaptured_unix_ns=1\n\
                 rva=0x1000 len=1 hex=42\n"
            );
            assert_eq!(captured_primary_text(&report, &card)?, [0x42]);
            assert!(captured_primary_text(&report.replace(renderer, other), &card).is_err());
            let unknown = "0".repeat(64);
            assert!(
                captured_primary_text(
                    &report.replace(digest, &unknown),
                    &card.replace(digest, &unknown)
                )
                .is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn observes_only_fixture_primary_image_and_rejects_another_image() -> io::Result<()> {
        let exe = std::env::current_exe()?;
        assert!(observe(std::process::id(), &exe)?.size > 0);
        let (_, ReadResult::DosHeader(bytes)) =
            observe_image(std::process::id(), &exe, ReadRequest::DosHeader)?
        else {
            panic!("Expected DOS header");
        };
        assert_eq!(&bytes[..2], b"MZ");
        let other = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
        assert_eq!(
            observe(std::process::id(), &other).err().unwrap().kind(),
            io::ErrorKind::Unsupported
        );
        let mut bytes = Vec::new();
        File::open(exe)?.take(65536).read_to_end(&mut bytes)?;
        let image = header(&bytes)?;
        let exe = std::env::current_exe()?;
        let (_, ReadResult::Section { spans, .. }) = observe_image(
            std::process::id(),
            &exe,
            ReadRequest::Section {
                rva: image.entry,
                len: 4,
            },
        )?
        else {
            panic!("Expected entry section");
        };
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].bytes.as_ref().unwrap().len(), 4);
        assert!(section_name(&bytes, &image, 0, 4).is_err());
        assert!(section_name(&bytes, &image, image.entry, 4097).is_err());
        assert!(header(&bytes[..63]).is_err());
        bytes[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(header(&bytes).is_err());
        Ok(())
    }

    #[test]
    fn reads_named_fixture_dll_and_rejects_unknown_stock_digest() -> io::Result<()> {
        let (digest, name) = stock_dll("osiris.DLL").unwrap();
        assert_eq!(stock_dll_for_digest(digest), Some(name));
        assert_eq!(stock_dll_for_digest(&"0".repeat(64)), None);
        let dll =
            PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/kernel32.dll");
        let mut bytes = Vec::new();
        File::open(&dll)?.take(65536).read_to_end(&mut bytes)?;
        let image = header(&bytes)?;
        let request = ReadRequest::Section {
            rva: image.entry,
            len: 4,
        };
        let (_, ReadResult::Section { spans, .. }) =
            observe_module(std::process::id(), &dll, request, Some("kernel32.dll"))?
        else {
            panic!("Expected named DLL section");
        };
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].bytes.as_deref().unwrap().len(), 4);
        Ok(())
    }
}
