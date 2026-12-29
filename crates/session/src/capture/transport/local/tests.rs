use super::*;
use crate::capture::transport::{Lease, Publisher, test_pair};
use serde_json::json;

fn active() -> io::Result<Publisher> {
    let (publisher, _) = test_pair()?;
    assert!(publisher.claim(3, 1).is_none());
    Ok(publisher)
}

fn vk() -> Value {
    json!({"source":"Vulkan swapchain","format":44,"space":0,"submit_us":15})
}

fn dx() -> Value {
    json!({"source":"DXGI swapchain","format":24,"space":0,"submit_us":22})
}

#[test]
fn vulkan_crops_top_down_bgra_once_after_request() -> io::Result<()> {
    let publisher = active()?;
    let running = publisher.presentation();
    let ticket = post(publisher.channel.clone(), true, [1, 0, 2, 2])?;
    assert!(running.claim(3, 2, [3, 2]).is_none());
    assert!(ticket.try_take()?.is_none());
    let entry = publisher.presentation();
    assert!(entry.requested());
    let transfer = entry.claim(3, 3, [3, 2]).unwrap();
    let source = [
        9, 9, 9, 9, 3, 2, 1, 0, 6, 5, 4, 255, 9, 9, 9, 9, 9, 8, 7, 0, 12, 11, 10, 255,
    ];
    transfer.finish(vk(), &source)?;
    let frame = ticket.try_take()?.unwrap();
    assert_eq!(frame.session, 0x0123456789abcdef0123456789abcdef);
    assert_eq!((frame.generation, frame.frame), (3, 3));
    assert_eq!((frame.width, frame.height), (3, 2));
    assert!(frame.vulkan && frame.qpc_100ns != 0);
    assert_eq!((frame.format, frame.submit_us), (44, 15));
    assert_eq!(frame.pixels, (1..=12).collect::<Vec<_>>());
    assert!(ticket.try_take().is_err());
    assert!(!publisher.presentation().requested());
    Ok(())
}

#[test]
fn dxgi_sdr_crop_skips_pitch_and_rounds_ten_bit_channels() -> io::Result<()> {
    let publisher = active()?;
    let ticket = post(publisher.channel.clone(), false, [1, 1, 1, 2])?;
    let transfer = publisher.presentation().claim(3, 2, [2, 3]).unwrap();
    let data: [u32; 9] = [
        0,
        0,
        0,
        0,
        1023 | 512 << 10,
        u32::MAX,
        0,
        511 << 10 | 1023 << 20 | 3 << 30,
        u32::MAX,
    ];
    // Each mapped row contains two pixels followed by a padding word.
    unsafe {
        transfer.finish_pitched(dx(), data.as_ptr().cast(), 12)?;
    }
    let frame = ticket.try_take()?.unwrap();
    assert!(!frame.vulkan);
    assert_eq!((frame.format, frame.submit_us), (24, 22));
    assert_eq!(frame.pixels, [255, 128, 0, 0, 127, 255]);
    Ok(())
}

