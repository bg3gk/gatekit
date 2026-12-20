//! Developer-requested shared surface reads. Producers submit owned rows.
//! The inspector thread validates the batch and owns the read-only registry.
use super::{Authority, Capability, Channel, Failure, Identity, Owner, Registry, Snapshot};
use crate::ui::{Node, Surface};
use gatekit_sdk::ui::{LIMIT, observe::Control};
use std::sync::atomic::{AtomicU64, Ordering::*};

pub(super) const SHARED: u32 = u32::MAX;
const MODE: &str = "unobserved";

pub(super) struct Sampling {
    pub providers: Vec<String>,
    // Even values are idle. The following odd value names one new request.
    sequence: AtomicU64,
    generation: AtomicU64,
}

impl Sampling {
    pub fn stage(&self) -> Result<(u64, u64), Failure> {
        let before = self.sequence.load(Acquire);
        let next = before.checked_add(1).ok_or(Failure::Expired)? | 1;
        if next == u64::MAX {
            return Err(Failure::Expired);
        }
        Ok((before, next))
    }

    pub fn start(&self, before: u64) -> Result<(), String> {
        self.sequence
            .compare_exchange(before, (before + 1) | 1, AcqRel, Acquire)
            .map_err(|_| "UI request retired".to_owned())?;
        Ok(())
    }
}

impl Channel {
    pub(crate) fn shared(identity: Identity, providers: Vec<Owner>) -> Result<Self, Failure> {
        let mut registry = Registry::new(
            identity.profile.clone(),
            identity.session.clone(),
            identity.image.clone(),
        )?;
        let mut names = Vec::new();
        for owner in providers {
            names.push(owner.package.clone());
            registry.register(Capability {
                surface: owner.package.clone(),
                owner,
                player: SHARED,
                authority: Authority::Engine,
                modes: [MODE.into()].into(),
                actions: Default::default(),
            })?;
        }
        if names.is_empty() {
            return Err(Failure::Missing);
        }
        Ok(Self {
            identity,
            registry: registry.into(),
            player: SHARED,
            visible: true.into(),
            retiring: false.into(),
            sampling: Some(Sampling {
                providers: names,
                sequence: 0.into(),
                generation: 1.into(),
            }),
        })
    }

    pub(crate) fn requested(&self) -> Option<u64> {
        let id = self.sampling.as_ref()?.sequence.load(Acquire);
        (id & 1 == 1).then_some(id)
    }

    pub(crate) fn retire_samples(&self) {
        if let Some(state) = &self.sampling {
            state.generation.fetch_add(1, AcqRel);
            state
                .sequence
                .try_update(AcqRel, Acquire, |id| Some((id | 1).saturating_add(1)))
                .ok();
        }
    }

    pub(crate) fn observe(&self, owner: &Owner, bytes: &[u8]) -> Result<(), Failure> {
        let state = self.sampling.as_ref().ok_or(Failure::Missing)?;
        let sample = self.requested().ok_or(Failure::Stale)?;
        self.publish_sample(
            owner,
            sample,
            state.generation.load(Acquire),
            decode(sample, bytes)?,
        )
    }

    pub(crate) fn publish_sample(
        &self,
        owner: &Owner,
        sample: u64,
        generation: u64,
        nodes: Vec<Node>,
    ) -> Result<(), Failure> {
        if self.requested() != Some(sample) {
            return Err(Failure::Stale);
        }
        let mut registry = self.try_registry()?;
        if registry
            .snapshot(SHARED, &owner.package)
            .is_ok_and(|tree| tree.frame >= sample)
        {
            return Err(Failure::Stale);
        }
        let surface = Surface {
            profile: self.identity.profile.clone(),
            process_instance: self.identity.session.clone(),
            build: self.identity.image.clone(),
            player: SHARED,
            surface: owner.package.clone(),
            input_mode: MODE.into(),
            generation,
        };
        let tree = Snapshot::new(surface, sample, sample, Authority::Engine, None, nodes)?;
        if self.requested() != Some(sample) {
            return Err(Failure::Stale);
        }
        registry.publish(owner, tree)
    }
}

fn label(bytes: &[u8]) -> Result<String, Failure> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let value = std::str::from_utf8(&bytes[..end]).map_err(|_| Failure::InvalidTree)?;
    if bytes[end..].iter().any(|&b| b != 0) || value.chars().any(char::is_control) {
        return Err(Failure::InvalidTree);
    }
    Ok(value.into())
}

fn decode(sample: u64, bytes: &[u8]) -> Result<Vec<Node>, Failure> {
    if !bytes.len().is_multiple_of(Control::SIZE)
        || !(1..=LIMIT).contains(&(bytes.len() / Control::SIZE))
    {
        return Err(Failure::InvalidTree);
    }
    let mut nodes = Vec::new();
    for row in bytes.as_chunks::<{ Control::SIZE }>().0 {
        let row = Control::decode(row).ok_or(Failure::InvalidTree)?;
        if row.sample != sample {
            return Err(Failure::Stale);
        }
        if row.id == 0 {
            if bytes.len() == Control::SIZE && row == Control::missing(sample) {
                return Ok(Vec::new());
            }
            return Err(Failure::InvalidTree);
        }
        let key = label(&row.key)?;
        nodes.push(Node {
            id: row.id.into(),
            parent: (row.parent != 0).then_some(row.parent.into()),
            role: label(&row.role)?,
            key: (!key.is_empty()).then_some(key),
            visible: match row.visible {
                0 => None,
                1 => Some(false),
                2 => Some(true),
                _ => return Err(Failure::InvalidTree),
            },
            enabled: None,
            selected: None,
            text: None,
            bounds: None,
            command: None,
            command_parameter: None,
            parameter_binding: None,
            actions: Default::default(),
        });
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests;
