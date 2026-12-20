//! A one-shot response and one-way cancellation. Windows owns the lifetime
//! of the three anonymous objects even if either process dies mid-transfer.
use super::*;
use std::{
    cell::UnsafeCell,
    ptr::null,
    sync::atomic::{AtomicU32, Ordering},
};
use windows_sys::Win32::{
    Foundation::{
        DuplicateHandle, GetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        SetHandleInformation, WAIT_OBJECT_0,
    },
    System::Memory::*,
};

const LIMIT: usize = 8 << 20;

#[repr(C)]
struct Page {
    ticket: [u8; 64],
    handles: [usize; 3],
    length: AtomicU32,
    data: UnsafeCell<[u8; LIMIT]>,
}

struct View(MEMORY_MAPPED_VIEW_ADDRESS);

impl View {
    fn map(section: HANDLE) -> io::Result<Self> {
        let raw = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, size_of::<Page>()) };
        if raw.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }

    fn page(&self) -> &Page {
        // The zero-filled mapping has the requested size and page alignment.
        // Its header is immutable from handoff until the final view closes.
        unsafe { &*self.0.Value.cast::<Page>() }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe { UnmapViewOfFile(self.0) };
    }
}

pub(super) struct Inbox {
    section: OwnedHandle,
    ready: OwnedHandle,
}

pub(super) struct Sender([OwnedHandle; 3]);

#[derive(Serialize, Deserialize)]
struct Envelope {
    worker: u32,
    created: u64,
    result: Reply,
}

fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn inherit(source: &OwnedHandle, access: u32) -> io::Result<OwnedHandle> {
    let mut handle = std::ptr::null_mut();
    let current = unsafe { GetCurrentProcess() };
    if unsafe {
        DuplicateHandle(
            current,
            source.as_raw_handle(),
            current,
            &mut handle,
            access,
            1,
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    owned(handle)
}

fn ticket(value: &str) -> io::Result<[u8; 64]> {
    let mut bytes = [0u8; 64];
    if value.is_empty()
        || value.len() > bytes.len()
        || !value.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    {
        return Err(fail("Invalid launch ticket"));
    }
    bytes[..value.len()].copy_from_slice(value.as_bytes());
    Ok(bytes)
}

impl Inbox {
    pub(super) fn new(id: &str, cancellation: &OwnedHandle) -> io::Result<(Self, Sender)> {
        let section = owned(unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                size_of::<Page>() as u32,
                null(),
            )
        })?;
        let ready = owned(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        let sender = Sender([
            inherit(&section, FILE_MAP_WRITE)?,
            inherit(&ready, EVENT_MODIFY_STATE)?,
            inherit(cancellation, PROCESS_SYNCHRONIZE)?,
        ]);
        let view = View::map(section.as_raw_handle())?;
        // The worker has not been started. Only the header is touched here.
        let page = unsafe { &mut *view.0.Value.cast::<Page>() };
        page.ticket = ticket(id)?;
        page.handles = sender.route();
        Ok((Self { section, ready }, sender))
    }

    pub(super) fn event(&self) -> HANDLE {
        self.ready.as_raw_handle()
    }

    pub(super) fn receive(&self, id: &str, owner: (u32, u64)) -> io::Result<Option<Reply>> {
        let view = View::map(self.section.as_raw_handle())?;
        let page = view.page();
        if page.ticket != ticket(id)? {
            return Err(fail("Launch ticket changed during startup"));
        }
        let length = page.length.load(Ordering::Acquire) as usize;
        if length == 0 {
            return Ok(None);
        }
        if length > LIMIT {
            return Err(fail("Oversized launch reply"));
        }
        // A single writer publishes the length after the final byte. It
        // cannot reuse this page for another response or generation.
        let data = unsafe { std::slice::from_raw_parts(page.data.get().cast::<u8>(), length) };
        let reply: Envelope = serde_json::from_slice(data)?;
        if (reply.worker, reply.created) != owner {
            return Err(fail("Launch reply belongs to a different worker"));
        }
        Ok(Some(reply.result))
    }
}

impl Sender {
    pub(super) fn handles(&self) -> &[OwnedHandle] {
        &self.0
    }

    pub(super) fn route(&self) -> [usize; 3] {
        self.0.each_ref().map(|h| h.as_raw_handle() as usize)
    }

    pub(super) fn inherited(id: &str, route: [usize; 3]) -> io::Result<Self> {
        let invalid = || fail("Invalid launch channel");
        let handles = route.map(|value| value as HANDLE);
        for (index, &handle) in handles.iter().enumerate() {
            let mut flags = 0;
            if route[index] == 0
                || route[index] > isize::MAX as usize
                || handles[..index].contains(&handle)
                || unsafe { GetHandleInformation(handle, &mut flags) } == 0
                || flags & HANDLE_FLAG_INHERIT == 0
            {
                return Err(invalid());
            }
        }
        let view = View::map(handles[0])?;
        let page = view.page();
        if page.ticket != ticket(id)?
            || page.handles != route
            || page.length.load(Ordering::Acquire) != 0
        {
            return Err(invalid());
        }
        // The launcher's explicit handle list grants these three distinct
        // handles once. None may propagate to a renderer or a lease keeper.
        for handle in handles {
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self(handles.map(|handle| unsafe {
            OwnedHandle::from_raw_handle(handle)
        })))
    }

    pub(super) fn cancel_event(&self) -> HANDLE {
        self.0[2].as_raw_handle()
    }

    pub(super) fn check_cancelled(&self) -> io::Result<()> {
        match unsafe { WaitForSingleObject(self.cancel_event(), 0) } {
            WAIT_OBJECT_0 => Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Launch cancelled",
            )),
            WAIT_TIMEOUT => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn publish(&mut self, result: Reply) -> io::Result<()> {
        let bytes = serde_json::to_vec(&Envelope {
            worker: std::process::id(),
            created: creation_time(unsafe { GetCurrentProcess() })?,
            result,
        })?;
        if bytes.len() > LIMIT {
            return Err(fail("Oversized launch reply"));
        }
        let view = View::map(self.0[0].as_raw_handle())?;
        let page = view.page();
        if page.length.load(Ordering::Acquire) != 0 {
            return Err(fail("Duplicate launch reply"));
        }
        // The only sender owns the payload until the release store.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), page.data.get().cast(), bytes.len())
        };
        page.length.store(bytes.len() as u32, Ordering::Release);
        Ok(())
    }

    fn signal(&self) -> io::Result<()> {
        if unsafe { SetEvent(self.0[1].as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Request {
    pub(super) fn reply(&self, result: Reply) -> io::Result<()> {
        if let Some(sender) = self.channel.borrow_mut().as_mut() {
            sender.publish(result)?;
            sender.signal()?;
        }
        self.channel.take();
        self.replied.set(true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result() -> Reply {
        Reply::Error {
            error: "fixture".into(),
        }
    }

    #[test]
    fn caller_exit_at_each_publication_boundary_preserves_the_next_channel() -> io::Result<()> {
        let cancel = Cancellation::default().listen()?;
        for phase in 0..=2 {
            let (inbox, mut sender) = Inbox::new("ab", &cancel)?;
            let mut owner = Some(inbox);
            if phase == 0 {
                drop(owner.take());
            }
            sender.publish(result())?;
            if phase == 1 {
                drop(owner.take());
            }
            let (next, _) = Inbox::new("ab", &cancel)?;
            sender.signal()?;
            drop(owner);
            assert_eq!(
                unsafe { WaitForSingleObject(next.event(), 0) },
                WAIT_TIMEOUT
            );
            assert!(next.receive("ab", (1, 1))?.is_none());
            assert!(sender.publish(result()).is_err());
        }
        Ok(())
    }

    #[test]
    fn handoff_and_commit_require_the_exact_generation_and_handles() -> io::Result<()> {
        let cancel = Cancellation::default().listen()?;
        let (inbox, sender) = Inbox::new("abc", &cancel)?;
        let [mapping, event, abort] = sender.route();
        assert!(Sender::inherited("def", sender.route()).is_err());
        assert!(Sender::inherited("abc", [mapping, abort, event]).is_err());
        assert!(Sender::inherited("abc", [mapping, event, event]).is_err());
        assert!(inbox.receive("def", (1, 1)).is_err());
        let view = View::map(sender.0[0].as_raw_handle())?;
        let page = view.page();
        unsafe { page.data.get().cast::<u8>().write(b'{') };
        sender.signal()?;
        assert!(inbox.receive("abc", (1, 1))?.is_none());
        page.length.store(1, Ordering::Release);
        assert!(inbox.receive("abc", (1, 1)).is_err());
        page.length.store(u32::MAX, Ordering::Release);
        assert!(inbox.receive("abc", (1, 1)).is_err());
        Ok(())
    }
}
