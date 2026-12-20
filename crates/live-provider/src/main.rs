//! Replay two proposals on a fixed visual observation.
//! A capture has no live ownership information. All attempts to dispatch are rejected.
use gatekit_host::{DispatchError, Host, Receipt, Sample, Visibility};
use gatekit_live_provider::review::Reviews;
use gatekit_live_provider::{frame_files::lock_frame, recording};
use std::{env, error::Error, path::Path};

const SUBJECT: &str = "ui.pause-menu.screen-observation";

struct ReviewedFrame(bool);
impl Visibility for ReviewedFrame {
    fn sample(&self) -> Sample {
        // The same immutable frame is returned throughout this replay.
        Sample {
            visible: self.0,
            revision: 0,
        }
    }
    fn compare_write(&mut self, _: Sample, _: bool) -> Result<Sample, DispatchError> {
        Err(DispatchError::Rejected(
            "Frame has no engine ownership revision; input withheld".into(),
        ))
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [profile, key, label] = args.as_slice() else {
        return Err("Expected PROFILE REVIEWED_FRAME_KEY menu|world".into());
    };
    let visible = match label.as_str() {
        "menu" => true,
        "world" => false,
        _ => return Err("Expected menu or world".into()),
    };
    let root = recording::view(Path::new(profile))?;
    let db = Reviews::open(&root)?;
    let frame = db.reviewed_frame(key)?;
    let _capture = lock_frame(&root, &frame)?;
    let game = recording::frame_session(&root, &frame)?;
    let created = recording::field(&game, "process_creation_filetime")?;
    let receipts = replay(ReviewedFrame(visible))?.map(|receipt| receipt.explain());
    if db.reviewed_frame(key)? != frame {
        return Err("Frame changed during replay".into());
    }
    println!(
        "Frame {key}\nSession {}\nRenderer {}\nPID {} created {created} FILETIME\nImage {}\nCapture {}\nObservation {}\nOperator label {label}\n{}",
        frame.session,
        frame.renderer,
        frame.pid,
        frame.build,
        frame.digest,
        frame.observed,
        receipts.join("\n")
    );
    Ok(())
}

fn replay(mut frame_sample: ReviewedFrame) -> Result<[Receipt; 4], String> {
    let mut host = Host::new(SUBJECT.into());
    let a = host.load("Keep world visible", false)?;
    host.load("Menu preference", false)?;
    let agreement = host.reconcile(&mut frame_sample, None);
    let b = host.load("Menu preference", true)?;
    let conflict = host.reconcile(&mut frame_sample, None);
    let preference = host.reconcile(&mut frame_sample, Some("Menu preference"));
    host.unload("Keep world visible", a);
    host.unload("Menu preference", b);
    let release = host.reconcile(&mut frame_sample, None);
    Ok([agreement, conflict, preference, release])
}

#[test]
fn replay_of_either_frame_cannot_mutate_the_observation() -> Result<(), String> {
    for visible in [false, true] {
        let receipts = replay(ReviewedFrame(visible))?;
        assert_eq!(
            receipts.each_ref().map(|r| r.decision),
            [Some(false), None, Some(true), None]
        );
        let mut rejected = false;
        for receipt in receipts {
            assert_eq!(receipt.before, ReviewedFrame(visible).sample());
            assert_eq!(receipt.before, receipt.observed);
            if let Some(result) = receipt.submission {
                assert!(matches!(result, Err(DispatchError::Rejected(_))));
                rejected = true;
            }
        }
        assert!(rejected);
    }
    Ok(())
}
