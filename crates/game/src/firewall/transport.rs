//! One request per local connection. Only the service creates pipe instances.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::{Authorization::*, SECURITY_ATTRIBUTES},
        Storage::FileSystem::*,
        System::{IO::*, Pipes::*, Threading::*},
    },
    core::w,
};

const PIPE: *const u16 = w!(r"\\.\pipe\GateKit.Network");
const LIMIT: usize = 64 * 1024;
const IO_MS: u32 = 5_000;
const RESPONSE_MS: u32 = 60_000;
type Handler = fn(&[u8], HANDLE) -> io::Result<Vec<u8>>;

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

fn event() -> io::Result<OwnedHandle> {
    owned(unsafe { CreateEventW(null(), 1, 0, null()) })
}

fn listen(name: *const u16) -> io::Result<OwnedHandle> {
    // Interactive users get only data read/write, attribute read and
    // synchronize. GENERIC_WRITE would grant FILE_CREATE_PIPE_INSTANCE.
    let mut descriptor = null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;SY)(A;;0x100083;;;IU)"),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = owned(CreateNamedPipeW(
            name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            LIMIT as u32 + 4,
            LIMIT as u32,
            IO_MS,
            &attributes,
        ));
        LocalFree(descriptor);
        pipe
    }
}

struct Channel {
    pipe: OwnedHandle,
    stop: HANDLE,
}

impl Channel {
    fn io(
        &self,
        timeout: u32,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let done = event()?;
        let mut op = OVERLAPPED {
            hEvent: done.as_raw_handle(),
            ..Default::default()
        };
        let pipe = self.pipe.as_raw_handle();
        let mut bytes = 0;
        unsafe {
            if start(pipe, &mut op) == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                    return Err(error);
                }
                let handles = [op.hEvent, self.stop];
                let count = if self.stop.is_null() { 1 } else { 2 };
                let status = WaitForMultipleObjects(count, handles.as_ptr(), 0, timeout);
                if status != WAIT_OBJECT_0 {
                    let error = match status {
                        WAIT_TIMEOUT => io::ErrorKind::TimedOut.into(),
                        WAIT_FAILED => io::Error::last_os_error(),
                        _ => io::ErrorKind::Interrupted.into(),
                    };
                    // Cancellation can race completion. Keep the operation,
                    // buffer and event alive until Windows releases them.
                    CancelIoEx(pipe, &op);
                    GetOverlappedResult(pipe, &op, &mut bytes, 1);
                    return Err(error);
                }
            }
            if GetOverlappedResult(pipe, &op, &mut bytes, 0) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(bytes as usize)
    }

    fn read(&self, buffer: &mut [u8], timeout: u32) -> io::Result<usize> {
        self.io(timeout, |pipe, op| unsafe {
            ReadFile(
                pipe,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                null_mut(),
                op,
            )
        })
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        let n = self.io(IO_MS, |pipe, op| unsafe {
            WriteFile(pipe, data.as_ptr(), data.len() as u32, null_mut(), op)
        })?;
        if n != data.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }

    fn respond(&self, handler: Handler) -> io::Result<()> {
        let mut request = vec![0; LIMIT];
        // Message mode rejects oversized writes with ERROR_MORE_DATA.
        let len = self.read(&mut request, IO_MS)?;
        check_len(len)?;
        if unsafe { WaitForSingleObject(self.stop, 0) } != WAIT_TIMEOUT {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let reply = handler(&request[..len], self.pipe.as_raw_handle())?;
        check_len(reply.len())?;
        // The client stays in byte mode to avoid broader pipe access.
        self.write(&(reply.len() as u32).to_le_bytes())?;
        self.write(&reply)?;
        // Disconnect discards unread bytes. Wait for the client to close
        // with cancellable I/O instead of blocking in FlushFileBuffers.
        let _ = self.read(&mut [0], IO_MS);
        Ok(())
    }

    fn run(&self, handler: Handler) -> io::Result<()> {
        let pipe = self.pipe.as_raw_handle();
        while unsafe { WaitForSingleObject(self.stop, 0) } == WAIT_TIMEOUT {
            match self.io(INFINITE, |h, op| unsafe { ConnectNamedPipe(h, op) }) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(()),
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => {}
                Err(e) if e.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
                    unsafe { DisconnectNamedPipe(pipe) };
                    continue;
                }
                Err(e) => return Err(e),
            }
            // One malformed or abandoned request must not stop the service.
            let _ = self.respond(handler);
            if unsafe { DisconnectNamedPipe(pipe) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

fn check_len(n: usize) -> io::Result<()> {
    if !(1..=LIMIT).contains(&n) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid network service message length",
        ));
    }
    Ok(())
}

pub(super) fn serve(
    stop: HANDLE,
    handler: Handler,
    ready: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let channel = Channel {
        pipe: listen(PIPE)?,
        stop,
    };
    ready()?;
    channel.run(handler)
}

