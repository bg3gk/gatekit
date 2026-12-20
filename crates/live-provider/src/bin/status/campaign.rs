use super::{
    Decoder, Observation, Result, Trial, compare_checked, decode_checkpoint, digest, locked,
    marker_decisions, policy, session,
};
use gatekit_live_provider::frame_files::lock_frame;
use gatekit_live_provider::review::{
    campaign::{ENTITY, PAK, TEMPLATE},
    frame::Frame,
};
use std::{fmt::Write, fs, path::Path};

fn check(marker: &[&Observation], scout: &[&Observation]) -> Result<()> {
    if marker.len() != 5
        || scout.len() != 5
        || marker
            .iter()
            .chain(scout)
            .any(|o| o.entity != ENTITY || o.level != "TUT_Avernus_C")
    {
        return Err("Unexpected campaign checkpoint count, level or actor".into());
    }
    if marker[0].handle.is_some()
        || marker[2].handle.is_some()
        || scout[0].handle.is_some()
        || scout[4].handle.is_some()
    {
        return Err("Expected absent marker or Scout policy at checked transition".into());
    }
    let own = policy::owned(marker[1], "Shout_GateKitPolicyScout")?;
    policy::remaining(marker[1], 12.0)?;
    let policy = policy::owned(scout[1], "Shout_GateKitPolicyScout")?;
    for s in &scout[2..4] {
        if policy::owned(s, "Shout_GateKitPolicyScout")? != policy {
            return Err("Scout policy handle changed during replacement".into());
        }
    }
    let other = policy::owned(marker[3], "Shout_GateKitOtherWriter")?;
    if own == other
        || policy::owned(marker[4], "Shout_GateKitOtherWriter")? != other
        || policy::remaining(marker[4], 60.0)? > policy::remaining(marker[3], 60.0)?
    {
        return Err("Release changed independent marker identity or extended its duration".into());
    }
    Ok(())
}

fn check_capture(
    frame: &Frame,
    session: &str,
    renderer: &str,
    build: &str,
    pid: u32,
    start: u128,
    end: u128,
) -> Result<()> {
    if frame.session != session
        || frame.renderer != renderer
        || frame.build != build
        || frame.pid != pid
        || !(start..=end).contains(&frame.timestamp)
    {
        return Err("Campaign frame disagrees with recorded game process".into());
    }
    Ok(())
}

