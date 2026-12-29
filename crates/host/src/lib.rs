//! In-process runtime for BG3 mods and optional developer sessions.
//!
//! Start with [`contracts`] for binding ownership and [`composition`] for
//! resolving contributions. [`Visibility`] illustrates revision-checked writes.
//! Mod authors use the SDK. Loading Host requires an exact supported game image.

pub mod composition;
pub mod contracts;
pub mod input;
#[cfg(windows)]
mod player;
#[cfg(windows)]
pub use player::storage;
pub mod fresh_decompile;
pub mod research;
pub mod ui;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub visible: bool,
    /// Advances on every write, attachment replacement and authority transfer in this binding.
    pub revision: u64,
}

/// Implementations must compare and write as one authorized phase operation.
/// An acknowledgement includes the resulting revision. A subsequent sample
/// comes from the provider, including when the compare failed.
pub trait Visibility {
    fn sample(&self) -> Sample;
    fn compare_write(&mut self, prior: Sample, value: bool) -> Result<Sample, DispatchError>;
}

#[derive(Debug, Clone)]
pub enum DispatchError {
    Rejected(String),
    UnknownCompletion(String),
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(reason) => write!(formatter, "rejection ({reason})"),
            Self::UnknownCompletion(reason) => write!(formatter, "unknown completion ({reason})"),
        }
    }
}

impl std::error::Error for DispatchError {}

/// In-process model used by offline entry points. Its samples describe only
/// the fixture. Every successful write advances revision, including same-value
/// writes, so an old lease cannot silently restore a newer writer's state.
pub struct FixtureVisibility(Sample);

impl FixtureVisibility {
    pub fn new(visible: bool) -> Self {
        Self(Sample {
            visible,
            revision: 0,
        })
    }
}

impl Visibility for FixtureVisibility {
    fn sample(&self) -> Sample {
        self.0
    }

    fn compare_write(&mut self, prior: Sample, visible: bool) -> Result<Sample, DispatchError> {
        if prior != self.0 {
            return Err(DispatchError::Rejected("Fixture revision changed".into()));
        }
        let revision = prior
            .revision
            .checked_add(1)
            .ok_or_else(|| DispatchError::Rejected("Fixture revision exhausted".into()))?;
        self.0 = Sample { visible, revision };
        Ok(self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub generation: u64,
    pub visible: bool,
}

#[derive(Debug)]
pub struct Receipt {
    pub sequence: u64,
    pub card: String,
    pub participants: BTreeMap<String, Claim>,
    pub preference: Option<String>,
    pub decision: Option<bool>,
    pub before: Sample,
    pub submission: Option<Result<Sample, DispatchError>>,
    pub quarantine: Option<String>,
    pub observed: Sample,
    pub release_superseded: bool,
}

impl Receipt {
    pub fn explain(&self) -> String {
        let value = |v| if v { "visible" } else { "hidden" };
        let contributors = self
            .participants
            .iter()
            .map(|(name, claim)| {
                format!(
                    "{name} #{} requests {}",
                    claim.generation,
                    value(claim.visible)
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let participants = if contributors.is_empty() {
            "No active packages"
        } else {
            &contributors
        };
        let chosen = self.decision.map(value).unwrap_or("release to game");
        let rule = if self.participants.is_empty() {
            "all claims released"
        } else {
            self.preference.as_deref().unwrap_or("agreement required")
        };
        let status = match &self.submission {
            Some(Ok(s)) if *s == self.observed => "acknowledged and observed".into(),
            Some(Ok(_)) => "acknowledged, subsequent sample changed".into(),
            Some(Err(e)) => format!("provider reported {e}"),
            None if self.release_superseded => "another revision superseded the claim".into(),
            None => "no write".into(),
        };
        format!(
            "Receipt {} [{}]. {}. Rule {}. Before {} at revision {}. Decision {}. {}. Observed {} at revision {}.",
            self.sequence,
            self.card,
            participants,
            rule,
            value(self.before.visible),
            self.before.revision,
            chosen,
            status,
            value(self.observed.visible),
            self.observed.revision
        ) + &self.quarantine.as_deref().map_or(String::new(), |reason| {
            format!(" Action suspended. {reason}")
        })
    }
}

pub struct Host {
    card: String,
    participants: BTreeMap<String, Claim>,
    generation: u64,
    sequence: u64,
    lease: composition::Lease<bool>,
}

impl Host {
    pub fn new(card: String) -> Self {
        Self {
            card,
            participants: BTreeMap::new(),
            generation: 0,
            sequence: 0,
            lease: composition::Lease::default(),
        }
    }

    /// Publish a completed fixture proposal. Evaluate a replacement before
    /// calling this method so a failed evaluation leaves the old claim active.
    pub fn load(&mut self, id: &str, visible: bool) -> Result<u64, String> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or("Generation exhausted")?;
        self.participants.insert(
            id.into(),
            Claim {
                generation: self.generation,
                visible,
            },
        );
        Ok(self.generation)
    }

    pub fn unload(&mut self, id: &str, generation: u64) -> bool {
        if self
            .participants
            .get(id)
            .is_some_and(|c| c.generation == generation)
        {
            self.participants.remove(id);
            return true;
        }
        false
    }

    /// Resolve the currently loaded proposals without reading or submitting to an engine.
    pub fn decision(&self, preference: Option<&str>) -> Option<bool> {
        composition::agreement(self.participants.values().map(|claim| claim.visible)).or_else(
            || {
                preference
                    .and_then(|id| self.participants.get(id))
                    .map(|c| c.visible)
            },
        )
    }

    pub fn participants(&self) -> &BTreeMap<String, Claim> {
        &self.participants
    }

    pub fn reconcile(
        &mut self,
        provider: &mut impl Visibility,
        preference: Option<&str>,
    ) -> Receipt {
        let decision = self.decision(preference);
        let before = provider.sample();
        let prior = composition::Snapshot::from(before);
        let mut superseded = self.lease.invalidate(&prior);
        let submission = self.lease.apply(&prior, decision.as_ref(), |target| {
            provider.compare_write(before, *target).map(Into::into)
        });
        let observed = provider.sample();
        superseded |= self.lease.invalidate(&observed.into());
        self.sequence += 1;
        Receipt {
            sequence: self.sequence,
            card: self.card.clone(),
            participants: self.participants.clone(),
            preference: preference.map(str::to_owned),
            before,
            decision,
            submission: submission.map(|result| result.map(Into::into)),
            observed,
            release_superseded: superseded,
            quarantine: self.lease.quarantine.clone(),
        }
    }
}
