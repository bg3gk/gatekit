//! One independent private file per selected profile or GameSessionID.
//! Open on startup or the verified load worker. Publication never waits on SDL.
use super::{Sections, invalid};
use gatekit_packages::storage::{ENVELOPE_LIMIT, decode_personal, encode_personal};
use gatekit_session::{hold_route, publication::publish_private, validate_private_handle};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

fn load(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    validate_private_handle(&file, path)?;
    if file.metadata()?.len() > ENVELOPE_LIMIT as u64 {
        return Err(invalid("Personal storage too large"));
    }
    let mut bytes = Vec::new();
    file.take(ENVELOPE_LIMIT as u64).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

struct Request {
    ticket: i32,
    frames: Sections,
}

#[derive(Default)]
struct View {
    frames: Sections,
    // Only one pending write. Retain bounded publication results for SDK callers.
    receipts: std::collections::VecDeque<(i32, u8)>,
}

pub(super) struct Local {
    view: Arc<Mutex<View>>,
    #[cfg(test)]
    done: Mutex<std::sync::mpsc::Receiver<i32>>,
    sender: SyncSender<Request>,
    active: Arc<AtomicBool>,
}

impl Drop for Local {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

impl Local {
    pub(super) fn open(root: &Path, scope: &str) -> io::Result<Self> {
        if scope != "profile" && super::canonical(scope).as_deref() != Some(scope) {
            return Err(invalid("Invalid storage scope"));
        }
        let _route = hold_route(root)?;
        let path = root.join(format!("Storage-{scope}.bin"));
        let mut source = load(&path)?;
        let frames = source
            .as_deref()
            .map(|bytes| decode_personal(scope, bytes))
            .transpose()?
            .unwrap_or_default();
        let scope = scope.to_owned();
        let view = Arc::new(Mutex::new(View {
            frames,
            ..Default::default()
        }));
        let active = Arc::new(AtomicBool::new(true));
        let (sender, jobs) = sync_channel::<Request>(1);
        #[cfg(test)]
        let (completed, done) = std::sync::mpsc::channel();
        let local = Local {
            #[cfg(test)]
            done: Mutex::new(done),
            view: view.clone(),
            sender,
            active: active.clone(),
        };
        std::thread::Builder::new()
            .name("GateKit personal storage".into())
            .spawn(move || {
                for Request { ticket, frames } in jobs {
                    let write = || -> io::Result<Vec<u8>> {
                        let bytes = encode_personal(&scope, &frames)?;
                        publish_private(&path, None, &bytes, source.is_some(), || {
                            if load(&path)? != source || !active.load(Ordering::Acquire) {
                                return Err(invalid("Personal storage changed"));
                            }
                            Ok(())
                        })?;
                        Ok(bytes)
                    };
                    let result = write();
                    let Ok(mut updated) = view.lock() else { break };
                    let status = if let Ok(next) = result {
                        source = Some(next);
                        updated.frames = frames;
                        1
                    } else {
                        2
                    };
                    if let Some((id, value)) = updated.receipts.back_mut()
                        && *id == ticket
                    {
                        *value = status;
                    }
                    #[cfg(test)]
                    {
                        drop(updated);
                        let _ = completed.send(ticket);
                    }
                }
            })?;
        Ok(local)
    }

    #[cfg(test)]
    pub(super) fn latest(&self) -> u32 {
        self.view.lock().unwrap().receipts.back().unwrap().0 as u32
    }

    #[cfg(test)]
    pub(super) fn completed(&self, ticket: u32) {
        assert_eq!(self.done.lock().unwrap().recv().unwrap(), ticket as i32);
    }

    pub(super) fn read<T>(&self, f: impl FnOnce(&Sections) -> Option<T>) -> Option<T> {
        f(&self.view.try_lock().ok()?.frames)
    }

    pub(super) fn status(&self, ticket: i32) -> Option<u8> {
        self.view
            .try_lock()
            .ok()?
            .receipts
            .iter()
            .find(|(id, _)| *id == ticket)
            .map(|(_, result)| *result)
    }

    pub(super) fn queue(
        &self,
        change: impl FnOnce(&mut Sections) -> io::Result<()>,
    ) -> io::Result<i32> {
        static NEXT: AtomicI32 = AtomicI32::new(1);
        let mut view = self.view.try_lock().map_err(|_| invalid("Storage busy"))?;
        if matches!(view.receipts.back(), Some((_, 0))) {
            return Err(invalid("Previous storage publication pending"));
        }
        let mut frames = view.frames.clone();
        change(&mut frames)?;
        let ticket = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| invalid("No publication tickets left"))?;
        self.sender
            .try_send(Request { ticket, frames })
            .map_err(|_| invalid("Storage worker unavailable"))?;
        if view.receipts.len() >= 256 {
            view.receipts.pop_front();
        }
        view.receipts.push_back((ticket, 0));
        Ok(ticket)
    }
}
