//! Copy the relevant Osiris arguments before forwarding the event.
//! Confirm the engine return code before scheduling a new observation.
use super::*;

pub(crate) struct Signal {
    target: Target,
    record: Value,
}

fn event(signature: Signature, args: usize) -> Result<Option<Value>> {
    let config = fixture()?;
    if signature.handle() == ENTER_TRIGGER.handle() {
        let values = dialogue::event_values(signature, args)?;
        let actor = guid(&text(&values[0])?)?.to_owned();
        let trigger = guid(&text(&values[1])?)?.to_owned();
        if actor != config["host"] || trigger != GUIDE_ENTRY {
            return Ok(None);
        }
        Ok(Some(
            json!({"event":signature.name(),"actor":actor,"trigger":trigger}),
        ))
    } else {
        let row = dialogue::dialog_event(signature, args)?;
        Ok((row["dialog"] == config["meeting"]).then_some(row))
    }
}

impl Gate {
    pub(crate) fn capture(
        &self,
        probe: &Probe,
        owner: usize,
        id: u32,
        args: usize,
    ) -> Option<Signal> {
        if id == UNLOADING.handle() {
            self.expire();
            return None;
        }
        if !self.listening.load(Ordering::Acquire) {
            return None;
        }
        let signature = [ENTER_TRIGGER, DIALOG_STARTED, DIALOG_JOINED, DIALOG_ENDED]
            .into_iter()
            .find(|s| s.handle() == id)?;
        let target = self.trial.lock().ok()?.target?;
        target.current(probe, owner).ok()?;
        let record = match event(signature, args) {
            Ok(record) => record?,
            Err(reason) => json!({"event":signature.name(),"error":reason}),
        };
        Some(Signal { target, record })
    }

    pub(crate) fn observe(&self, probe: &Probe, signal: Signal, code: i32) {
        let target = signal.target;
        let mut row = target.row("Signal");
        row["event_result"] = json!(code);
        row["signal"] = signal.record;
        let verify = code == 0
            && row["signal"]["error"].is_null()
            && row["signal"]["event"] != DIALOG_JOINED.name();
        let Ok(mut trial) = self.trial.lock() else {
            return;
        };
        if !matches!(trial.phase, Phase::Calling | Phase::Observing) || trial.observed >= 16 {
            return;
        }
        trial.observed += 1;
        let can_schedule = trial.phase == Phase::Observing;
        drop(trial);
        log(probe, target.ticket.mapping, row);
        if can_schedule && verify {
            self.pending.store(true, Ordering::Release);
        }
    }
}

#[test]
fn meeting_and_entered_trigger_require_the_right_actor_or_dialog() {
    let c = fixture().unwrap();
    let host = CString::new(c["host"].as_str().unwrap()).unwrap();
    let trigger = CString::new(GUIDE_ENTRY).unwrap();
    let dialog = CString::new(c["meeting"].as_str().unwrap()).unwrap();
    let mut nodes = [Node::default(); 4];
    let at = nodes.as_mut_ptr() as usize;
    for (i, tag) in DIALOG_JOINED.types().iter().enumerate() {
        let next = nodes.as_mut_ptr().wrapping_add(i + 1);
        nodes[i].next = if i == 3 { ptr::null_mut() } else { next };
        nodes[i].tag = u16::from(*tag);
        nodes[i].external = u8::from(*tag != 1);
    }
    nodes[0].value = dialog.as_ptr() as u64;
    nodes[1].value = 39;
    nodes[2].value = host.as_ptr() as u64;
    let joined = event(DIALOG_JOINED, at).unwrap().unwrap();
    assert_eq!(joined["actor"], c["host"]);
    assert_eq!(joined["instance"], 39);
    nodes[0].value = host.as_ptr() as u64;
    assert!(event(DIALOG_JOINED, at).unwrap().is_none());
    assert!(event(ENTER_TRIGGER, at).is_err());
    nodes[0].tag = 6;
    nodes[1].next = ptr::null_mut();
    nodes[1].tag = 8;
    nodes[1].external = 1;
    nodes[1].value = trigger.as_ptr() as u64;
    assert_eq!(
        event(ENTER_TRIGGER, at).unwrap().unwrap()["actor"],
        c["host"]
    );
    nodes[1].value = host.as_ptr() as u64;
    assert!(event(ENTER_TRIGGER, at).unwrap().is_none());
    std::hint::black_box(nodes);
}
