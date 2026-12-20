use super::{
    ASTARION, CheckpointProof, Observation, Result, SaveScope, compare_checked, digest, locked,
};
use std::{fmt::Write as _, path::Path};

// The reviewed compiler output. Different spell declarations require a separate review.
const V1: &str = "5d3344652719fad172b59dcf3ad936239dc0e8ca798fa024db85525be3ae9b44";
const V2: &str = "1722163df630e7064b4398a240c70104c27a59f277f832e1a97210354b0a5238";
const POLICIES: [(&str, &str); 4] = [
    ("GATEKIT_POLICY_EQUAL", "Shout_GateKitPolicyEqual"),
    ("GATEKIT_POLICY_OPPOSED", "Shout_GateKitPolicyOpposed"),
    ("GATEKIT_POLICY_SCOUT", "Shout_GateKitPolicyScout"),
    ("GATEKIT_POLICY_QUIET", "Shout_GateKitPolicyQuiet"),
];

pub(super) fn owned<'a>(observation: &'a Observation, spell: &str) -> Result<&'a str> {
    if observation.started.as_deref() != Some("True")
        || observation.source_spell.as_deref() != Some(spell)
        || observation.status_source.as_deref() != Some(&observation.entity)
    {
        return Err(format!("Expected started self-sourced effect from {spell}").into());
    }
    observation
        .handle
        .as_deref()
        .ok_or_else(|| format!("Missing saved instance from {spell}").into())
}

pub(super) fn remaining(observation: &Observation, lifetime: f64) -> Result<f64> {
    let total: f64 = observation
        .lifetime
        .as_deref()
        .ok_or("Missing lifetime")?
        .parse()?;
    let left: f64 = observation
        .remaining
        .as_deref()
        .ok_or("Missing remaining duration")?
        .parse()?;
    if total != lifetime || !(0.0 < left && left <= total) {
        return Err("Effect lifetime differs from the reviewed spell".into());
    }
    Ok(left)
}

fn check_marker_chain(marker: &[&Observation], replaced: usize, cleared: bool) -> Result<()> {
    if marker[..3].iter().any(|m| m.handle.is_some()) {
        return Err("Unexpected marker before Scout".into());
    }
    let first = owned(marker[3], "Shout_GateKitPolicyScout")?;
    let mut last = remaining(marker[3], 12.0)?;
    let prior = replaced - usize::from(cleared);
    for m in &marker[4..prior] {
        let now = remaining(m, 12.0)?;
        if owned(m, "Shout_GateKitPolicyScout")? != first || now > last {
            return Err("Scout marker changed before the replacement test".into());
        }
        last = now;
    }
    if cleared && marker[prior].handle.is_some() {
        return Err("Independent clear did not leave the marker absent".into());
    }
    let other = owned(marker[replaced], "Shout_GateKitOtherWriter")?;
    let after = owned(marker[replaced + 1], "Shout_GateKitOtherWriter")?;
    if first == other
        || other != after
        || remaining(marker[replaced + 1], 60.0)? > remaining(marker[replaced], 60.0)?
    {
        return Err("Missing distinct replacement or unchanged replacement through release".into());
    }
    Ok(())
}

pub(super) fn verify(
    pak: &Path,
    dirs: &[String],
    proofs: &[CheckpointProof],
    marker: &[(SaveScope, u64, Observation)],
    body: &mut String,
) -> Result<Vec<&'static str>> {
    let pak_hash = digest(locked(pak)?)?;
    let separate_clear = match pak_hash.as_str() {
        V1 => false,
        V2 => true,
        _ => return Err("Unreviewed policy PAK digest".into()),
    };
    let minimum = 6 + usize::from(separate_clear);
    if dirs.len() != minimum && dirs.len() != minimum + 1 {
        return Err("Wrong checkpoint count for this policy PAK".into());
    }
    let mut phases = vec!["baseline", "equal", "opposed", "scout"];
    let mut expected = vec![None, Some(0), Some(1), Some(2)];
    if dirs.len() == minimum + 1 {
        phases.push("quiet");
        expected.push(Some(3));
    }
    if separate_clear {
        phases.push("other_clear");
        expected.push(*expected.last().unwrap());
    }
    let replaced = phases.len();
    phases.extend(["other_writer", "release"]);
    expected.extend([expected[replaced - 1], None]);
    if dirs.len() != phases.len() || marker.len() != phases.len() {
        return Err("Wrong policy trial length".into());
    }
    check_marker_chain(
        &marker.iter().map(|row| &row.2).collect::<Vec<_>>(),
        replaced,
        separate_clear,
    )?;
    writeln!(
        body,
        "Compiled policy PAK SHA-256 {pak_hash}. Player casts the compiled native spells. Policy observations follow."
    )?;
    for (index, (status, spell)) in POLICIES.iter().enumerate() {
        let rows = compare_checked(dirs, ASTARION, status, Some(proofs))?;
        for (phase, ((_, _, observation), active)) in phases.iter().zip(rows.iter().zip(&expected))
        {
            if *active == Some(index) {
                let id = owned(observation, spell)?;
                writeln!(
                    body,
                    "{phase}: {status} {id} from {spell} on {}",
                    observation.entity
                )?;
            } else {
                if observation.handle.is_some() {
                    return Err(format!("Unexpected policy {status} at {phase}").into());
                }
                writeln!(body, "{phase}: {status} absent")?;
            }
        }
        if rows[replaced].2.handle != rows[replaced - 1].2.handle
            || (separate_clear && rows[replaced - 1].2.handle != rows[replaced - 2].2.handle)
        {
            return Err("Policy changed during the independent marker replacement".into());
        }
    }
    Ok(phases)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(handle: Option<&str>, spell: &str, lifetime: &str) -> Observation {
        Observation {
            entity: "target".into(),
            level: "level".into(),
            status_source: Some("target".into()),
            handle: handle.map(str::to_owned),
            source_spell: Some(spell.into()),
            remaining: Some(lifetime.into()),
            lifetime: Some(lifetime.into()),
            started: Some("True".into()),
        }
    }
    #[test]
    fn release_preserves_the_replacement_identity_and_cannot_extend_its_life() {
        let none = sample(None, "", "");
        let own = sample(Some("first"), "Shout_GateKitPolicyScout", "12");
        let other = sample(Some("second"), "Shout_GateKitOtherWriter", "60");
        let mut after = sample(Some("second"), "Shout_GateKitOtherWriter", "60");
        after.remaining = Some("40".into());
        assert!(check_marker_chain(&[&none, &none, &none, &own, &other, &after], 4, false).is_ok());
        assert!(
            check_marker_chain(&[&none, &none, &none, &own, &none, &other, &after], 5, true)
                .is_ok()
        );
        assert!(
            check_marker_chain(&[&none, &none, &none, &own, &own, &other, &after], 5, true)
                .is_err()
        );
        assert!(
            check_marker_chain(&[&none, &none, &none, &own, &after, &other], 4, false).is_err()
        );
        after.handle = Some("third".into());
        assert!(
            check_marker_chain(&[&none, &none, &none, &own, &other, &after], 4, false).is_err()
        );
        after.handle = Some("second".into());
        after.source_spell = own.source_spell.clone();
        assert!(
            check_marker_chain(&[&none, &none, &none, &own, &other, &after], 4, false).is_err()
        );
    }
}
