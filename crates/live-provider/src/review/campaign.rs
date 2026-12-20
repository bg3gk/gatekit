//! Match one campaign generation to its observed action and release.
use super::{Result, Reviews, frame::Frame, marker::Action, modules::HEADER};
use std::collections::BTreeSet;
pub const ACTION: &str = "bg3.player-action.tav.nautiloid.marker-policy-v2";
pub const TEMPLATE: &str = "f08563b3-748d-4783-837b-b8620bc60b22";
pub const ENTITY: &str = "a6174cc7-844f-87fa-7c7e-f4eb2957dee0";
pub const PAK: &str = "1722163df630e7064b4398a240c70104c27a59f277f832e1a97210354b0a5238";
const SCOPE: &str = "Player-invoked V2 Scout and release in TUT_Avernus_C on custom Tav a6174cc7-844f-87fa-7c7e-f4eb2957dee0. Release preserves the intervening independent marker.";

fn invalid() -> Box<dyn std::error::Error> {
    "Inconsistent campaign observations".into()
}

fn validate_frames(frames: [&Frame; 5]) -> Result<()> {
    let [tooltip, cast, clear, writer, release] = frames;
    if frames.iter().zip(frames.iter().skip(1)).any(|(a, b)| {
        a.session != b.session
            || a.pid != b.pid
            || a.build != b.build
            || a.renderer != b.renderer
            || a.timestamp >= b.timestamp
    }) || !tooltip.observed.contains("Quiet Marker and Scout Marker")
        || !cast.observed.contains("Tav uses Prefer Scout Marker")
        || !clear
            .observed
            .ends_with("Tav uses Independent marker removal.")
        || !writer
            .observed
            .ends_with("Tav uses Independent marker writer.")
        || !release
            .observed
            .ends_with("Tav uses Release marker policy.")
    {
        return Err(invalid());
    }
    Ok(())
}

impl Reviews {
    /// Match all five frames and archives. A partial review on this
    /// binding cannot establish the player's release or its outcome.
    pub fn reviewed_campaign_release(
        &self,
        frames: [&Frame; 5],
        archives: [&str; 5],
    ) -> Result<Option<Action<'_>>> {
        validate_frames(frames)?;
        if archives.iter().collect::<BTreeSet<_>>().len() != 5 {
            return Err(invalid());
        }
        for f in frames {
            if self.reviewed_frame(&f.key)? != *f {
                return Err(invalid());
            }
        }
        let [tooltip, cast, clear, writer, release] = frames;
        let Some(action) = self.reviewed_action(
            ACTION,
            &cast.renderer,
            &cast.build,
            "campaign-marker-v1",
            SCOPE,
        )?
        else {
            return Ok(None);
        };
        if action.source != cast.key {
            return Ok(None);
        }
        let body = action.body;
        let expected = [
            SCOPE.to_owned(),
            format!("Actor template {TEMPLATE}"),
            format!("Session {}", cast.session),
            format!("Renderer {}", cast.renderer),
            format!("Image {}", cast.build),
            format!("Policy PAK {PAK}"),
            format!("Tooltip {}", tooltip.key),
            format!("Cast {}", cast.key),
            format!("Reviewer {}", action.reviewer),
        ];
        let mut lines = body.lines();
        for line in expected {
            if lines.next() != Some(line.as_str()) {
                return Ok(None);
            }
        }
        for step in [clear, writer, release] {
            let line = format!("Observed {} {}", step.key, step.observed);
            if lines.next() != Some(line.as_str()) {
                return Ok(None);
            }
        }
        for hash in archives {
            let key = format!("save-modules-v1-{}-{}-{hash}", cast.renderer, cast.build);
            if lines.next() != Some(format!("Module receipt {key}").as_str()) {
                return Ok(None);
            }
            let body = self
                .verified_save_modules(&cast.renderer, &cast.build, hash)?
                .ok_or_else(invalid)?;
            let (_, table) = body.split_once(HEADER).ok_or_else(invalid)?;
            if table
                .lines()
                .filter(|line| line.starts_with("8b264254-c193-47d5-ae34-c92cb18817e1\t"))
                .count()
                != 1
            {
                return Err(invalid());
            }
        }
        let phases = [
            "baseline",
            "scout",
            "independent-clear",
            "independent-writer",
            "release",
        ];
        let recorded = lines.filter_map(|line| {
            let (phase, rest) = line.split_once(": archive ")?;
            Some((phase, rest.split_once(", ")?.0))
        });
        if !recorded.eq(phases.into_iter().zip(archives)) {
            return Ok(None);
        }
        Ok(Some(action))
    }
}

#[cfg(test)]
mod tests {
    mod receipts;
    use super::*;

    const FRAMES: [&str; 5] = [
        "Quiet Marker and Scout Marker",
        "Tav uses Prefer Scout Marker.",
        "Tav uses Independent marker removal.",
        "Tav uses Independent marker writer.",
        "Tav uses Release marker policy.",
    ];
    #[test]
    fn review_is_bound_to_a_single_ordered_game_process() {
        let mut samples = std::array::from_fn::<_, 5, _>(|index| Frame {
            key: index.to_string(),
            session: "test".into(),
            renderer: "dx11".into(),
            build: "0".repeat(64),
            digest: "1".repeat(64),
            source: "fixture".into(),
            observed: FRAMES[index].into(),
            pid: 1,
            timestamp: 1_795_000_000_000_000_000 + index as u128,
        });
        assert!(validate_frames(samples.each_ref()).is_ok());
        samples[2].pid = 2;
        assert!(validate_frames(samples.each_ref()).is_err());
        samples[2].pid = 1;
        samples.swap(2, 3);
        assert!(validate_frames(samples.each_ref()).is_err());
        samples.swap(2, 3);
        samples[4].observed = "Release request".into();
        assert!(validate_frames(samples.each_ref()).is_err());
    }
}