pub(super) fn review(
    profile: &Path,
    session: &str,
    tools: &Path,
    pak: &Path,
    frames: [&str; 5],
    dirs: &[String],
) -> Result<()> {
    let review = super::modules::ReviewProfile::open(profile)?;
    let profile = &review.view;
    let root = profile.join("GateKit");
    let record = session::session_file(profile, session, "game")?;
    let trial = Trial::open(profile, session, &record)?;
    if digest(locked(pak)?)? != PAK {
        return Err("Expected the reviewed V2 policy PAK".into());
    }
    let db = &trial.db;
    let [tooltip, cast, clear, writer, release] = frames;
    let tooltip = db.reviewed_frame(tooltip)?;
    let cast = db.reviewed_frame(cast)?;
    let clear = db.reviewed_frame(clear)?;
    let writer = db.reviewed_frame(writer)?;
    let release = db.reviewed_frame(release)?;
    let _capture_files = [&tooltip, &cast, &clear, &writer, &release]
        .into_iter()
        .map(|f| lock_frame(profile, f))
        .collect::<Result<Vec<_>>>()?;
    let mut body = marker_decisions(&record)?;
    let decoder = Decoder::open(tools)?;
    let proofs = dirs
        .iter()
        .map(|d| decode_checkpoint(&decoder, Path::new(d), &root))
        .collect::<Result<Vec<_>>>()?;
    let frames = [&tooltip, &cast, &clear, &writer, &release];
    for ((dir, proof), frame) in dirs.iter().zip(&proofs).zip(frames) {
        let joined = trial.checkpoint(proof, Path::new(dir))?;
        check_capture(
            frame,
            session,
            trial.renderer,
            trial.build,
            joined.pid,
            joined.start,
            joined.end,
        )?;
        let path = Path::new(dir).join("Globals.lsx");
        let xml = fs::read_to_string(&path)?;
        if digest(xml.as_bytes())? != proof.globals_xml {
            return Err("Campaign owner evidence differs from fresh decode".into());
        }
        let owner = super::read_subject(&path, &xml, None, "GATEKIT_MARKER", true)?
            .ok_or("Missing campaign owner")?;
        if owner.entity != ENTITY || owner.level != "TUT_Avernus_C" {
            return Err("Saved owned actor differs from the reviewed Tav".into());
        }
    }
    let read = |status| compare_checked(dirs, TEMPLATE, status, Some(&proofs));
    let marker = read("GATEKIT_MARKER")?;
    let scout = read("GATEKIT_POLICY_SCOUT")?;
    for status in [
        "GATEKIT_POLICY_EQUAL",
        "GATEKIT_POLICY_OPPOSED",
        "GATEKIT_POLICY_QUIET",
    ] {
        if read(status)?.iter().any(|o| o.2.handle.is_some()) {
            return Err(format!("Unexpected active {status}").into());
        }
    }
    check(
        &marker.iter().map(|r| &r.2).collect::<Vec<_>>(),
        &scout.iter().map(|r| &r.2).collect::<Vec<_>>(),
    )?;
    if u128::from(marker[0].1) > tooltip.timestamp / 1_000_000_000
        || u128::from(marker[1].1) < cast.timestamp / 1_000_000_000
    {
        return Err("Campaign frames fall outside the initial Scout transition".into());
    }
    for (later, action) in [(2, &clear), (3, &writer), (4, &release)] {
        let second = action.timestamp / 1_000_000_000;
        if !(u128::from(marker[later - 1].1)..=u128::from(marker[later].1)).contains(&second) {
            return Err(
                "Campaign action frame falls outside the corresponding save interval".into(),
            );
        }
    }
    writeln!(
        body,
        "Pinned decoder {}\nFresh archive reads for template {TEMPLATE}, entity {ENTITY}",
        decoder.identity
    )?;
    for (((m, s), p), phase) in marker.iter().zip(&scout).zip(&proofs).zip([
        "baseline",
        "scout",
        "independent-clear",
        "independent-writer",
        "release",
    ]) {
        writeln!(
            body,
            "{phase}: archive {}, source LSFs {}/{}, decoded LSXs {}/{}, save time {}, session {}, game {}, marker {:?} source {:?} remaining {:?}, scout handle {:?}",
            p.archive,
            p.meta_lsf,
            p.globals_lsf,
            p.meta_xml,
            p.globals_xml,
            m.1,
            m.0.session,
            m.0.game,
            m.2.handle,
            m.2.source_spell,
            m.2.remaining,
            s.2.handle
        )?;
    }
    let archives: [&str; 5] = proofs
        .iter()
        .map(|p| p.archive.as_str())
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Expected five archives")?;
    let review = db.reviewed_campaign_release(frames, archives)?;
    println!("{body}\nOnly the selected saves, frames and compiled spells were compared.");
    match review {
        Some(action) => println!(
            "Recorded player action {} revision {} by {}",
            action.key, action.revision, action.reviewer
        ),
        None => println!("No matching current player-action review"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_must_match_the_selected_game_process() {
        let time = 1_795_836_430_123_456_789;
        let frame = Frame {
            key: "key".into(),
            session: "game".into(),
            renderer: "dx11".into(),
            build: "build".into(),
            digest: "hash".into(),
            source: "sample".into(),
            observed: "observed".into(),
            pid: 12,
            timestamp: time,
        };
        assert!(check_capture(&frame, "game", "dx11", "build", 12, time, time).is_ok());
        assert!(check_capture(&frame, "game", "dx11", "build", 13, time, time).is_err());
        assert!(check_capture(&frame, "game", "dx11", "build", 12, time + 1, time + 2).is_err());
        assert!(check_capture(&frame, "game", "vulkan", "build", 12, time, time).is_err());
    }

    fn sample(handle: Option<&str>, source: &str, seconds: &str) -> Observation {
        Observation {
            entity: ENTITY.into(),
            level: "TUT_Avernus_C".into(),
            handle: handle.map(str::to_owned),
            source_spell: Some(source.into()),
            status_source: Some(ENTITY.into()),
            lifetime: Some(seconds.into()),
            remaining: Some(seconds.into()),
            started: Some("True".into()),
        }
    }

    #[test]
    fn changed_actor_replaced_handle_and_stale_policy_are_rejected() {
        let absent = sample(None, "", "0");
        let own = sample(Some("marker-a"), "Shout_GateKitPolicyScout", "12");
        let scout = sample(Some("policy-a"), "Shout_GateKitPolicyScout", "60");
        let independent = sample(Some("marker-b"), "Shout_GateKitOtherWriter", "60");
        let different = sample(Some("marker-c"), "Shout_GateKitOtherWriter", "60");
        let normal = [&absent, &own, &absent, &independent, &independent];
        let policy = [&absent, &scout, &scout, &scout, &absent];
        assert!(check(&normal, &policy).is_ok());
        assert!(check(&[&absent, &own, &absent, &independent, &different], &policy).is_err());
        assert!(check(&normal, &[&absent, &scout, &scout, &scout, &scout]).is_err());
        let mut foreign = sample(None, "", "0");
        foreign.entity = "another-player".into();
        assert!(
            check(
                &[&foreign, &own, &absent, &independent, &independent],
                &policy
            )
            .is_err()
        );
    }
}
