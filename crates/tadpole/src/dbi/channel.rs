//! Single-writer, single-reader local transport. The request precedes all events.
//! Release the tail only after copying a complete frame out of the shared buffer.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{
    io,
    sync::atomic::{AtomicU32, AtomicU64, Ordering::*},
};
use windows_sys::Win32::{Foundation::*, System::Memory::*};

const SIZE: usize = 8 * 1024 * 1024;
#[repr(C)]
struct Shared {
    head: AtomicU64,
    tail: AtomicU64,
    ready: AtomicU32,
    stop: AtomicU32,
    cleanup: AtomicU32,
    dropped: AtomicU64,
    bytes: std::cell::UnsafeCell<[u8; SIZE]>,
}

pub struct Channel {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    handle: Option<OwnedHandle>,
}
type Frame = (Vec<u8>, Vec<u8>);
impl Drop for Channel {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view);
        }
    }
}
#[allow(dead_code)] // Each endpoint uses one side of the protocol.
impl Channel {
    pub fn create() -> io::Result<Self> {
        unsafe {
            let raw = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                size_of::<Shared>() as u32,
                std::ptr::null(),
            );
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle::from_raw_handle(raw);
            let mut channel = Self::map(handle.as_raw_handle())?;
            channel.handle = Some(handle);
            Ok(channel)
        }
    }
    pub fn section(&self) -> HANDLE {
        self.handle.as_ref().unwrap().as_raw_handle()
    }
    // The controller lends a non-executable section handle just for mapping.
    // Each mapped view holds its own reference until UnmapViewOfFile.
    pub unsafe fn map(handle: HANDLE) -> io::Result<Self> {
        let view = unsafe {
            MapViewOfFile(
                handle,
                FILE_MAP_READ | FILE_MAP_WRITE,
                0,
                0,
                size_of::<Shared>(),
            )
        };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { view, handle: None })
    }
    fn shared(&self) -> &Shared {
        unsafe { &*self.view.Value.cast::<Shared>() }
    }
    pub fn ready(&self, publish: bool) -> bool {
        if publish {
            self.shared().ready.store(1, Release);
        }
        self.shared().ready.load(Acquire) != 0
    }
    pub fn stop(&self) {
        self.shared().stop.store(1, Release)
    }
    pub fn stopped(&self) -> bool {
        self.shared().stop.load(Acquire) != 0
    }
    pub fn finish(&self, retained: bool) {
        self.shared()
            .cleanup
            .store(if retained { 2 } else { 1 }, Release)
    }
    pub fn cleanup(&self) -> u32 {
        self.shared().cleanup.load(Acquire)
    }
    pub fn drop_batch(&self) {
        self.shared().dropped.fetch_add(1, Relaxed);
    }
    pub fn dropped(&self) -> u64 {
        self.shared().dropped.load(Acquire)
    }
    fn copy(&self, pos: u64, buf: *mut u8, len: usize, write: bool) {
        let at = pos as usize % SIZE;
        let n = len.min(SIZE - at);
        unsafe {
            let p = self.shared().bytes.get().cast::<u8>();
            for (mem, data, count) in [(p.add(at), buf, n), (p, buf.add(n), len - n)] {
                if write {
                    std::ptr::copy_nonoverlapping(data, mem, count)
                } else {
                    std::ptr::copy_nonoverlapping(mem, data, count)
                }
            }
        }
    }
    pub fn push(&mut self, json: &[u8], data: &[u8]) -> io::Result<bool> {
        let s = self.shared();
        let head = s.head.load(Relaxed);
        let used = head.wrapping_sub(s.tail.load(Acquire));
        let total = 8 + json.len() + data.len();
        if total > SIZE || used > SIZE as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if used as usize + total > SIZE {
            return Ok(false);
        }
        let mut pos = head;
        for part in [
            &(json.len() as u32).to_le_bytes()[..],
            &(data.len() as u32).to_le_bytes(),
            json,
            data,
        ] {
            self.copy(pos, part.as_ptr().cast_mut(), part.len(), true);
            pos = pos.wrapping_add(part.len() as u64);
        }
        s.head.store(pos, Release);
        Ok(true)
    }
    pub fn pop(&mut self) -> io::Result<Option<Frame>> {
        let s = self.shared();
        let tail = s.tail.load(Relaxed);
        let used = s.head.load(Acquire).wrapping_sub(tail);
        if used == 0 {
            return Ok(None);
        }
        if !(8..=SIZE as u64).contains(&used) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut header = [0u8; 8];
        self.copy(tail, header.as_mut_ptr(), 8, false);
        let a = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let b = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        if 8 + a + b > used as usize || b > 4096 * 32 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut json = vec![0; a];
        let mut data = vec![0; b];
        self.copy(tail.wrapping_add(8), json.as_mut_ptr(), a, false);
        self.copy(tail.wrapping_add(8 + a as u64), data.as_mut_ptr(), b, false);
        s.tail.store(tail.wrapping_add((8 + a + b) as u64), Release);
        Ok(Some((json, data)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transport_wraps_without_overwriting() {
        let mut host = Channel::create().unwrap();
        let mut peer = unsafe { Channel::map(host.section()) }.unwrap();
        let large = vec![1; SIZE - 12];
        assert!(host.push(&large, &[]).unwrap());
        assert!(!host.push(b"x", &[]).unwrap());
        assert_eq!(peer.pop().unwrap().unwrap().0, large);
        assert!(peer.push(b"{}", &[1; 32]).unwrap());
        assert_eq!(host.pop().unwrap().unwrap(), (b"{}".to_vec(), vec![1; 32]));
        assert!(host.pop().unwrap().is_none());
        host.stop();
        assert!(peer.stopped());
        peer.finish(true);
        assert_eq!(host.cleanup(), 2);
    }
}
