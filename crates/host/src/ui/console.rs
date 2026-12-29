//! UI access is bound to the authenticated inspector session.
mod shared;
use super::registry::{Access, Capability, Registry, Request};
use super::{Authority, Expected, Failure, Owner, Selector, Snapshot, State};
use gatekit_session::inspector::Identity;
use serde::Deserialize;
use serde_json::{Value, json};
use shared::{SHARED, Sampling};
use std::sync::{
    Arc, Mutex, MutexGuard, Weak,
    atomic::{AtomicBool, Ordering},
};

pub(crate) struct Channel {
    pub identity: Identity,
    sampling: Option<Sampling>,
    registry: Mutex<Registry>,
    player: u32,
    retiring: AtomicBool,
    pub visible: AtomicBool,
}

impl Channel {
    pub(crate) fn new(identity: Identity, cap: Capability) -> Result<Self, Failure> {
        let mut registry = Registry::new(
            identity.profile.clone(),
            identity.session.clone(),
            identity.image.clone(),
        )?;
        let player = cap.player;
        registry.register(cap)?;
        Ok(Self {
            identity,
            sampling: None,
            registry: Mutex::new(registry),
            player,
            retiring: AtomicBool::new(false),
            visible: AtomicBool::new(false),
        })
    }

    pub(crate) fn close(&self) {
        self.visible.store(false, Ordering::Release);
        self.retiring.store(true, Ordering::Release);
        // If the console is reading, the next reader or publisher finishes
        // retirement. Never wait on the inspector worker in the UI phase.
        drop(self.try_registry());
    }

    pub(crate) fn try_registry(&self) -> Result<MutexGuard<'_, Registry>, Failure> {
        let mut registry = self.registry.try_lock().map_err(|_| Failure::Busy)?;
        if self.retiring.swap(false, Ordering::AcqRel) {
            let active = registry
                .surfaces(self.player)
                .next()
                .map(|(cap, tree)| (cap.owner.clone(), tree.surface.clone(), tree.frame));
            if let Some((owner, surface, frame)) = active {
                registry.close(&owner, &surface, frame)?;
            }
        }
        Ok(registry)
    }
}

#[derive(Default)]
pub(crate) struct Console {
    pending: Option<(Weak<Channel>, Request)>,
    sampling: Option<(Weak<Channel>, u64)>,
    baseline: Option<(Weak<Channel>, Snapshot)>,
    candidate: Option<(Weak<Channel>, Snapshot)>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Sample {
        player: u32,
    },
    Surfaces {
        player: u32,
    },
    Active {
        player: u32,
    },
    Snapshot {
        player: u32,
        surface: String,
    },
    Diff {
        player: u32,
        surface: String,
        from: String,
    },
    Query {
        player: u32,
        surface: String,
        stamp: Option<String>,
        selector: Selector,
    },
    List {
        player: u32,
        surface: String,
        stamp: Option<String>,
        #[serde(default)]
        selector: Selector,
    },
    Invoke {
        player: u32,
        surface: String,
        stamp: String,
        selector: Selector,
        action: String,
        expected: Box<Selector>,
        state: Option<State>,
        updates: u32,
    },
    Ticket {
        player: u32,
        id: String,
    },
}

fn access(player: u32) -> Access {
    Access {
        owner: Owner {
            package: "gatekit/developer".into(),
            generation: 1,
        },
        player,
        actions: ["activate".into()].into(),
    }
}

fn stamp(tree: &Snapshot) -> String {
    let owner = tree.provider.as_ref().unwrap();
    let s = &tree.surface;
    format!(
        "{}:{}:{}:{}:{}:{}:{}",
        s.process_instance,
        owner.package,
        owner.generation,
        s.player,
        s.surface,
        s.generation,
        tree.revision
    )
}

fn describe(tree: &Snapshot) -> Value {
    let s = &tree.surface;
    let mut value = json!({"surface":s.surface,"player":s.player,"mode":s.input_mode,
        "provider":tree.provider.as_ref().unwrap().package,"authority":tree.authority,"sample":tree.frame.to_string(),
        "generation":s.generation.to_string(),"revision":tree.revision.to_string(),"stamp":stamp(tree)});
    if s.player == SHARED {
        value["player"] = json!("shared");
        value["available"] = json!(!tree.nodes.is_empty());
    }
    value
}