fn connect(name: *const u16, service_pid: u32) -> io::Result<Channel> {
    let open = || unsafe {
        owned(CreateFileW(
            name,
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            0,
            null(),
            OPEN_EXISTING,
            // Dynamic tracking attaches the security context to the first
            // write, after checking the server on this same handle.
            FILE_FLAG_OVERLAPPED
                | SECURITY_SQOS_PRESENT
                | SECURITY_IMPERSONATION
                | SECURITY_CONTEXT_TRACKING,
            null_mut(),
        ))
    };
    let pipe = match open() {
        Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
            if unsafe { WaitNamedPipeW(name, IO_MS) } == 0 {
                return Err(io::Error::last_os_error());
            }
            open()?
        }
        result => result?,
    };
    let mut pid = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if service_pid == 0 || pid != service_pid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Unexpected network service process",
        ));
    }
    Ok(Channel {
        pipe,
        stop: null_mut(),
    })
}

fn call(name: *const u16, request: &[u8], service_pid: u32) -> io::Result<Vec<u8>> {
    check_len(request.len())?;
    let channel = connect(name, service_pid).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("Cannot connect to GateKit Network Service. {e}"),
        )
    })?;
    channel
        .write(request)
        .map_err(|e| io::Error::new(e.kind(), format!("Cannot send the network request. {e}")))?;
    let mut size = [0; 4];
    if channel.read(&mut size, RESPONSE_MS)? != size.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let n = u32::from_le_bytes(size) as usize;
    check_len(n)?;
    let mut reply = vec![0; n];
    if channel.read(&mut reply, IO_MS)? != n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(reply)
}

pub(super) fn exchange(request: &[u8], service_pid: u32) -> io::Result<Vec<u8>> {
    call(PIPE, request, service_pid)
}

#[cfg(test)]
pub(super) fn inspect_fixture(request: &[u8], handler: Handler) -> io::Result<Vec<u8>> {
    let name = format!(r"\\.\pipe\GateKit.Test.{}.profile", std::process::id())
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let pipe = listen(name.as_ptr())?;
    let stop = event()?;
    let server = Channel {
        pipe,
        stop: stop.as_raw_handle(),
    };
    let client = connect(name.as_ptr(), std::process::id())?;
    client.write(request)?;
    let mut body = vec![0; LIMIT];
    let n = server.read(&mut body, IO_MS)?;
    handler(&body[..n], server.pipe.as_raw_handle())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{process, thread};

    fn pipe_name(case: &str) -> Vec<u16> {
        format!(r"\\.\pipe\GateKit.Test.{}.{case}", process::id())
            .encode_utf16()
            .chain([0])
            .collect()
    }

    #[test]
    fn local_message_bounds_and_peer_identity() -> io::Result<()> {
        let name = pipe_name("exchange");
        let pipe = listen(name.as_ptr())?;
        assert!(listen(name.as_ptr()).is_err());
        let stop = event()?;
        let server = stop.try_clone()?;
        let worker = thread::spawn(move || {
            Channel {
                pipe,
                stop: server.as_raw_handle(),
            }
            .run(|data, _| {
                if data == b"reject" {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(data.to_vec())
            })
        });
        let result = (|| -> io::Result<()> {
            let pid = process::id();
            let send = |data: &[u8]| call(name.as_ptr(), data, pid);
            assert!(send(&[]).is_err());
            assert!(send(&vec![0; LIMIT + 1]).is_err());
            assert_eq!(
                call(name.as_ptr(), b"private", pid + 1).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert!(send(b"reject").is_err());
            let largest = vec![17; LIMIT];
            assert_eq!(send(&largest)?, largest);
            assert_eq!(send(b"next")?, b"next");
            Ok(())
        })();
        assert_ne!(unsafe { SetEvent(stop.as_raw_handle()) }, 0);
        worker.join().unwrap()?;
        result
    }

    #[test]
    fn no_client_context_before_first_message() -> io::Result<()> {
        use windows_sys::Win32::Security::RevertToSelf;

        let name = pipe_name("context");
        let pipe = listen(name.as_ptr())?;
        let stop = event()?;
        let channel = Channel {
            pipe,
            stop: stop.as_raw_handle(),
        };
        let client = connect(name.as_ptr(), process::id())?;
        let impersonates = || unsafe {
            if ImpersonateNamedPipeClient(channel.pipe.as_raw_handle()) == 0 {
                return false;
            }
            assert_ne!(RevertToSelf(), 0);
            true
        };
        assert!(!impersonates());
        client.write(b"inspect")?;
        assert_eq!(channel.read(&mut [0; 8], IO_MS)?, 7);
        assert!(impersonates());
        Ok(())
    }

    #[test]
    fn stop_cancels_a_silent_client() -> io::Result<()> {
        let name = pipe_name("stop");
        let pipe = listen(name.as_ptr())?;
        let stop = event()?;
        let channel = Channel {
            pipe,
            stop: stop.as_raw_handle(),
        };
        let _client = connect(name.as_ptr(), process::id())?;
        assert_ne!(unsafe { SetEvent(stop.as_raw_handle()) }, 0);
        let error = channel
            .respond(|_, _| panic!("No request was sent"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        Ok(())
    }
}
