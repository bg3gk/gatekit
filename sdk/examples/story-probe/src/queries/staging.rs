//! Read-only placement and control checks. The provider never moves the
//! host or creates an actor, even if a query returns a usable position.
use super::*;
use crate::{
    actors::LAEZEL,
    observations::VALID_POSITION,
    scene::{GUIDE_ENTRY, OFFSET, RADIUS},
};
use std::hash::BuildHasher;

pub(super) fn position(nodes: &[Node]) -> Result<[f32; 3]> {
    if nodes.len() != 3 {
        return Err("invalid coordinate count");
    }
    let result = std::array::from_fn(|i| f32::from_bits(nodes[i].value as u32));
    if !result.iter().all(|v| v.is_finite()) {
        return Err("invalid coordinates");
    }
    Ok(result)
}

pub(super) fn find(methods: &Methods, source: [f32; 3], host: &CStr) -> Result<[f32; 3]> {
    use Input::{Integer, Real, Text};
    let [x, y, z] = source;
    let mut args = Arguments::new(methods);
    let result = args.invoke(
        methods.query,
        VALID_POSITION.handle(),
        VALID_POSITION.types(),
        &[
            Real(x),
            Real(y),
            Real(z),
            Real(RADIUS),
            Text(host),
            Integer(1),
        ],
    )?;
    position(&result[6..])
}

pub(super) fn sample(
    probe: &Probe,
    scope: Scope,
    generation: u64,
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    host: &CStr,
    report: &Value,
) -> Value {
    let mut out =
        json!({"completed":false,"radius":RADIUS,"avoid_danger":1,"generation":generation});
    let attempt = (|| {
        let mapped = probe
            .state
            .lock()
            .map_err(|_| "unavailable story mappings")?
            .active
            .as_ref()
            .is_some_and(|active| {
                active.current(generation, probe.owners.hash_one(scope.owner))
                    && active.thread == thread()
                    && active.table.staging()
            });
        if !mapped {
            return Err("unverified staging queries");
        }
        let mut flag = |op: Read, inputs: &[&CStr]| {
            out["step"] = json!(op.name());
            current()?;
            let value = Arguments::new(methods)
                .read(op, inputs)?
                .last()
                .ok_or("missing flag")?
                .value as i32;
            current()?;
            if !matches!(value, 0 | 1) {
                return Err("invalid player flag");
            }
            out[op.name()] = json!(value);
            Ok(value)
        };
        if flag(Read::Controlled, &[host])? != 1 {
            return Err("host not controlled");
        }
        let peer = &report["dialogue"]["actors"][1];
        if peer["global"] == LAEZEL
            && peer["error"].is_null()
            && peer["IsOnStage"] == 1
            && peer["GetRegion"] == report["GetRegion"]
        {
            let id = CString::new(LAEZEL).map_err(|_| "invalid peer")?;
            flag(Read::InParty, &[&id, host])?;
            out["peer"] = json!(LAEZEL);
        }
        let tutorial = report["GetRegion"] == "TUT_Avernus_C";
        let anchor = if tutorial { GUIDE_ENTRY } else { guid(host)? };
        out["anchor"] = json!(anchor);
        let id = CString::new(anchor).map_err(|_| "invalid anchor")?;
        out["step"] = json!(Read::Position.name());
        current()?;
        let at = position(&Arguments::new(methods).read(Read::Position, &[&id])?[1..])?;
        current()?;
        out["position"] = json!(at);
        let source = if tutorial {
            at
        } else {
            std::array::from_fn(|i| at[i] + OFFSET[i])
        };
        out["source"] = json!(source);
        out["step"] = json!("FindValidPosition");
        current()?;
        let valid = find(methods, source, host)?;
        current()?;
        out["valid"] = json!(valid);
        let distance = (valid[0] - source[0]).hypot(valid[2] - source[2]);
        out["horizontal_distance"] = json!(distance);
        if !distance.is_finite() || distance > RADIUS {
            return Err("outside search radius");
        }
        Ok(())
    })();
    match attempt {
        Ok(()) => out["completed"] = json!(true),
        Err(e) => out["error"] = json!(e),
    }
    out
}

#[cfg(test)]
mod tests;
