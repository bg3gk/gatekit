//! A single temporary character in the isolated Basic Level copy.
//! Keep only the resulting UUID for a read-only absence check on reload.
use super::*;
use crate::{
    observations::{CREATE, ENTERED, MARKER, UNLOADING},
    scene::{OFFSET, RADIUS},
    spawn::{FINISHED, TEMPLATE},
};
use std::{
    hash::BuildHasher,
    sync::{Mutex, atomic::AtomicBool},
};
mod driver;
#[cfg(feature = "paired-daggers")]
mod pair;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Ready,
    Creating,
    Waiting,
    Verifying,
    #[cfg(feature = "paired-daggers")]
    Gear(pair::Step),
    Complete,
    Retired,
}

#[derive(Debug, Clone)]
struct Trial {
    phase: Phase,
    stamp: u64,
    host: String,
    region: String,
    point: [f32; 3],
    instance: Option<String>,
    entered: Option<String>,
    finished: Option<String>,
    #[cfg(feature = "paired-daggers")]
    daggers: pair::Daggers,
}

pub(crate) enum Event {
    Spawn(Signal),
    #[cfg(feature = "paired-daggers")]
    Gear(gear::Signal),
}

#[derive(Clone, Debug)]
pub(crate) struct Signal {
    instance: String,
    entry: bool,
}

impl Trial {
    fn arm(config: &Value, report: &Value, stamp: u64) -> Result<Self> {
        let host = inventory::baseline(config, report, |_| false)?;
        let target = &report["staging"];
        if target["completed"] != true
            || target["step"] != "FindValidPosition"
            || target["IsControlled"] != 1
            || target["anchor"] != host
            || target["position"] != report["GetPosition"]
            || target["radius"] != json!(RADIUS)
            || target["avoid_danger"] != 1
        {
            return Err("unconfirmed placement or ownership");
        }
        let position = xyz(&target["position"])?;
        let point = xyz(&target["valid"])?;
        check_point(position, point)?;
        Ok(Self {
            phase: Phase::Ready,
            stamp,
            host: host.into(),
            region: config["region"].as_str().ok_or("missing region")?.into(),
            point,
            instance: None,
            entered: None,
            finished: None,
            #[cfg(feature = "paired-daggers")]
            daggers: pair::Daggers::new(config)?,
        })
    }

    fn begin(&mut self) -> Option<Phase> {
        match self.phase {
            #[cfg(feature = "paired-daggers")]
            Phase::Gear(step) if step.runnable() => {}
            Phase::Ready => self.phase = Phase::Creating,
            Phase::Waiting
                if self.consistent()
                    && self.instance.is_some()
                    && self.entered.is_some()
                    && self.finished.is_some() =>
            {
                self.phase = Phase::Verifying
            }
            _ => return None,
        }
        Some(self.phase)
    }

    fn consistent(&self) -> bool {
        let mut seen = [&self.instance, &self.entered, &self.finished]
            .into_iter()
            .flatten();
        let first = seen.next();
        seen.all(|id| Some(id) == first)
    }

    fn created(&mut self, id: &str) -> Result<()> {
        if !matches!(self.phase, Phase::Creating | Phase::Retired)
            || id == self.host
            || id == TEMPLATE
            || self.instance.is_some()
        {
            return Err("unexpected created identity");
        }
        self.instance = Some(id.into());
        // A nested event may have retired the experiment during the call.
        // Preserve only the returned UUID for the next world's absence check.
        if self.phase == Phase::Retired {
            return Err("experiment retired during creation");
        }
        if !self.consistent() {
            return Err("event belongs to a different actor");
        }
        self.phase = Phase::Waiting;
        Ok(())
    }

    // Events can arrive while CreateAt owns the stack. Keep the two
    // observations independently and join them to the returned UUID.
    fn signal(&mut self, signal: &Signal) -> Result<bool> {
        if !matches!(self.phase, Phase::Creating | Phase::Waiting) {
            return Ok(false);
        }
        let slot = if signal.entry {
            &mut self.entered
        } else {
            &mut self.finished
        };
        if slot.as_ref() == Some(&signal.instance) {
            return Ok(false);
        }
        if slot.replace(signal.instance.clone()).is_some() || !self.consistent() {
            return Err("ambiguous actor event");
        }
        Ok(true)
    }
}

fn xyz(row: &Value) -> Result<[f32; 3]> {
    let point: [f32; 3] = std::array::from_fn(|i| row[i].as_f64().unwrap_or(f64::NAN) as f32);
    if row.as_array().is_none_or(|v| v.len() != 3) || !point.iter().all(|v| v.is_finite()) {
        return Err("invalid actor coordinates");
    }
    Ok(point)
}

fn offset(p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| p[i] + OFFSET[i])
}

fn check_point(host: [f32; 3], target: [f32; 3]) -> Result<()> {
    let [x, y, z] = offset(host);
    if (x - target[0]).hypot(z - target[2]) > RADIUS
        || (y - target[1]).abs() > RADIUS
        || host == target
    {
        return Err("unexpected placement");
    }
    Ok(())
}

fn create(methods: &Methods, point: [f32; 3]) -> Result<String> {
    use Input::{Integer, Real, Text};
    let template = CString::new(TEMPLATE).map_err(|_| "invalid template")?;
    let marker = CString::new(FINISHED).map_err(|_| "invalid marker")?;
    let [x, y, z] = point;
    let mut args = Arguments::new(methods);
    let result = args.invoke(
        methods.query,
        CREATE.handle(),
        CREATE.types(),
        &[
            Text(&template),
            Real(x),
            Real(y),
            Real(z),
            Integer(1),
            Integer(1),
            Text(&marker),
        ],
    )?;
    Ok(guid(&text(&result[7])?)?.to_owned())
}

fn signal(id: u32, mut args: usize, region: &str) -> Result<Option<Signal>> {
    let entry = id == ENTERED.handle();
    let signature = if entry { ENTERED } else { MARKER };
    let mut values = [Node::default(); 3];
    for (&ty, v) in signature.types().iter().zip(&mut values) {
        let raw = Local
            .read::<24>(args)
            .filter(|_| args.is_multiple_of(8))
            .ok_or("invalid actor event argument")?;
        if raw[16..19] != [ty, 0, 1] {
            return Err("unexpected actor event layout");
        }
        v.value = u64::from_le_bytes(raw[8..16].try_into().unwrap());
        args = usize::from_le_bytes(raw[..8].try_into().unwrap());
    }
    if args != 0 {
        return Err("unexpected actor event arity");
    }
    if entry {
        if guid(&text(&values[1])?)? != TEMPLATE
            || text(&values[2])?.to_bytes() != region.as_bytes()
        {
            return Ok(None);
        }
    } else if !text(&values[1]).is_ok_and(|s| s.to_bytes() == FINISHED.as_bytes()) {
        return Ok(None);
    }
    Ok(Some(Signal {
        instance: guid(&text(&values[0])?)?.to_owned(),
        entry,
    }))
}

#[derive(Default)]
pub(crate) struct Control {
    #[cfg(feature = "paired-daggers")]
    request: pair::Request,
    trial: Mutex<Option<Trial>>,
    issued: AtomicBool,
    runnable: AtomicBool,
    retired: AtomicBool,
}