fn describe_node(mut value: Value, node: &super::Node) -> Value {
    value["id"] = json!(node.id);
    value["role"] = json!(node.role);
    if let Some(parent) = node.parent {
        value["parent"] = json!(parent);
    }
    if let Some(key) = &node.key {
        value["key"] = json!(key);
    }
    value
}

fn properties(base: Value, node: &super::Node) -> Value {
    let mut value = describe_node(base, node);
    value["actions"] = json!(node.actions);
    for (key, prop) in [
        ("text", json!(node.text)),
        ("visible", json!(node.visible)),
        ("enabled", json!(node.enabled)),
        ("selected", json!(node.selected)),
        ("bounds", json!(node.bounds)),
        ("command", json!(node.command)),
        ("parameter", json!(node.command_parameter)),
    ] {
        if !prop.is_null() {
            value[key] = prop;
        }
    }
    value
}

fn verify(tree: &Snapshot, expected: Option<String>) -> Result<(), Failure> {
    if expected.is_some_and(|s| s != stamp(tree)) {
        return Err(Failure::Stale);
    }
    Ok(())
}

impl Console {
    pub(crate) fn execute(
        &mut self,
        channel: Option<Arc<Channel>>,
        request: &Value,
        callback: bool,
    ) -> Result<Value, String> {
        let mut request = request.clone();
        if request["player"] == "shared" {
            request["player"] = json!(SHARED);
        } else if request["player"] == SHARED {
            return Err("Use player='shared' for instance-wide observations".into());
        }
        let command = serde_json::from_value::<Command>(request).map_err(|e| e.to_string())?;
        let Some(channel) = channel else {
            if matches!(command, Command::Surfaces { .. }) {
                return Ok(json!([]));
            }
            return Err("UI observation unavailable".into());
        };
        self.run(&channel, command, callback)
            .map_err(|e| format!("UI {e:?}"))
    }

