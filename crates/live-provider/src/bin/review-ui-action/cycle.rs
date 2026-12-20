use super::{Decoder, Result, digest, lock_frame, locked, panel, report_binding, verify_frames};
use gatekit_candlekeep::research::Operation;
use gatekit_live_provider::review::{DISCOVERY, Reviews, frame::Frame};
use std::{
    ffi::OsString,
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

fn check_sequence(frames: &[Frame; 6], staged: u128) -> Result<()> {
    let [baseline, hot, reopened, refreshed, cold, installed] = frames;
    let phases = [
        "Before staging,",
        "After staging,",
        "After reopening the manager,",
        "After the driver used the stock Refresh control,",
        "After cold startup",
        "In the same restarted process",
    ];
    if frames
        .iter()
        .zip(phases)
        .any(|(frame, phase)| !frame.observed.starts_with(phase))
        || [baseline, reopened, refreshed, installed]
            .iter()
            .any(|frame| !frame.observed.contains("empty mod list"))
        || !hot.observed.contains("no GateKit selection panel")
        || !cold.observed.contains("New package action observed")
    {
        return Err("Expected six reviewed stages of the Installed list and menu".into());
    }
    if baseline.renderer != "dx11"
        || !(baseline.timestamp < staged && staged < hot.timestamp)
        || frames.windows(2).any(|p| p[0].timestamp >= p[1].timestamp)
        || frames
            .iter()
            .any(|f| f.renderer != baseline.renderer || f.build != baseline.build)
        || frames[..4]
            .iter()
            .any(|f| f.session != baseline.session || f.pid != baseline.pid)
        || cold.session == baseline.session
        || cold.pid == baseline.pid
        || cold.session != installed.session
        || cold.pid != installed.pid
        || baseline.digest != reopened.digest
        || baseline.digest != refreshed.digest
    {
        return Err(
            "Expected one running session, a verified staging interval and a separate restart"
                .into(),
        );
    }
    Ok(())
}

pub(super) fn review(args: &[OsString]) -> Result<()> {
    let [
        profile,
        pak_path,
        tools,
        evidence_dir,
        stage_time,
        keys @ ..,
    ] = args
    else {
        return Err("Expected PROFILE PAK DIVINE_DIR EVIDENCE_DIR STAGE_UNIX_NS and six reviewed frame keys".into());
    };
    if keys.len() != 6 {
        return Err("Expected four hot and two cold frames".into());
    }
    let root = gatekit_live_provider::recording::view(Path::new(profile))?;
    let db = Reviews::open(&root)?;
    let frames = keys
        .iter()
        .map(|k| db.reviewed_frame(k.to_str().ok_or("Expected Unicode frame key")?))
        .collect::<Result<Vec<_>>>()?;
    let frames: [Frame; 6] = frames.try_into().map_err(|_| "Missing frame")?;
    let staged = stage_time.to_str().ok_or("Expected Unix ns")?.parse()?;
    check_sequence(&frames, staged)?;
    let _captures = frames
        .iter()
        .map(|f| lock_frame(&root, f))
        .collect::<Result<Vec<_>>>()?;
    let source = Path::new(pak_path).canonicalize()?;
    let archive = locked(&source)?;
    let pak = digest(&archive)?;
    let work = Path::new(evidence_dir).canonicalize()?.join(format!(
        "cycle-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&work)?;
    let decoder = Decoder::open(Path::new(tools))?;
    let page = work.join("MainMenu.xaml");
    decoder.extract(&source, "Mods/MainUI/GUI/Pages/MainMenu.xaml", &page)?;
    decoder.extract(
        &source,
        "Mods/GateKitSelectionProbe/meta.lsx",
        &work.join("meta.lsx"),
    )?;
    let page_hash = digest(locked(&page)?)?;
    if pak != "53102fd8e46f8c0db901addf5c103be1ef98e8ace0e65b1a280e07dbabb5b72a"
        || page_hash != "567bec607d4db3a79382b31da8c9ed7c180acacb7e5c80950030d914768e974d"
    {
        return Err("The archive or menu page differs from the scoped override trial".into());
    }
    panel::compare_markers(&frames[1], &frames[4])?;
    verify_frames(&db, frames.iter())?;
    let stage_ns = staged.to_string();
    report_binding(
        &db,
        DISCOVERY,
        Operation::Read,
        &frames[0],
        &pak,
        frames
            .iter()
            .map(|frame| frame.key.as_str())
            .chain([page_hash.as_str(), stage_ns.as_str()]),
    )?;
    println!(
        "PAK {pak}\nMainMenu.xaml {page_hash}\nStaged Unix ns {staged}\nMarker absent after staging, present after restart. Module selection and command delivery remain unverified."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_requires_distinct_sessions_around_a_precise_staging_time() {
        let time = 1_800_000_000_000_000_000u128;
        let mut frames = std::array::from_fn(|i| Frame {
            key: format!("frame-{i}"),
            session: format!("session-{}", i / 4),
            renderer: "dx11".into(),
            build: "sample".into(),
            digest: "menu".into(),
            source: String::new(),
            observed: [
                "Before staging, empty mod list",
                "After staging, no GateKit selection panel",
                "After reopening the manager, empty mod list",
                "After the driver used the stock Refresh control, empty mod list",
                "After cold startup New package action observed",
                "In the same restarted process empty mod list",
            ][i]
                .into(),
            pid: 1 + (i / 4) as u32,
            timestamp: time + 2 * i as u128,
        });
        check_sequence(&frames, time + 1).unwrap();
        assert!(check_sequence(&frames, time + 2).is_err());
        frames[2].digest.push('1');
        assert!(check_sequence(&frames, time + 1).is_err());
        frames[2].digest.pop();
        frames[4].observed.clear();
        assert!(check_sequence(&frames, time + 1).is_err());
        frames[4].observed = "After cold startup New package action observed".into();
        frames[4].pid = frames[0].pid;
        assert!(check_sequence(&frames, time + 1).is_err());
    }
}
