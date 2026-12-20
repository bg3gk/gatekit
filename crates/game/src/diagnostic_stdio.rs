//! Private standard handles for a detached host or a diagnostic worker.
use std::{
    fs::File,
    io,
    os::windows::io::{AsRawHandle, OwnedHandle},
    path::Path,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
    System::Threading::*,
};

pub fn create(
    session: &Path,
    diagnostic: bool,
    mut startup: STARTUPINFOW,
    channel: &[OwnedHandle],
    spawn: impl FnOnce(&STARTUPINFOW, bool, u32) -> io::Result<()>,
) -> io::Result<()> {
    // The caller pins the Sessions directory against rename and uses a unique
    // session stem. create_new refuses existing files or reparse points.
    let files = [
        File::open(r"\\.\NUL")?,
        if diagnostic {
            File::create_new(session.with_extension("stdout"))?
        } else {
            File::options().write(true).open(r"\\.\NUL")?
        },
        File::create_new(session.with_extension(if diagnostic { "stderr" } else { "log" }))?,
    ];
    let streams = files.each_ref().map(AsRawHandle::as_raw_handle);
    for handle in streams {
        // Files own all three handles until after the synchronous creation.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let mut bytes = 0;
    // Win32 reports the buffer size for the one attribute on this sizing call.
    unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut bytes) };
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut allocation = vec![0usize; bytes.div_ceil(size_of::<usize>())];
    let list = allocation.as_mut_ptr().cast();
    // The word-aligned backing allocation and handles array outlive the list.
    if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    struct Initialized(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for Initialized {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    let _guard = Initialized(list);
    // A detached worker receives only its streams and the request's explicit
    // channel. A renderer spawned for diagnostics receives the streams alone.
    let handles: Vec<_> = streams
        .into_iter()
        .chain(channel.iter().map(AsRawHandle::as_raw_handle))
        .collect();
    if unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(handles.as_slice()),
            ptr::null_mut(),
            ptr::null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    startup.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.dwFlags |= STARTF_USESTDHANDLES;
    [startup.hStdInput, startup.hStdOutput, startup.hStdError] = streams;
    let extended = STARTUPINFOEXW {
        StartupInfo: startup,
        lpAttributeList: list,
    };
    spawn(&extended.StartupInfo, true, EXTENDED_STARTUPINFO_PRESENT)
}