    fn run(
        &mut self,
        channel: &Arc<Channel>,
        command: Command,
        callback: bool,
    ) -> Result<Value, Failure> {
        let mut registry = channel.try_registry()?;
        let sampled = channel.requested();
        let snapshot = |player, surface: &str| {
            let tree = registry.snapshot(player, surface)?;
            if player == SHARED && Some(tree.frame) != sampled {
                return Err(Failure::Stale);
            }
            Ok(tree)
        };
        if !channel.visible.load(Ordering::Acquire) {
            match command {
                Command::Surfaces { .. } => return Ok(json!([])),
                Command::Ticket { .. } => (),
                _ => return Err(Failure::Missing),
            }
        }
        match command {
            Command::Sample { player } => {
                if callback || player != SHARED {
                    return Err(Failure::Unsupported(
                        "Shared sampling requires a direct console line".into(),
                    ));
                }
                if self.pending.is_some() || self.sampling.is_some() {
                    return Err(Failure::Busy);
                }
                let state = channel.sampling.as_ref().ok_or(Failure::Missing)?;
                let (before, next) = state.stage()?;
                self.sampling = Some((Arc::downgrade(channel), before));
                Ok(json!({"sample":next.to_string(), "providers": state.providers}))
            }
            Command::Surfaces { player } => Ok(Value::Array(
                registry
                    .surfaces(player)
                    .filter(|(_, tree)| player != SHARED || Some(tree.frame) == sampled)
                    .map(|(_, tree)| describe(tree))
                    .collect(),
            )),
            Command::Active { player } => {
                if player == SHARED {
                    return Err(Failure::Unsupported(
                        "Shared observations have no input owner".into(),
                    ));
                }
                Ok(describe(registry.active(player, Authority::GateKit)?))
            }
            Command::Snapshot { player, surface } => {
                let tree = snapshot(player, &surface)?;
                self.candidate = Some((Arc::downgrade(channel), tree.clone()));
                Ok(describe(tree))
            }
            Command::Diff {
                player,
                surface,
                from,
            } => {
                let tree = snapshot(player, &surface)?;
                let (_, old) = self
                    .candidate
                    .as_ref()
                    .or(self.baseline.as_ref())
                    .filter(|(source, old)| {
                        source.ptr_eq(&Arc::downgrade(channel)) && stamp(old) == from
                    })
                    .ok_or(Failure::Stale)?;
                let changes = old.diff(tree)?;
                if changes.len() > 64 {
                    return Err(Failure::Unsupported("More than 64 UI nodes changed".into()));
                }
                let mut result = describe(tree);
                result["from"] = json!(from);
                result["changes"] = Value::Array(
                    changes
                        .into_iter()
                        .map(|id| {
                            let mut change = json!({"id":id});
                            for (key, view) in [("before", old), ("after", tree)] {
                                if let Some(node) = view.nodes.get(&id) {
                                    change[key] = properties(json!({}), node);
                                }
                            }
                            change
                        })
                        .collect(),
                );
                Ok(result)
            }
            Command::List {
                player,
                surface,
                stamp,
                selector,
            } => {
                let tree = snapshot(player, &surface)?;
                verify(tree, stamp)?;
                let matches = tree.find_all(&selector)?;
                if matches.len() > 64 {
                    return Err(Failure::Unsupported(
                        "Narrow the selector to at most 64 controls".into(),
                    ));
                }
                let mut result = describe(tree);
                let nodes = matches
                    .iter()
                    .map(|handle| {
                        tree.inspect(handle)
                            .map(|node| describe_node(json!({}), node))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                result["nodes"] = Value::Array(nodes);
                Ok(result)
            }
            Command::Query {
                player,
                surface,
                stamp,
                selector,
            } => {
                let tree = snapshot(player, &surface)?;
                verify(tree, stamp)?;
                let node = tree.inspect(&tree.query(&selector)?)?;
                let mut value = properties(describe(tree), node);
                if let Some(units) = &tree.coordinate_space {
                    value["units"] = json!(units);
                }
                Ok(value)
            }
            Command::Invoke {
                player,
                surface,
                stamp: observed,
                selector,
                action,
                expected,
                state,
                updates,
            } => {
                if callback {
                    return Err(Failure::Unsupported(
                        "Only console lines can submit UI actions".into(),
                    ));
                }
                if player == SHARED {
                    return Err(Failure::Unsupported(
                        "Shared observations are read-only".into(),
                    ));
                }
                if self.pending.is_some() || self.sampling.is_some() {
                    return Err(Failure::Busy);
                }
                if !(1..=1024).contains(&updates) {
                    return Err(Failure::Expired);
                }
                let tree = registry.snapshot(player, &surface)?;
                if observed != stamp(tree) {
                    return Err(Failure::Stale);
                }
                let target = tree.query(&selector)?;
                let request = registry.prepare(
                    &access(player),
                    target,
                    &action,
                    Expected {
                        selector: *expected,
                        state: state.unwrap_or(State::Present),
                    },
                    updates,
                )?;
                let id = request.id();
                self.pending = Some((Arc::downgrade(channel), request));
                Ok(json!({"ticket":id.to_string()}))
            }
            Command::Ticket { player, id } => {
                let id = id.parse().map_err(|_| Failure::Missing)?;
                let ticket = registry.ticket(&access(player), id)?;
                let events = ticket
                    .events()
                    .iter()
                    .map(|(update, state)| {
                        let mut event = json!(state);
                        event["update"] = json!(update.to_string());
                        if matches!(state, super::Outcome::Observed)
                            && let Some(sample) = ticket.observed_sample()
                        {
                            event["sample"] = json!(sample.to_string());
                        }
                        event
                    })
                    .collect::<Vec<_>>();
                Ok(json!({"events":events,"action":ticket.action(),"ticket":id.to_string()}))
            }
        }
    }

    pub(crate) fn finish(&mut self, success: bool) -> Result<(), String> {
        let candidate = self.candidate.take();
        if let Some((weak, before)) = self.sampling.take()
            && success
        {
            let channel = weak.upgrade().ok_or("Expired UI session")?;
            channel
                .sampling
                .as_ref()
                .ok_or("No observation provider")?
                .start(before)?;
        }
        if let Some((weak, request)) = self.pending.take()
            && success
        {
            let channel = weak.upgrade().ok_or("Expired UI session")?;
            let mut registry = channel.try_registry().map_err(|_| "UI busy")?;
            if !channel.visible.load(Ordering::Acquire) {
                return Err("UI surface closed".into());
            }
            registry.commit(request).map_err(|e| format!("UI {e:?}"))?;
        }
        if success && candidate.is_some() {
            self.baseline = candidate;
        }
        Ok(())
    }
}
