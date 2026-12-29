//! Replace a stateless native response without reinitializing its owner.
use super::{Context, Revision, folder};
use crate::player::load_library;
use gatekit_packages::{contracts::Export, responder_image};
use gatekit_sdk::exchange::{Handler, UNIT_EXPORT, units};
use gatekit_session::packages::source::regular;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::CString,
    io::{self, Error},
    path::Path,
    sync::{Mutex, atomic::Ordering},
};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;

// The native ABI cannot prove that a DLL has no remaining foreign references.
// Charge even a loaded image whose entry point cannot be resolved.
struct Images {
    entries: BTreeMap<String, Option<Handler>>,
    mapped: u64,
}

impl Images {
    fn reserve(&self, size: u32) -> io::Result<u64> {
        let total = self.mapped + u64::from(size);
        if self.entries.len() >= 32 || total > 128 << 20 {
            return Err(Error::other(
                "Native responder image budget reached. Restart required",
            ));
        }
        Ok(total)
    }
}

static IMAGES: Mutex<Images> = Mutex::new(Images {
    entries: BTreeMap::new(),
    mapped: 0,
});

pub(in crate::player) fn retained() -> Option<(usize, u64)> {
    let images = IMAGES.try_lock().ok()?;
    Some((images.entries.len(), images.mapped))
}

fn prepare(path: &Path, digest: &str, expected: &[u8]) -> io::Result<Handler> {
    let mut file = regular(path)?;
    if file.metadata()?.len() > 32 << 20 {
        return Err(Error::other("Responder DLL exceeds 32 MiB"));
    }
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    if format!("{:x}", hash.finalize()) != digest {
        return Err(Error::other("Responder image digest mismatch"));
    }
    let (size, bytes) = responder_image(&mut file, false)?;
    let records = units(&bytes).map_err(Error::other)?;
    if records.len() != 1 || records[0].bytes() != expected {
        return Err(Error::other("Responder contract or record layout changed"));
    }
    let mut images = IMAGES
        .try_lock()
        .map_err(|_| Error::other("Native loader busy"))?;
    let unavailable = || Error::other("Responder entry point unavailable");
    if let Some(handler) = images.entries.get(digest) {
        return handler.ok_or_else(unavailable);
    }
    let total = images.reserve(size)?;
    let export = CString::new(UNIT_EXPORT).map_err(Error::other)?;
    // The staging route and read-only file handle remain pinned through load.
    let library = load_library(path)?;
    images.mapped = total;
    let handler = unsafe {
        GetProcAddress(library, export.as_ptr().cast())
            .map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Handler>(f))
    };
    images.entries.insert(digest.into(), handler);
    handler.ok_or_else(unavailable)
}

pub(in crate::player) struct Replacement {
    ctx: &'static Context,
    epoch: u64,
    generation: u64,
    revision: u64,
    operation: Export,
    next: Option<Handler>,
    identity: Revision,
}

impl Replacement {
    pub(in crate::player) fn stage(
        plugins: &[&'static Context],
        epoch: u64,
        state: &Path,
        id: &str,
        image: &str,
    ) -> io::Result<Self> {
        let ctx = plugins
            .iter()
            .copied()
            .find(|p| {
                p.id == id && p.active.load(Ordering::Acquire) && p.release.manifest.is_native()
            })
            .ok_or_else(|| Error::other("No active native package for this ID"))?;
        let revision = ctx.services.revision.load(Ordering::Acquire);
        let generation = ctx.generation();
        let entry = ctx
            .release
            .manifest
            .entry
            .as_ref()
            .ok_or_else(|| Error::other("Missing native entry"))?;
        let (_, bytes) = responder_image(regular(&ctx.root.join(entry))?, true)?;
        let records = units(&bytes).map_err(Error::other)?;
        let [unit] = records.as_slice() else {
            return Err(Error::other(
                "Expected one replaceable responder in the installed package",
            ));
        };
        let operation = ctx
            .release
            .responders
            .get()
            .ok_or_else(|| Error::other("No native responders registered"))?
            .check_unit(unit)?;
        let mut identity = ctx.release.installed.clone();
        let next = if image == "installed" {
            None
        } else {
            if image.len() != 64 || !image.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::other("Expected a responder SHA-256"));
            }
            let staged = folder(state, "Reload", id)?;
            let handler = prepare(&staged.join(format!("{image}.dll")), image, unit.bytes())?;
            let mut hash = Sha256::new();
            hash.update(b"GateKit responder v1\0");
            hash.update(&identity.sha256);
            hash.update(image);
            identity.sha256 = format!("{:x}", hash.finalize());
            Some(handler)
        };
        Ok(Self {
            ctx,
            epoch,
            generation,
            revision,
            operation,
            next,
            identity,
        })
    }

    pub(in crate::player) fn commit(self, plugins: &[&Context], epoch: u64) -> io::Result<u64> {
        let ctx = self.ctx;
        if epoch != self.epoch
            || !plugins.iter().any(|p| std::ptr::eq(*p, ctx))
            || !ctx.active.load(Ordering::Acquire)
        {
            return Err(Error::other("Responder session or world changed"));
        }
        let _guard = ctx
            .services
            .code
            .try_write()
            .map_err(|_| Error::other("Transform in progress"))?;
        if self.generation != ctx.generation()
            || self.revision != ctx.services.revision.load(Ordering::Acquire)
        {
            return Err(Error::other("Stale responder revision"));
        }
        let mut identity = ctx
            .release
            .revision
            .try_lock()
            .map_err(|_| Error::other("Release busy"))?;
        if *identity == self.identity {
            return Ok(self.revision);
        }
        let number = self
            .generation
            .checked_add(1)
            .ok_or_else(|| Error::other("Package generation exhausted"))?;
        let revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| Error::other("Service revision exhausted"))?;
        let mut registry = ctx
            .registered
            .try_write()
            .map_err(|_| Error::other("Responder registry busy"))?;
        registry.replace(&self.operation, self.next)?;
        *identity = self.identity;
        ctx.release.generation.store(number, Ordering::Release);
        ctx.services.revision.store(revision, Ordering::Release);
        Ok(revision)
    }
}

#[cfg(test)]
mod catalog;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_the_next_image_before_either_limit_is_exceeded() {
        let mut images = Images {
            entries: BTreeMap::new(),
            mapped: (128 << 20) - 1,
        };
        assert_eq!(images.reserve(1).unwrap(), 128 << 20);
        assert!(images.reserve(2).is_err());
        images.mapped = 0;
        images
            .entries
            .extend((0..32).map(|i| (i.to_string(), None)));
        assert!(images.reserve(1).is_err());
    }
}
