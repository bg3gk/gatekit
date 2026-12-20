//! Read-only identity and current-thread unwind for the primary process image.
use std::{
    ffi::c_void,
    fmt::Write,
    io, ptr,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        Diagnostics::Debug::RtlCaptureStackBackTrace,
        LibraryLoader::GetModuleHandleW,
        ProcessStatus::{K32GetModuleInformation, MODULEINFO},
        Threading::{GetCurrentProcess, GetCurrentThreadId, GetProcessTimes},
    },
};

const DEPTH: usize = 24;

#[derive(Clone, Copy)]
pub struct Image {
    pub base: usize,
    pub size: usize,
    pub entry_rva: usize,
    pub creation: u64,
}

impl Image {
    pub fn current() -> io::Result<Self> {
        let mut image = MODULEINFO::default();
        let [mut creation, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        // The main image is loaded for the process lifetime. Every output
        // pointer is valid and distinct, and the process pseudohandle is local.
        unsafe {
            let process = GetCurrentProcess();
            let module = GetModuleHandleW(ptr::null());
            if module.is_null()
                || K32GetModuleInformation(process, module, &mut image, size_of_val(&image) as u32)
                    == 0
                || GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        let base = image.lpBaseOfDll as usize;
        let size = image.SizeOfImage as usize;
        let entry_rva = (image.EntryPoint as usize)
            .checked_sub(base)
            .filter(|rva| *rva < size)
            .ok_or_else(|| io::Error::other("Entry point is outside the primary image"))?;
        Ok(Self {
            base,
            size,
            entry_rva,
            creation: (u64::from(creation.dwHighDateTime) << 32)
                | u64::from(creation.dwLowDateTime),
        })
    }

    pub fn capture(self) -> Stack {
        let mut addresses = [ptr::null_mut::<c_void>(); DEPTH];
        // This API walks the current callback thread into the fixed output
        // array. The game owns all captured frames and no address is dereferenced.
        let (count, thread) = unsafe {
            (
                usize::from(RtlCaptureStackBackTrace(
                    0,
                    DEPTH as u32,
                    addresses.as_mut_ptr(),
                    ptr::null_mut(),
                )),
                GetCurrentThreadId(),
            )
        };
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        let frames = addresses.map(|address| {
            (address as usize)
                .checked_sub(self.base)
                .filter(|offset| *offset < self.size)
                .and_then(|offset| u32::try_from(offset).ok())
        });
        Stack {
            timestamp,
            thread,
            frames,
            count,
        }
    }
}

pub struct Stack {
    timestamp: u128,
    thread: u32,
    frames: [Option<u32>; DEPTH],
    count: usize,
}

impl Stack {
    pub fn image_offsets(&self) -> impl Iterator<Item = u32> + '_ {
        self.frames.iter().take(self.count).copied().flatten()
    }

    pub(super) fn report(&self) -> String {
        let mut output = format!(
            "executed=vkQueuePresentKHR\nobserved=successful-presentation\nthread_id={}\ncapture_unix_ns={}\nstack=",
            self.thread, self.timestamp
        );
        for (index, frame) in self.frames.iter().take(self.count).enumerate() {
            if index != 0 {
                output.push(',');
            }
            match frame {
                Some(rva) => write!(output, "{rva:x}").expect("format to string"),
                None => output.push('?'),
            }
        }
        if self.count == 0 {
            output.push('?');
        }
        output.push('\n');
        output
    }
}
