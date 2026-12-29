//! The inspector validates and queues input. Only the SDL side can deliver
//! a request. A completion acknowledges the adapter's reply. The caller
//! checks the observed gameplay outcome independently.
use crate::input::{Command, Pulse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::player) struct Request {
    pub player: u32,
    #[serde(default)]
    pub surface: String,
    #[serde(default)]
    pub generation: u64,
    pub action: Action,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
pub(in crate::player) enum Action {
    State,
    Attach,
    Detach,
    Submit { commands: Vec<Command>, frames: u16 },
    Mode { gamepad: Option<bool> },
    Release,
}

impl Request {
    fn validate(&self) -> Result<(), String> {
        if self.player > 1 && matches!(self.action, Action::Attach | Action::Detach) {
            return Err("Expected a controller player index of 0 or 1".into());
        }
        if !matches!(self.action, Action::State)
            && (self.surface.is_empty() || self.generation == 0)
            || self.surface.len() > 128
            || self.surface.chars().any(char::is_control)
        {
            return Err("Supply the observed input surface and its generation".into());
        }
        if let Action::Submit { commands, frames } = &self.action {
            if commands.is_empty() || commands.len() > 64 || !(1..=600).contains(frames) {
                return Err("Expected 1..64 commands and a lifetime of 1..600 frames".into());
            }
            for command in commands {
                command.validate()?;
                if let Command::Pulse(Pulse::Text(text)) = command
                    && (text.len() > 1024 || text.contains('\0'))
                {
                    return Err("Invalid text pulse".into());
                }
            }
        }
        Ok(())
    }
}

struct Work {
    ticket: String,
    request: Request,
    expires: Instant,
    notify: bool,
}

struct Dispatch {
    ticket: String,
    receipt: Arc<OnceLock<Value>>,
    notify: bool,
}

#[derive(Default)]
struct Queue {
    owner: Option<u64>,
    pending: VecDeque<Work>,
    dispatched: Option<Dispatch>,
    completed: VecDeque<(String, Value)>,
    notices: VecDeque<Value>,
    changed: bool,
    next: u64,
    used: bool,
    disconnect: bool,
}

impl Queue {
    fn switch(&mut self, owner: Option<u64>) {
        if self.owner != owner {
            self.owner = owner;
            self.pending.clear();
            self.completed.clear();
            self.notices.clear();
            self.dispatched = None;
            self.changed = false;
            self.disconnect |= std::mem::take(&mut self.used);
        }
    }
    fn enqueue(
        &mut self,
        request: Request,
        session: &str,
        age_ms: u32,
        notify: bool,
    ) -> Result<Value, String> {
        if self.pending.len() >= 32 {
            return Err("Input queue full".into());
        }
        if notify
            && self.notices.len()
                + self.pending.iter().filter(|w| w.notify).count()
                + usize::from(self.dispatched.as_ref().is_some_and(|d| d.notify))
                >= 64
        {
            return Err("Read pending input notices first".into());
        }
        self.next = self.next.checked_add(1).ok_or("Input tickets exhausted")?;
        let ticket = format!("{session}-input-{}", self.next);
        self.pending.push_back(Work {
            ticket: ticket.clone(),
            request,
            notify,
            expires: Instant::now() + Duration::from_millis(age_ms.into()),
        });
        Ok(json!({"ticket":ticket,"status":"queued"}))
    }
    fn result(&self, ticket: &str) -> Result<Value, String> {
        if let Some((_, value)) = self.completed.iter().find(|(id, _)| id == ticket) {
            Ok(value.clone())
        } else if self.dispatched.as_ref().is_some_and(|d| d.ticket == ticket) {
            Ok(json!({"ticket":ticket,"status":"dispatched"}))
        } else if self.pending.iter().any(|w| w.ticket == ticket) {
            Ok(json!({"ticket":ticket,"status":"queued"}))
        } else {
            Err("Unknown or expired input ticket".into())
        }
    }

    // The inspector owns the reply history. SDL only fills its private slot.
    fn collect(&mut self) {
        let Some(value) = self
            .dispatched
            .as_ref()
            .and_then(|d| d.receipt.get())
            .cloned()
        else {
            return;
        };
        let dispatch = self.dispatched.take().unwrap();
        if self.completed.len() == 64 {
            self.completed.pop_front();
        }
        if dispatch.notify {
            self.notices.push_back(value.clone());
            self.changed = true;
        }
        self.completed.push_back((dispatch.ticket, value));
    }
}

#[derive(Default)]
pub(super) struct Bridge(Mutex<Queue>);

impl Bridge {
    pub(super) fn ready(&self) -> bool {
        let mut queue = self.0.lock().unwrap();
        queue.collect();
        std::mem::take(&mut queue.changed)
    }

    pub(super) fn disconnect(&self) {
        self.0.lock().unwrap().switch(None);
    }

    pub(super) fn command(
        &self,
        mut value: Value,
        session: &str,
        owner: u64,
    ) -> Result<Value, String> {
        if matches!(value["op"].as_str(), Some("inputResult" | "inputNotice")) {
            let expected = if value["op"] == "inputResult" { 2 } else { 1 };
            if value
                .as_object()
                .is_none_or(|fields| fields.len() != expected)
            {
                return Err("Unexpected input receipt fields".into());
            }
            let mut queue = self.0.lock().unwrap();
            queue.switch(Some(owner));
            queue.collect();
            if value["op"] == "inputNotice" {
                return Ok(queue.notices.pop_front().unwrap_or(Value::Null));
            }
            let ticket = value["ticket"].as_str().ok_or("Missing input ticket")?;
            return queue.result(ticket);
        }
        let fields = value.as_object_mut().ok_or("Expected an input request")?;
        fields.remove("op");
        let notify = fields
            .remove("notify")
            .map(serde_json::from_value::<bool>)
            .transpose()
            .map_err(|e| e.to_string())?
            .unwrap_or(false);
        let age_ms = fields
            .remove("max_age_ms")
            .map(serde_json::from_value::<u32>)
            .transpose()
            .map_err(|e| e.to_string())?
            .unwrap_or(1000);
        if !(1..=5000).contains(&age_ms) {
            return Err("Input max_age_ms must be 1..5000".into());
        }
        let request: Request = serde_json::from_value(value).map_err(|e| e.to_string())?;
        request.validate()?;
        let mut queue = self.0.lock().unwrap();
        queue.switch(Some(owner));
        queue.enqueue(request, session, age_ms, notify)
    }

    pub(super) fn poll(&self) -> bool {
        self.deliver(
            crate::player::virtual_input::apply,
            crate::player::virtual_input::disconnect,
        )
    }

    fn deliver(
        &self,
        apply: impl FnOnce(Request) -> Result<Value, String>,
        release: impl FnOnce(),
    ) -> bool {
        let (work, receipt) = {
            let Ok(mut queue) = self.0.try_lock() else {
                return false;
            };
            if queue.dispatched.is_some() {
                return false;
            }
            if std::mem::take(&mut queue.disconnect) {
                drop(queue);
                release();
                return false;
            }
            let Some(work) = queue.pending.pop_front() else {
                return false;
            };
            let receipt = Arc::new(OnceLock::new());
            queue.dispatched = Some(Dispatch {
                ticket: work.ticket.clone(),
                receipt: receipt.clone(),
                notify: work.notify,
            });
            queue.used |= !matches!(work.request.action, Action::State);
            (work, receipt)
        };
        let ticket = work.ticket;
        let result = if Instant::now() >= work.expires {
            json!({"ticket":ticket,"status":"expired"})
        } else {
            match apply(work.request) {
                Ok(output) if output.to_string().len() <= 32768 => {
                    json!({"ticket":ticket,"status":"completed","result":output})
                }
                Ok(_) => {
                    json!({"ticket":ticket,"status":"unknown","error":"Oversized adapter receipt"})
                }
                Err(error) => {
                    json!({"ticket":ticket,"status":"failed","error":&error[..error.floor_char_boundary(error.len().min(4096))]})
                }
            }
        };
        receipt.set(result).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Axis, Button};

    fn action() -> Value {
        json!({"op":"input","player":1,"generation":u64::MAX,"surface":"gameplay",
            "action":{"kind":"submit","commands":[{"hold":{"key":40}},{"axis":["left_x",-30]},
                {"pulse":{"text":"test"}}],"frames":3}})
    }

    fn read(ticket: &Value) -> Value {
        json!({"op":"inputResult","ticket":ticket["ticket"]})
    }

    #[test]
    fn owner_is_never_a_request_parameter() {
        let bridge = Bridge::default();
        for mut command in [
            action(),
            json!({"op":"inputResult","ticket":"x"}),
            json!({"op":"inputNotice"}),
        ] {
            command["owner"] = json!("console");
            assert!(bridge.command(command, "session", 1).is_err());
        }
    }

    #[test]
    fn adapter_receipt_is_repeatable_and_disconnected_leases_expire() {
        let bridge = Bridge::default();
        let ticket = bridge.command(action(), "a", 1).unwrap();
        let query = read(&ticket);
        assert_eq!(ticket, bridge.command(query.clone(), "a", 1).unwrap());
        bridge.deliver(|r|{
            assert_eq!((r.player,r.surface.as_str(),r.generation),(1,"gameplay",u64::MAX));
            assert!(matches!(r.action,Action::Submit{frames:3,commands} if matches!(commands.as_slice(),
                [Command::Hold(Button::Key(40)),Command::Axis(Axis::LeftX,-30),Command::Pulse(Pulse::Text(s))] if s=="test")));
            assert_eq!(bridge.command(query.clone(),"a",1).unwrap()["status"],"dispatched");
            Ok(json!({"publication":"fixture"}))
        },||panic!("Unexpected release"));
        let result = bridge.command(query.clone(), "a", 1).unwrap();
        assert_eq!(result["result"]["publication"], "fixture");
        assert_eq!(result, bridge.command(query.clone(), "a", 1).unwrap());
        bridge.deliver(
            |_| panic!("Replayed request"),
            || panic!("Unexpected release"),
        );
        let pending = bridge.command(action(), "a", 1).unwrap();
        bridge.disconnect();
        assert!(bridge.command(query, "a", 2).is_err());
        assert!(bridge.command(read(&pending), "a", 2).is_err());
        let mut releases = 0;
        for _ in 0..2 {
            bridge.deliver(|_| panic!("Old input crossed leases"), || releases += 1);
        }
        assert_eq!(releases, 1);
    }

    #[test]
    fn notifications_survive_coalescing_and_never_cross_clients() {
        let bridge = Bridge::default();
        let mut request = action();
        request["notify"] = json!(true);
        let notice = json!({"op":"inputNotice"});
        let first = bridge.command(request.clone(), "a", 1).unwrap();
        let second = bridge.command(request.clone(), "a", 1).unwrap();
        for _ in 0..2 {
            assert!(bridge.deliver(|_| Ok(json!(true)), || unreachable!()));
            assert!(bridge.ready());
            assert!(!bridge.ready());
        }
        for ticket in [first, second] {
            let receipt = bridge.command(notice.clone(), "a", 1).unwrap();
            assert_eq!(receipt["ticket"], ticket["ticket"]);
            assert_eq!(bridge.command(read(&ticket), "a", 1).unwrap(), receipt);
        }
        assert!(bridge.command(notice.clone(), "a", 1).unwrap().is_null());
        let old = bridge.command(request, "a", 1).unwrap();
        bridge.deliver(
            |_| {
                bridge.disconnect();
                Ok(json!(true))
            },
            || unreachable!(),
        );
        assert!(!bridge.ready());
        assert!(bridge.command(notice, "a", 2).unwrap().is_null());
        assert!(bridge.command(read(&old), "a", 2).is_err());
    }

    #[test]
    fn delivery_can_finish_while_inspector_holds_the_queue() {
        let bridge = Bridge::default();
        let ticket = bridge.command(action(), "a", 1).unwrap();
        let mut held = None;
        bridge.deliver(
            |_| {
                held = Some(bridge.0.lock().unwrap());
                Ok(json!(true))
            },
            || unreachable!(),
        );
        drop(held);
        assert!(!bridge.ready());
        assert_eq!(
            bridge.command(read(&ticket), "a", 1).unwrap()["result"],
            true
        );
    }

    #[test]
    fn controller_requests_require_a_current_surface_and_local_player() {
        for kind in ["attach", "detach"] {
            for player in [0, 1] {
                let mut request = action();
                request["player"] = json!(player);
                request["action"] = json!({"kind":kind});
                assert!(
                    Bridge::default()
                        .command(request.clone(), "test", 1)
                        .is_ok()
                );
                request["player"] = json!(2);
                assert!(
                    Bridge::default()
                        .command(request.clone(), "test", 1)
                        .is_err()
                );
                request["player"] = json!(player);
                request["generation"] = json!(0);
                assert!(Bridge::default().command(request, "test", 1).is_err());
            }
        }
    }

    #[test]
    fn documented_controller_commands_reach_the_requested_player_once() {
        let guide = include_str!("../../../INTERACTION.md").replace("\r\n", "\n");
        let commands = guide
            .split("~~~jsonl\n")
            .skip(1)
            .filter_map(|block| block.split_once("~~~").map(|(body, _)| body))
            .find(|body| {
                body.lines().any(|line| {
                    serde_json::from_str::<Value>(line).is_ok_and(|command| {
                        command["op"] == "input" && command["action"]["kind"] == "attach"
                    })
                })
            })
            .expect("controller attachment example");
        let bridge = Bridge::default();
        let mut delivered = Vec::new();
        for line in commands.lines() {
            let command = serde_json::from_str::<Value>(line).unwrap();
            assert_eq!(command["op"], "input");
            let ticket = bridge.command(command, "fixture", 1).unwrap();
            bridge.deliver(
                |request| {
                    assert_eq!(request.player, 1);
                    if !matches!(request.action, Action::State) {
                        assert_eq!(request.surface, "sdl-window");
                    }
                    delivered.push((request.generation, request.action));
                    Ok(json!({"source":"fixture"}))
                },
                || panic!("Unexpected release"),
            );
            assert_eq!(
                bridge.command(read(&ticket), "fixture", 1).unwrap()["status"],
                "completed"
            );
        }
        assert!(matches!(
            delivered.as_slice(),
            [(0, Action::State), (2, Action::Attach), (0, Action::State),
            (3, Action::Submit {commands, frames: 3}), (3, Action::Detach)]
            if matches!(commands.as_slice(), [Command::Hold(Button::Gamepad(0)), Command::Axis(Axis::LeftX, 12000)])
        ));
    }

    #[test]
    fn reject_out_of_range_inputs_expire_without_dispatch_and_bound_queue() {
        let bridge = Bridge::default();
        for (key, value) in [
            ("generation", json!(0)),
            ("surface", json!("")),
            ("max_age_ms", json!(60000)),
            ("pid", json!(1)),
        ] {
            let mut bad = action();
            bad[key] = value;
            assert!(bridge.command(bad, "a", 1).is_err());
        }
        for command in [
            json!({"axis":["right_trigger",-1]}),
            json!({"axis":["right_y",-32768]}),
            json!({"axis":["other",1]}),
            json!({"pulse":{"position":[0,65536]}}),
        ] {
            let mut invalid = action();
            invalid["action"]["commands"] = json!([command]);
            assert!(bridge.command(invalid, "a", 1).is_err());
        }
        let ticket = bridge
            .command(
                json!({"op":"input","player":0,"action":{"kind":"state"}}),
                "a",
                1,
            )
            .unwrap();
        bridge.0.lock().unwrap().pending[0].expires = Instant::now();
        bridge.deliver(
            |_| panic!("Expired request reached SDL"),
            || panic!("Unexpected release"),
        );
        assert_eq!(
            bridge.command(read(&ticket), "a", 1).unwrap()["status"],
            "expired"
        );
        for _ in 0..32 {
            bridge.command(action(), "a", 1).unwrap();
        }
        assert!(bridge.command(action(), "a", 1).is_err());
    }
}
