use super::*;
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows_sys::Win32::Networking::WinHttp::*;
struct Handle(*mut c_void);
impl Handle {
    fn new(p: *mut c_void) -> io::Result<Self> {
        if p.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(p))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub fn github(api: bool, path: &str, out: &mut impl Write, limit: u64) -> io::Result<()> {
    https(
        if api { "api.github.com" } else { "github.com" },
        path,
        out,
        limit,
    )
}

pub fn https(server: &str, path: &str, out: &mut impl Write, limit: u64) -> io::Result<()> {
    let server = server.encode_utf16().chain([0]).collect::<Vec<_>>();
    let url = path.encode_utf16().chain([0]).collect::<Vec<_>>();
    use windows_sys::core::w;
    // The system HTTPS client validates certificates and follows the release
    // asset redirect. No tokens or credentials are needed for public releases.
    unsafe {
        let client = Handle::new(WinHttpOpen(
            w!("GateKit"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(client.0, 8000, 8000, 15000, 30000))?;
        let host = Handle::new(WinHttpConnect(client.0, server.as_ptr(), 443, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            host.0,
            w!("GET"),
            url.as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        check(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        check(WinHttpReceiveResponse(request.0, null_mut()))?;
        let mut status = 0u32;
        let mut len = 4;
        check(WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status as *mut u32).cast(),
            &mut len,
            null_mut(),
        ))?;
        if status != 200 {
            return Err(err(format!("Release download returned HTTP {status}")));
        }
        let mut chunk = vec![0u8; 128 * 1024];
        let mut total = 0u64;
        loop {
            let mut n = 0;
            check(WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut n,
            ))?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > limit {
                return Err(err("Release asset is too large"));
            }
            out.write_all(&chunk[..n as usize])?;
        }
    }
    Ok(())
}
