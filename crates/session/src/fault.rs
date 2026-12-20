//! A faulting renderer records one exception. Dump collection and symbol
//! resolution run in the launch worker while the faulting thread is parked.
use crate::fail;
use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::*,
    System::{Diagnostics::Debug::*, Threading::*},
};

const MAGIC: u64 = u64::from_le_bytes(*b"GKFAULT2");
pub const LENGTH: usize = size_of::<[u64; 8]>();

/// A fixed little-endian notice for one pinned Windows x64 process.
/// The pointer and event values are valid only in that process.
#[derive(Debug, PartialEq, Eq)]
pub struct Record {
    pub pid: u32,
    pub tid: u32,
    pub info: u64,
    pub event: u64,
    pub code: u32,
    pub pc: u64,
    pub filter_qpc: u64,
}

impl Record {
    pub fn encode(&self) -> [u8; LENGTH] {
        let words = [
            MAGIC,
            u64::from(self.pid),
            u64::from(self.tid),
            self.info,
            self.event,
            u64::from(self.code),
            self.pc,
            self.filter_qpc,
        ];
        let mut bytes = [0; LENGTH];
        for (slot, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
            *slot = word.to_le_bytes();
        }
        bytes
    }

    /// Match the record owner during recovery without interpreting remote addresses.
    pub fn belongs_to(bytes: &[u8], pid: u32) -> bool {
        pid != 0
            && bytes.len() == LENGTH
            && bytes[..8] == MAGIC.to_le_bytes()
            && bytes[8..16] == u64::from(pid).to_le_bytes()
    }

    pub fn decode(bytes: &[u8], pid: u32) -> io::Result<Self> {
        if bytes.len() != LENGTH {
            return Err(fail("Incomplete crash notice"));
        }
        if !Self::belongs_to(bytes, pid) {
            return Err(fail("The crash notice does not belong to this game"));
        }
        let fields = bytes.as_chunks::<8>().0;
        let word = |index: usize| u64::from_le_bytes(fields[index]);
        let tid = u32::try_from(word(2)).map_err(|_| fail("Invalid crash thread"))?;
        let info = word(3);
        if tid == 0 || info == 0 {
            return Err(fail("The crash notice does not belong to this game"));
        }
        Ok(Self {
            pid,
            tid,
            info,
            event: word(4),
            code: u32::try_from(word(5)).map_err(|_| fail("Invalid exception code"))?,
            pc: word(6),
            filter_qpc: word(7),
        })
    }
}

struct Handler {
    file: Vec<u16>,
    done: OwnedHandle,
    previous: LPTOP_LEVEL_EXCEPTION_FILTER,
}
static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Install after SDL has read the verified renderer plan. Keep the game's
/// previous filter in the chain and do not attach a debugger.
pub fn enable_runtime_dump(state: &Path, session: &str) -> io::Result<()> {
    if session.len() != 32 || !session.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(fail("Invalid crash monitor session"));
    }
    let file: Vec<_> = state
        .join(format!("{session}.fault"))
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let done = unsafe { CreateEventW(null(), 1, 0, null()) };
    if done.is_null() {
        return Err(io::Error::last_os_error());
    }
    let done = unsafe { OwnedHandle::from_raw_handle(done) };
    let installed = HANDLER.get_or_init(|| Handler {
        file: file.clone(),
        done,
        previous: unsafe { SetUnhandledExceptionFilter(Some(exception)) },
    });
    if installed.file != file {
        return Err(fail("Crash monitor belongs to a different session"));
    }
    Ok(())
}

unsafe extern "system" fn exception(info: *const EXCEPTION_POINTERS) -> i32 {
    let stamp = crate::capture::counter_stamp().unwrap_or_default().max(0) as u64;
    let Some(handler) = HANDLER.get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    // The pointers remain valid on this thread until the filter returns.
    // No allocation, locks, symbol loading or heap formatting here.
    unsafe {
        if !info.is_null() && !(*info).ExceptionRecord.is_null() {
            let handle = CreateFileW(
                handler.file.as_ptr(),
                GENERIC_WRITE,
                0,
                null(),
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            );
            if handle != INVALID_HANDLE_VALUE {
                let record = &*(*info).ExceptionRecord;
                let bytes = Record {
                    pid: GetCurrentProcessId(),
                    tid: GetCurrentThreadId(),
                    info: info as u64,
                    event: handler.done.as_raw_handle() as u64,
                    code: record.ExceptionCode as u32,
                    pc: record.ExceptionAddress as u64,
                    filter_qpc: stamp,
                }
                .encode();
                let mut written = 0;
                WriteFile(
                    handle,
                    bytes.as_ptr(),
                    LENGTH as u32,
                    &mut written,
                    null_mut(),
                );
                CloseHandle(handle);
                if written == LENGTH as u32 {
                    WaitForSingleObject(handler.done.as_raw_handle(), 5000);
                }
            }
        }
        if let Some(previous) = handler.previous {
            return previous(info);
        }
    }
    EXCEPTION_CONTINUE_SEARCH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_notice_preserves_addresses_codes_and_counter_precision() -> io::Result<()> {
        let record = Record {
            pid: 0x89ab_cdef,
            tid: u32::MAX,
            info: 0x0000_7fff_9203_0000,
            event: 0x1024,
            code: 0xc000_0005,
            pc: 0x0000_7fff_2312_6789,
            filter_qpc: (1 << 56) + 1,
        };
        let bytes = record.encode();
        assert_eq!(bytes.len(), 64);
        assert_eq!(&bytes[..8], b"GKFAULT2");
        assert_eq!(Record::decode(&bytes, record.pid)?, record);
        assert_eq!(
            u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            record.info
        );
        assert_eq!(
            u64::from_le_bytes(bytes[40..48].try_into().unwrap()),
            u64::from(record.code)
        );
        assert_eq!(
            u64::from_le_bytes(bytes[48..56].try_into().unwrap()),
            record.pc
        );
        assert_eq!(
            u64::from_le_bytes(bytes[56..].try_into().unwrap()),
            record.filter_qpc
        );
        assert!(Record::decode(&bytes[..63], record.pid).is_err());
        assert!(Record::decode(&bytes, record.pid - 1).is_err());
        for (start, value) in [
            (0, 1u64),
            (8, 0),
            (16, 0),
            (16, 1 << 32),
            (24, 0),
            (40, 1 << 32),
        ] {
            let mut invalid = bytes;
            invalid[start..start + 8].copy_from_slice(&value.to_le_bytes());
            assert!(Record::decode(&invalid, record.pid).is_err());
        }
        Ok(())
    }
}
