//! One-shot copies on the developer worker. There are no UI callbacks,
//! process selectors, user-provided addresses or native command calls.
use super::{Inspector, LIVE, Runtime, Stamp, inspector};
use crate::{
    contracts::Owner,
    player::world,
    ui::{Node, console::Channel},
};
use gatekit_session::client::{
    self, Source, World,
    dialogue::{Layout, Model},
};
use serde_json::json;
use std::cell::Cell;
use std::sync::atomic::Ordering::Acquire;

// Package IDs require a slash. A package cannot claim this internal surface.
const SURFACE: &str = "gatekit.dialogue";
const READS: usize = 16_384;
const BYTES: usize = 8 << 20;

fn owner() -> Owner {
    Owner {
        package: SURFACE.into(),
        generation: 1,
    }
}

struct Local<'a> {
    runtime: &'a Runtime,
    bytes: Cell<usize>,
    reads: Cell<usize>,
}

impl Source for Local<'_> {
    fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
        let remaining = self
            .bytes
            .get()
            .checked_sub(len)
            .ok_or("Client observation byte budget")?;
        let calls = self
            .reads
            .get()
            .checked_sub(1)
            .ok_or("Client observation read budget")?;
        if self.runtime.stop.load(Acquire) {
            return Err("Session closing".into());
        }
        self.bytes.set(remaining);
        self.reads.set(calls);
        let mut bytes = vec![0; len];
        if !world::local(at.try_into()?, &mut bytes) {
            return Err("Client changed during copy".into());
        }
        Ok(bytes)
    }
}

pub(super) struct Observer {
    layout: Layout,
    last: u64,
    pub(super) world: Option<(u64, world::Sample)>,
}

impl Observer {
    pub(super) fn register(
        session: &crate::player::storage::Session,
        identity: &inspector::Identity,
        providers: &mut Vec<Owner>,
    ) -> Option<Self> {
        if identity.build != gatekit_session::BUILD || !session.inspectable() {
            return None;
        }
        let name = match identity.renderer.as_str() {
            "dx11" => "bg3_dx11.exe",
            "vulkan" => "bg3.exe",
            _ => return None,
        };
        // Plan::read and inspector::identify pinned the image. The world
        // provider separately requires a supported digest and live roots.
        let layout = Layout::for_image(name).ok()?;
        providers.push(owner());
        Some(Self {
            layout,
            last: 0,
            world: None,
        })
    }

    pub(super) fn sample(
        &mut self,
        runtime: &Runtime,
        channel: &Channel,
        inspector: &mut Inspector,
    ) {
        let Some(sample) = channel.requested().filter(|id| *id != self.last) else {
            return;
        };
        self.last = sample;
        let world = runtime.world.load(Acquire);
        let start = Stamp::now();
        let source = Local {
            runtime,
            bytes: Cell::new(BYTES),
            reads: Cell::new(READS),
        };
        let result = self.read(world, &source).and_then(|model| {
            let (state, rows) = controls(world, &model);
            // Each explicit sample is a separate lifetime. We cannot observe
            // which objects retired between two requests.
            channel
                .publish_sample(&owner(), sample, sample, rows)
                .map_err(|why| format!("UI publication failed: {why:?}"))?;
            Ok(state)
        });
        if channel.requested() == Some(sample) {
            let status = match result {
                Ok(state) => json!({"state":state}),
                Err(why) => json!({"state":"unavailable","reason":why.to_string()}),
            };
            inspector.event(
                "UIObservation",
                SURFACE,
                json!({"world":world,"sample":sample.to_string(),
                "result":status,"reads":READS-source.reads.get(),"bytes":BYTES-source.bytes.get(),
                "elapsed_us":Stamp::now().qpc_100ns.saturating_sub(start.qpc_100ns)/10}),
                start,
            );
        }
    }

    fn read(&self, world: u64, source: &impl Source) -> client::Result<Model> {
        let session = LIVE.get().ok_or("No local session")?;
        let (_, observed) = self
            .world
            .filter(|(generation, _)| *generation == world)
            .ok_or("Missing current world observation")?;
        let proof = session
            .inspection(world, observed)
            .ok_or("No stable local world")?;
        let read = || -> client::Result<_> {
            let view = World::open(source, proof.base, proof.client, proof.running)?;
            if !proof.matches(view.anchor) {
                return Err("Client world changed".into());
            }
            let observation = self.layout.sample(&view)?;
            if view.anchor != World::anchor(source, proof.base, proof.client, proof.running)? {
                return Err("Dialogue roots changed during observation".into());
            }
            Ok((view.anchor, observation))
        };
        let first = read()?;
        if first != read()? || session.inspection(world, observed) != Some(proof) {
            return Err("Dialogue or world changed during observation".into());
        }
        first
            .1
            .model
            .ok_or_else(|| "No current dialogue binding observed".into())
    }
}

fn node(id: u64, parent: Option<u64>, role: &str, key: String) -> Node {
    Node {
        id,
        parent,
        role: role.into(),
        key: Some(key),
        visible: None,
        enabled: None,
        selected: None,
        command: None,
        command_parameter: None,
        parameter_binding: None,
        text: None,
        bounds: None,
        actions: Default::default(),
    }
}

fn controls(world: u64, model: &Model) -> (&'static str, Vec<Node>) {
    let state = if model.continuation.collection_index.is_some() {
        "shared"
    } else if !model.show {
        "hidden"
    } else if model.answers.is_empty() {
        "empty"
    } else if model.answers.iter().all(|answer| !answer.enabled) {
        "disabled"
    } else {
        "listed"
    };
    let mut list = node(2, Some(1), "Answers", "answerList".into());
    // False is exclusion evidence. A true flag alone cannot establish
    // effective visibility of the containing page.
    list.visible = (!model.show).then_some(false);
    let mut next = node(
        3,
        Some(1),
        "ContinueAnswer",
        model.continuation.binding.into(),
    );
    let token = |i| format!("item-{i}");
    next.command_parameter = model.continuation.collection_index.map(token);
    let mut rows = vec![
        node(
            1,
            None,
            "Dialogue",
            format!("world-{world}/instance-{}", model.instance),
        ),
        list,
        next,
        node(4, Some(1), "AnswerState", state.into()),
    ];
    for answer in &model.answers {
        let mut item = node(
            5 + u64::from(answer.index),
            Some(2),
            "Answer",
            answer.body.sha256.clone(),
        );
        item.command_parameter = Some(token(answer.collection_index));
        item.visible = (!model.show).then_some(false);
        item.enabled = Some(answer.enabled);
        item.selected = Some(answer.local_highlighted);
        rows.push(item);
    }
    (state, rows)
}

#[cfg(test)]
mod tests;
