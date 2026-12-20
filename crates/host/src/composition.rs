//! Live effects use one resolver per verified semantic target. Package order
//! and deployment of Changes.toml stay with the game workspace. A provider
//! samples once, the Host collects authorized proposals, and the same pure
//! decision supports preview, replay and checked submission.
//!
//! An inherited game choice contributes no proposal. Pass an empty round to
//! release an override. Drop a round to abandon uncommitted work. Retire the
//! resource with its instance and never reuse it for a replacement model.

use crate::{
    DispatchError,
    contracts::{Collected, Context, Error, Instance, Operation, Owner, Registry, Side},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod lease;
mod resolve;
mod rules;
#[cfg(test)]
mod tests;

pub(crate) use lease::Lease;
pub use lease::Snapshot;
pub(crate) use resolve::agreement;
pub use resolve::{Decision, Reason};
pub use rules::{Choice, Compatibility, Preference, Preferences, RuleStatus};

/// A selector names a stable property. A set member has its own property
/// boundary so an unrelated addition survives a conflict over a single key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub operation: Operation,
    pub side: Side,
    pub phase: String,
    pub property: String,
    pub scene: String,
    pub slot: String,
    pub view: String,
    pub policy: Policy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Policy {
    Exclusive,
    Membership {
        member: String,
    },
    /// Exact fixed-point increments in the operation's smallest unit.
    Add {
        unit: String,
        min: i64,
        max: i64,
    },
    /// Only the service understands the payloads. It applies its own domain
    /// checks and reports the accepted result at its declared phase.
    Ordered,
    /// Publish one final disposition. A true flag means cancellation.
    Cancellable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub selector: Selector,
    pub provider: Owner,
    pub provider_revision: u64,
    pub instance: Instance,
    pub item: u64,
    pub camera: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Value {
    Flag(bool),
    Name(String),
    Integer(i64),
    Steps(Vec<Vec<u8>>),
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Proposal {
    Observe,
    Replace(Value),
    Delta(i64),
    Step(Vec<u8>),
    Veto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub version: String,
    pub sha256: String,
}

impl From<&gatekit_session::packages::Package> for Revision {
    fn from(package: &gatekit_session::packages::Package) -> Self {
        Self {
            version: package.manifest.version.clone(),
            sha256: package.sha256.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contribution {
    pub generation: u64,
    pub revision: Revision,
    pub proposal: Proposal,
}

/// Populated from the current subscription and its checked authority, never
/// from a flag supplied by the mod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Authority {
    Observe,
    Propose,
    Veto,
}

/// Implementations bind every call to this exact target, provider and phase.
/// Reject a stale revision atomically with the write. Return None when the
/// target can no longer be observed. Without a trustworthy revision, provide
/// observations only and reject writes.
pub trait Provider {
    fn sample(&self, target: &Target) -> Option<Snapshot>;
    fn compare_write(
        &mut self,
        target: &Target,
        before: &Snapshot,
        value: &Value,
    ) -> Result<Snapshot, DispatchError>;
}

pub struct Resource {
    target: Target,
    lease: Lease<Value>,
    sequence: u64,
    published: Option<u64>,
}

impl Resource {
    pub fn new(target: Target) -> Self {
        Self {
            target,
            lease: Lease::default(),
            sequence: 0,
            published: None,
        }
    }

    /// With no subscribers, skip the sample unless an override still needs
    /// checked release. Unknown completion never permits a retry.
    pub fn needs_release(&self) -> bool {
        self.lease.owned.is_some()
    }

    /// Start at a verified sampling phase. All handlers receive the same
    /// unmodified input, including on retries of a relative correction.
    pub fn begin<'a, P: Provider>(
        &'a mut self,
        provider: &'a mut P,
        evidence: Vec<String>,
    ) -> Result<Round<'a, P>, &'static str> {
        let before = provider.sample(&self.target).ok_or("Target unavailable")?;
        if self.published.is_some_and(|last| before.revision <= last) {
            return Err("Event already submitted");
        }
        let superseded = self.lease.invalidate(&before);
        let baseline = self.lease.baseline(&before).clone();
        if !self.target.selector.policy.accepts(&baseline.value) {
            return Err("Invalid baseline for this policy");
        }
        self.sequence = self.sequence.checked_add(1).ok_or("Sequence exhausted")?;
        let inputs = Inputs {
            sequence: self.sequence,
            epoch: None,
            target: self.target.clone(),
            baseline,
            before,
            contributions: BTreeMap::new(),
            failures: Vec::new(),
            evidence,
            preference: None,
            compatibility: Vec::new(),
        };
        Ok(Round {
            resource: self,
            provider,
            inputs,
            superseded,
        })
    }
}

/// Immutable inputs to a decision, including candidate rules and evidence
/// references. Replay never calls a provider or executes package code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    pub sequence: u64,
    pub epoch: Option<u64>,
    pub target: Target,
    pub evidence: Vec<String>,
    pub baseline: Snapshot,
    pub before: Snapshot,
    pub contributions: BTreeMap<String, Contribution>,
    pub failures: Vec<(Owner, String)>,
    pub preference: Option<Preference>,
    pub compatibility: Vec<Compatibility>,
}

pub struct Round<'a, P> {
    resource: &'a mut Resource,
    provider: &'a mut P,
    inputs: Inputs,
    superseded: bool,
}

impl<P: Provider> Round<'_, P> {
    pub fn baseline(&self) -> &Snapshot {
        &self.inputs.baseline
    }

    /// One contribution per package for this effect. The scheduler must
    /// discard a handler's staged output on failure before calling offer.
    pub fn offer(
        &mut self,
        owner: &Owner,
        revision: &Revision,
        authority: Authority,
        proposal: Proposal,
    ) -> Result<(), &'static str> {
        let allowed = match proposal {
            Proposal::Observe => true,
            Proposal::Veto => authority == Authority::Veto,
            _ => authority == Authority::Propose,
        };
        let ids = &mut self.inputs.contributions;
        if !allowed {
            return Err("Subscription lacks authority");
        }
        if !self
            .inputs
            .target
            .selector
            .policy
            .valid(&self.inputs.baseline.value, &proposal)
        {
            return Err("Incompatible proposal");
        }
        if !gatekit_sdk::valid_package_id(&owner.package)
            || !revision.valid()
            || owner.generation == 0
            || ids.contains_key(&owner.package)
        {
            return Err("Invalid or duplicate contributor");
        }
        if ids.len() >= 256 {
            return Err("Too many contributions to one property");
        }
        ids.insert(
            owner.package.clone(),
            Contribution {
                generation: owner.generation,
                revision: revision.clone(),
                proposal,
            },
        );
        Ok(())
    }

    pub fn review(&mut self, preferences: &Preferences, packages: &[Compatibility]) -> &Inputs {
        self.inputs.select(preferences, packages);
        &self.inputs
    }

    /// Finish a typed registry delivery in this round. Map each successful
    /// return to a proposal using the active package's revision and rights.
    /// A stale batch is discarded as a whole, without releasing an earlier
    /// override. A handler failure excludes only that handler's proposal.
    pub fn deliver<I, O>(
        mut self,
        registry: &mut Registry,
        collected: Collected<I, O>,
        current: &Context,
        mut map: impl FnMut(&Owner, O) -> Result<(Revision, Authority, Proposal), String>,
    ) -> Result<Receipt, Error> {
        let outcome = registry.finish(collected, current)?;
        let target = &self.inputs.target;
        if outcome.operation != target.selector.operation
            || outcome.provider != target.provider
            || registry.provider(&outcome.operation)
                != Some((&target.provider, target.provider_revision))
        {
            return Err(Error::InvalidProvider(outcome.operation));
        }
        if current.side != target.selector.side || current.phase != target.selector.phase {
            return Err(Error::WrongPhase);
        }
        if current.instance != Some(target.instance) {
            return Err(Error::StaleInstance);
        }
        if current.revision != self.inputs.before.revision {
            return Err(Error::StaleRevision);
        }
        self.inputs.epoch = Some(current.epoch);
        self.inputs.failures = outcome.failures;
        for (owner, value) in outcome.proposals {
            let result = map(&owner, value).and_then(|(revision, authority, proposal)| {
                self.offer(&owner, &revision, authority, proposal)
                    .map_err(str::to_owned)
            });
            if let Err(reason) = result {
                self.inputs.failures.push((owner, reason));
            }
        }
        Ok(self.commit())
    }

    /// Commit consumes the round. A rejected comparison is sampled again,
    /// never retried here. Event dispositions have no restorable lease.
    pub fn commit(self) -> Receipt {
        let Self {
            resource,
            provider,
            inputs,
            mut superseded,
        } = self;
        let decision = inputs.resolve();
        let prior = &inputs.before;
        let submit = |value: &Value| provider.compare_write(&inputs.target, prior, value);
        let lease = &mut resource.lease;
        let event = inputs.target.selector.policy == Policy::Cancellable;
        let result = if event {
            resource.published = Some(prior.revision);
            let mut ephemeral = Lease::default();
            ephemeral.apply(prior, decision.value.as_ref(), submit)
        } else {
            lease.apply(prior, decision.value.as_ref(), submit)
        };
        let submission = result.map(|ack| match ack {
            Ok(sample)
                if sample.revision <= prior.revision
                    || sample.value
                        != *decision.value.as_ref().unwrap_or(&inputs.baseline.value) =>
            {
                Submission::InvalidAcknowledgement(sample)
            }
            Ok(sample) => Submission::Acknowledged(sample),
            Err(DispatchError::Rejected(reason)) => Submission::Rejected(reason),
            Err(DispatchError::UnknownCompletion(reason)) => Submission::Unknown(reason),
        });
        let observed = if submission.is_some() {
            provider.sample(&inputs.target)
        } else {
            Some(prior.clone())
        };
        if let Some(sample) = &observed {
            superseded |= lease.invalidate(sample);
        }
        Receipt {
            inputs,
            decision,
            submission,
            observed,
            superseded,
            quarantine: lease.quarantine.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Submission {
    Acknowledged(Snapshot),
    InvalidAcknowledgement(Snapshot),
    Rejected(String),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub inputs: Inputs,
    pub decision: Decision,
    pub submission: Option<Submission>,
    pub observed: Option<Snapshot>,
    pub superseded: bool,
    pub quarantine: Option<String>,
}

impl Receipt {
    pub fn replay(&self) -> Decision {
        self.inputs.resolve()
    }
}
