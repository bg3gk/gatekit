//! Match a marker report to the exact eight selected archives.
use super::{Operation, Result, Reviews, Status, Target, body, campaign::PAK};
use sha2::{Digest, Sha256};

pub const PLAYER_MARKER_ACTION: &str = "bg3.player-action.astarion.basic-level-a.marker-policy-v2";
pub const MARKER_OBSERVATION: &str = "bg3.status.gatekit-marker.observation";

const SCOPE: &str = "Local single-player Basic_Level_A, Astarion c7c13742-bacd-460a-8f65-f864fe41f255, player selection of compiled V2 policy spells. Release preserves an intervening OtherWriter marker.";
// Independent input reviews are limited to these exact eight-archive runs.
const REVIEWS: &[(&str, &str, &str)] = &[
    (
        "dx11",
        "6fa3cd43e1ade63c49d7ab9d82231f6e60ff5fc906db62c1be76cd926f37af00",
        "2990140421937a6955b08ed003308ffee71e75db0bb58be73faa443b56773181",
    ),
    (
        "vulkan",
        "e37dacd2fe5e9b781e44de7220266b9228f23f52c20f73099e9facb2e62ecda0",
        "20558355603051b891821de4c7746e60470d015a472d744fa038e70fd078c4a6",
    ),
];

pub struct Action<'a> {
    pub key: &'a str,
    pub revision: i64,
    pub reviewer: &'a str,
    pub(super) source: &'a str,
    pub(super) original_key: &'a str,
    pub(super) body: &'a str,
}

impl Reviews {
    pub(super) fn reviewed_action(
        &self,
        subject: &str,
        renderer: &str,
        build: &str,
        prefix: &str,
        scope: &str,
    ) -> Result<Option<Action<'_>>> {
        let Some(action) = self.package_review(subject, Operation::Action, renderer, build, PAK)?
        else {
            return Ok(None);
        };
        if action.status != Status::Verified {
            return Ok(None);
        }
        let obs = action.observation;
        let record = body(obs)?;
        let hash = format!("{:x}", Sha256::digest(record));
        if obs.key != format!("{prefix}-{hash}")
            || hash != obs.source_sha256
            || obs.scope != scope
            || obs.summary != record
        {
            return Err("Conflicting action receipt and observation".into());
        }
        Ok(Some(Action {
            key: &obs.key,
            revision: action.version.revision,
            reviewer: &action.version.finding.author,
            source: &obs.source,
            original_key: &obs.source_key,
            body: record,
        }))
    }

    pub fn reviewed_player_marker(
        &self,
        renderer: &str,
        build: &str,
        session: &str,
        archives: &[&str],
    ) -> Result<Option<Action<'_>>> {
        let Some((_, _, hash)) = REVIEWS
            .iter()
            .find(|(r, b, _)| (*r, *b) == (renderer, build))
        else {
            return Ok(None);
        };
        if archives.len() != 8 {
            return Ok(None);
        }
        let source = format!("marker-policy-v1-{hash}");
        let target = Target {
            renderer: renderer.into(),
            executable: build.into(),
            module: build.into(),
            package: false,
        };
        let Some(head) = self
            .snapshot
            .current(MARKER_OBSERVATION, &target, Operation::Read)
        else {
            return Ok(None);
        };
        if head.status != Status::Verified
            || head.observation.key != source
            || head.observation.source != session
        {
            return Ok(None);
        }
        let (obs, record) = self
            .sample(MARKER_OBSERVATION, &source, renderer, build)?
            .ok_or("Missing verified marker observation")?;
        if obs.source_sha256 != *hash
            || format!("{:x}", Sha256::digest(record)) != *hash
            || record != obs.summary
        {
            return Err("Inconsistent marker receipt".into());
        }
        if !matches_archives(record, archives) {
            return Ok(None);
        }
        let Some(action) = self.reviewed_action(
            PLAYER_MARKER_ACTION,
            renderer,
            build,
            "player-marker-action-v1",
            SCOPE,
        )?
        else {
            return Ok(None);
        };
        if action.source != source || action.original_key != PLAYER_MARKER_ACTION {
            return Err("Mismatched player marker".into());
        }
        Ok(Some(action))
    }
}
fn matches_archives(body: &str, archives: &[&str]) -> bool {
    let rows = body.lines().filter_map(|line| {
        let (phase, archive) = line.split_once(": archive ")?;
        Some((phase, archive.split_once(", ")?.0))
    });
    let phases = [
        "baseline",
        "equal",
        "opposed",
        "scout",
        "quiet",
        "other_clear",
        "other_writer",
        "release",
    ];
    archives.len() == phases.len() && rows.eq(phases.into_iter().zip(archives.iter().copied()))
}

#[cfg(test)]
#[test]
fn every_phase_needs_its_own_ordered_archive() {
    let body = "baseline: archive a, x\nequal: archive b, x\nopposed: archive c, x\nscout: archive d, x\nquiet: archive e, x\nother_clear: archive f, x\nother_writer: archive g, x\nrelease: archive h, x";
    let archives = ["a", "b", "c", "d", "e", "f", "g", "h"];
    assert!(matches_archives(body, &archives));
    assert!(!matches_archives(body, &archives[..7]));
    assert!(!matches_archives(
        &body.replace("other_writer", "other_clear"),
        &archives
    ));
    assert!(!matches_archives(
        &body.replace("archive d", "archive c"),
        &archives
    ));
    assert!(!matches_archives(
        &format!("{body}\nrelease: archive h, x"),
        &archives
    ));
}
