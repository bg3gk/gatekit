//! The focus book owns one outstanding readback. The renderer never
//! enters the book. A result belongs to the same observed focus revision
//! at submission and collection, even when DMA finishes out of order.
use super::{Error, ui::focus::SOURCE};
use gatekit_sdk::inapi::{UiFocus, UiFrame, UiFrameInfo, UiFrameTicket, UiRegion};
use gatekit_session::capture::transport::local;
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

static SERIAL: AtomicU64 = AtomicU64::new(1);

pub(super) struct Pending {
    pub(super) owner: Box<str>,
    id: u64,
    focus: UiFocus,
    region: UiRegion,
    capture: local::Ticket,
}

fn error(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::WouldBlock => Error::Busy,
        io::ErrorKind::InvalidInput => Error::Invalid,
        _ => Error::Unavailable,
    }
}

pub(super) fn request(
    owner: &str,
    focus: UiFocus,
    region: UiRegion,
) -> Result<UiFrameTicket, Error> {
    SOURCE.access(owner, |book| {
        book.validate(owner, &focus)?;
        book.policy.frame.take_if(|p| p.capture.expired());
        if book.policy.frame.is_some() {
            return Err(Error::Busy);
        }
        let id = SERIAL
            .try_update(Relaxed, Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::Capacity)?;
        let capture =
            local::request(region.x, region.y, region.width, region.height).map_err(error)?;
        book.policy.frame = Some(Pending {
            owner: owner.into(),
            id,
            focus,
            region,
            capture,
        });
        Ok(UiFrameTicket { id })
    })
}

fn take(slot: &mut Option<Pending>, owner: &str, id: u64) -> Result<Pending, Error> {
    slot.take_if(|p| p.owner.as_ref() == owner && p.id == id)
        .ok_or(Error::Stale)
}

pub(super) fn cancel(owner: &str, ticket: UiFrameTicket) -> Result<UiFrameTicket, Error> {
    SOURCE.access(owner, |book| {
        take(&mut book.policy.frame, owner, ticket.id)?;
        Ok(ticket)
    })
}

fn verify_source(exe: &Path, session: &str, vulkan: bool, captured: u128) -> Result<(), Error> {
    let expected = if vulkan { "bg3.exe" } else { "bg3_dx11.exe" };
    if u128::from_str_radix(session, 16).ok() != Some(captured)
        || !exe
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(expected))
    {
        return Err(Error::Stale);
    }
    Ok(())
}

pub(super) fn read(owner: &str, ticket: UiFrameTicket) -> Result<UiFrame, Error> {
    SOURCE.access(owner, |book| {
        let pending = take(&mut book.policy.frame, owner, ticket.id)?;
        book.validate(owner, &pending.focus)?;
        let frame = match pending.capture.try_take() {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                book.policy.frame = Some(pending);
                return Err(Error::Busy);
            }
            Err(_) => return Err(Error::Unavailable),
        };
        let plan = crate::player::LAUNCH
            .get()
            .and_then(Option::as_ref)
            .ok_or(Error::Unavailable)?;
        verify_source(&plan.exe, &plan.session, frame.vulkan, frame.session)?;
        let r = pending.region;
        Ok(UiFrame {
            info: UiFrameInfo {
                ticket: ticket.id,
                session: frame.session.to_be_bytes(),
                generation: frame.generation,
                frame: frame.frame,
                width: frame.width,
                height: frame.height,
                format: frame.format,
                vulkan: frame.vulkan.into(),
                qpc_100ns: frame.qpc_100ns,
                submit_us: frame.submit_us,
                readback_us: frame.readback_us,
                copy_us: frame.copy_us,
                x: r.x,
                y: r.y,
                region_width: r.width,
                region_height: r.height,
            },
            pixels: frame.pixels,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_rechecks_renderer_and_full_launch_session() {
        let session = "0102030405060708090a0b0c0d0e0f10";
        let id = 0x0102030405060708090a0b0c0d0e0f10;
        for (exe, vk) in [("BG3.exe", true), ("bg3_dx11.exe", false)] {
            let path = Path::new(exe);
            assert_eq!(verify_source(path, session, vk, id), Ok(()));
            assert_eq!(verify_source(path, session, !vk, id), Err(Error::Stale));
            for other in [id ^ 1, id ^ (1 << 127), id.swap_bytes()] {
                assert_eq!(verify_source(path, session, vk, other), Err(Error::Stale));
            }
        }
    }
}
