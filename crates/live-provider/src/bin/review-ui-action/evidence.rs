//! Correlate private captures with receipts without acquiring action authority.
use super::Result;
use gatekit_candlekeep::research::Operation;
use gatekit_live_provider::decoder::digest;
use gatekit_live_provider::review::{Reviews, body, frame::Frame};

pub(super) fn verify_frames<'a>(
    db: &Reviews,
    frames: impl IntoIterator<Item = &'a Frame>,
) -> Result<()> {
    for frame in frames {
        if db.reviewed_frame(&frame.key)? != *frame {
            return Err("Reviewed frame changed during comparison".into());
        }
        println!("Frame {} {}", frame.key, frame.observed);
    }
    Ok(())
}

/// A binding may cover several independent observations. Report whether its
/// head actually names the inputs selected for this comparison.
pub(super) fn report_binding<'a>(
    db: &Reviews,
    subject: &str,
    operation: Operation,
    frame: &Frame,
    pak: &'a str,
    inputs: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    println!(
        "Subject {subject}\nRenderer {}\nImage {}\nOperation {operation:?}",
        frame.renderer, frame.build
    );
    let Some(head) = db.package_review(subject, operation, &frame.renderer, &frame.build, pak)?
    else {
        println!("No review for this image and package");
        return Ok(());
    };
    let key = &head.observation.key;
    let body = body(head.observation)?;
    if head.observation.summary != body
        || digest(body.as_bytes())? != head.observation.source_sha256
        || key.rsplit_once('-').map(|(_, hash)| hash)
            != Some(head.observation.source_sha256.as_str())
    {
        return Err("Conflicting references or receipt digest".into());
    }
    let referenced = inputs
        .into_iter()
        .chain([pak])
        .all(|input| body.split_ascii_whitespace().any(|word| word == input));
    println!(
        "Recorded revision {} {:?} {}\nRecorded receipt lists the selected inputs: {referenced}",
        head.version.revision, head.status, key
    );
    Ok(())
}

pub(super) fn check_order(before: &Frame, after: &Frame) -> Result<()> {
    if before.session != after.session
        || before.pid != after.pid
        || before.renderer != after.renderer
        || before.build != after.build
        || before.timestamp >= after.timestamp
    {
        return Err("Expected ordered frames of one process image and session".into());
    }
    Ok(())
}

pub(super) fn check_pair(before: &Frame, after: &Frame) -> Result<()> {
    check_order(before, after)?;
    if before.digest == after.digest {
        return Err("The transition requires distinct captured images".into());
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn sample(i: u128, observed: &str) -> Frame {
    Frame {
        key: format!("frame-{i}"),
        session: "gatekit-run-1-2".into(),
        renderer: "dx11".into(),
        build: "3".repeat(64),
        digest: format!("{i:064x}"),
        source: String::new(),
        observed: observed.into(),
        pid: 4,
        timestamp: 1_800_000_000_000_000_000 + i,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_session_and_strict_order_are_required_even_when_pixels_can_repeat() {
        let first = sample(1, "first");
        let mut later = sample(2, "later");
        check_pair(&first, &later).unwrap();
        later.digest.clone_from(&first.digest);
        check_order(&first, &later).unwrap();
        assert!(check_pair(&first, &later).is_err());
        for field in ["pid", "session", "renderer", "build", "time"] {
            let mut later = sample(2, "later");
            match field {
                "pid" => later.pid += 1,
                "session" => later.session.push('1'),
                "renderer" => later.renderer = "vulkan".into(),
                "build" => later.build = "5".repeat(64),
                _ => later.timestamp = first.timestamp,
            }
            assert!(check_order(&first, &later).is_err());
        }
    }
}