#[test]
fn replacement_cannot_use_cancelled_entry_or_late_copy() -> io::Result<()> {
    let publisher = active()?;
    let submit = || post(publisher.channel.clone(), true, [0, 0, 1, 1]);
    let first = submit()?;
    assert!(matches!(submit(), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
    let running = publisher.presentation();
    drop(first);
    let second = submit()?;
    assert!(running.claim(3, 2, [1, 1]).is_none());
    let delayed = publisher.presentation().claim(3, 3, [1, 1]).unwrap();
    drop(second);
    let third = submit()?;
    assert!(delayed.finish(vk(), &[42; 4]).is_err());
    assert!(third.try_take()?.is_none());
    let current = publisher.presentation().claim(3, 4, [1, 1]).unwrap();
    current.finish(vk(), &[0; 4])?;
    let black = third.try_take()?.unwrap();
    assert_eq!(black.frame, 4);
    assert_eq!(black.pixels, [0; 3]);
    Ok(())
}

#[test]
fn uncollected_or_abandoned_request_expires_without_reusing_pixels() -> io::Result<()> {
    let publisher = active()?;
    let submit = || post(publisher.channel.clone(), true, [0, 0, 1, 1]);
    let mut first = submit()?;
    publisher
        .presentation()
        .claim(3, 2, [1, 1])
        .unwrap()
        .finish(vk(), &[3; 4])?;
    first.started -= RESPONSE_LIMIT;
    assert!(first.expired());
    assert!(first.try_take().is_err());
    let mut cancelled = submit()?;
    cancelled.started -= RESPONSE_LIMIT;
    assert!(cancelled.expired());
    drop(cancelled);
    assert!(!publisher.presentation().requested());
    assert!(publisher.channel.local.job.try_lock().unwrap().is_none());
    let next = submit()?;
    assert!(next.try_take()?.is_none());
    Ok(())
}

#[test]
fn failed_or_retired_surface_cannot_return_pixels() -> io::Result<()> {
    let publisher = active()?;
    let submit = || post(publisher.channel.clone(), true, [0, 0, 1, 1]);
    let claim = |frame| publisher.presentation().claim(3, frame, [1, 1]).unwrap();
    let failed = submit()?;
    drop(claim(2));
    assert!(failed.try_take().is_err());
    let complete = submit()?;
    claim(3).finish(vk(), &[17; 4])?;
    let delayed = submit()?;
    let retired = claim(4);
    let pending = submit()?;
    publisher.withdraw(3);
    assert!(submit().is_err());
    assert!(complete.try_take().is_err());
    assert!(retired.finish(vk(), &[17; 4]).is_err());
    assert!(delayed.try_take().is_err());
    assert!(publisher.presentation().claim(4, 5, [1, 1]).is_none());
    assert!(pending.try_take().is_err());
    Ok(())
}

#[test]
fn reject_foreign_format_hdr_bad_geometry_and_payload() -> io::Result<()> {
    let publisher = active()?;
    let submit = |rect| post(publisher.channel.clone(), false, rect);
    for rect in [
        [0, 0, 0, 1],
        [0, 0, 1, 0],
        [u32::MAX, 0, 1, 1],
        [0, 0, 128, 128],
    ] {
        assert!(submit(rect).is_err());
    }
    let outside = submit([1, 0, 1, 1])?;
    assert!(publisher.presentation().claim(3, 2, [1, 1]).is_none());
    assert!(outside.try_take().is_err());
    let mut hdr = dx();
    hdr["space"] = json!(12);
    for (header, len) in [(vk(), 4), (hdr, 4), (dx(), 3)] {
        let ticket = submit([0, 0, 1, 1])?;
        let transfer = publisher.presentation().claim(3, 3, [1, 1]).unwrap();
        assert!(transfer.finish(header, &[0; 4][..len]).is_err());
        assert!(ticket.try_take().is_err());
    }
    Ok(())
}

#[test]
fn shared_capture_keeps_priority_without_consuming_local_request() -> io::Result<()> {
    let (publisher, receiver) = test_pair()?;
    assert!(publisher.claim(3, 1).is_none());
    let lease = Lease::acquire(&receiver.0, 0, 0)?;
    lease.request((1 << 32) | 1, 123);
    let ticket = post(publisher.channel.clone(), true, [0, 0, 1, 1])?;
    let shared = publisher.presentation().claim(3, 2, [1, 1]).unwrap();
    assert_eq!(shared.shared_index(), 0);
    shared.finish(vk(), &[42; 4])?;
    assert!(ticket.try_take()?.is_none());
    publisher
        .presentation()
        .claim(3, 3, [1, 1])
        .unwrap()
        .finish(vk(), &[12; 4])?;
    assert_eq!(ticket.try_take()?.unwrap().pixels, [12; 3]);
    Ok(())
}
