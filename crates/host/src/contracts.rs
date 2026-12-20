//! Session-local service registrations, binding ownership and phase dispatch.
//!
//! Stage each package in dependency order, including its generated imports
//! and exports. The adapter supplies its live probes and binding claims.
//! Publish at a quiescent boundary. A dispatch takes an immutable snapshot
//! of the subscribers, so no registry lock is needed to invoke their code.
//! Private Rust operations need only register their managed binding claims.

mod bindings;
mod dispatch;
#[cfg(test)]
mod tests;
pub(crate) use bindings::Reservations;
pub use bindings::{Access, Binding, Claim, Driver, Failure, Location, Overlap};
pub use dispatch::{Batch, Collected, Context, Handle, Outcome};
use gatekit_packages::contracts::{Candidate, Report, Requirements, inspect};

pub use gatekit_packages::contracts::Export as Operation;
use serde::{Deserialize, Serialize};
use std::{
    any::TypeId,
    collections::{BTreeMap, BTreeSet},
    marker::PhantomData,
    sync::{
        Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

/// Changes on package replacement, independently of its release version.
#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    pub package: String,
    pub generation: u64,
}

/// Opaque provider identities. A slot address or template is insufficient.
/// Advance generation on replacement even when all other IDs are reused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub world: u64,
    pub entity: u64,
    pub model: u64,
    pub skeleton: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Side {
    Client,
    Server,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature {
    input: TypeId,
    output: TypeId,
    side: Side,
    phase: String,
    rights: u64,
    semantics: String,
    instance: bool,
}

/// Input and output types describe owned values inside the host. The ABI
/// adapter must decode its wire data before delivery and validate replies.
pub struct Contract<I, O> {
    key: Operation,
    signature: Signature,
    marker: PhantomData<fn(I) -> O>,
}

impl<I: 'static, O: 'static> Contract<I, O> {
    pub fn new(key: Operation, side: Side, phase: &str) -> Self {
        Self {
            key,
            signature: Signature {
                input: TypeId::of::<I>(),
                output: TypeId::of::<O>(),
                side,
                phase: phase.to_owned(),
                rights: 0,
                semantics: String::new(),
                instance: false,
            },
            marker: PhantomData,
        }
    }

    pub fn requires(mut self, rights: u64) -> Self {
        self.signature.rights = rights;
        self
    }

    pub fn for_instance(mut self) -> Self {
        self.signature.instance = true;
        self
    }

    /// Use the generated contract's semantic identity for units, coordinate
    /// space and completion rules which cannot be inferred from Rust types.
    pub fn semantics(mut self, identity: &str) -> Self {
        self.signature.semantics = identity.to_owned();
        self
    }

    pub fn operation(&self) -> &Operation {
        &self.key
    }
}

#[derive(Clone)]
pub struct Provider {
    operation: Operation,
    signature: Signature,
    implementation_revision: u64,
    bindings: Vec<(String, Binding)>,
    failure: Option<String>,
}

impl Provider {
    pub fn new<I, O>(contract: &Contract<I, O>, implementation_revision: u64) -> Self {
        Self {
            operation: contract.key.clone(),
            signature: contract.signature.clone(),
            implementation_revision,
            bindings: Vec::new(),
            failure: None,
        }
    }

    pub fn bind(mut self, alias: &str, binding: Binding) -> Self {
        self.bindings.push((alias.to_owned(), binding));
        self
    }

    /// Retain the export for diagnostics while withholding activation.
    pub fn unavailable(mut self, reason: impl Into<String>) -> Self {
        self.failure = Some(reason.into());
        self
    }
}

#[derive(Clone)]
pub struct Activation {
    id: String,
    version: String,
    order: u64,
    contracts: Requirements,
    providers: Vec<Provider>,
    subscriptions: BTreeMap<Operation, Signature>,
    failures: BTreeMap<Operation, String>,
    private: Vec<(String, Binding)>,
    rights: u64,
}

impl Activation {
    pub fn new(id: &str, version: &str, contracts: Requirements) -> Self {
        Self {
            id: id.to_owned(),
            version: version.to_owned(),
            order: 0,
            contracts,
            providers: Vec::new(),
            subscriptions: BTreeMap::new(),
            failures: BTreeMap::new(),
            private: Vec::new(),
            rights: 0,
        }
    }

    /// Set by the host from the package's effective authority.
    pub fn grant(&mut self, rights: u64) {
        self.rights = rights;
    }

    pub fn provide(&mut self, provider: Provider) {
        self.providers.push(provider);
    }

    pub fn reserve(&mut self, alias: &str, binding: Binding) {
        self.private.push((alias.to_owned(), binding));
    }

    pub fn subscribe<I, O>(&mut self, contract: &Contract<I, O>) {
        self.subscriptions
            .insert(contract.key.clone(), contract.signature.clone());
    }

    fn validate(&self) -> Result<(), Error> {
        self.contracts
            .validate(&self.id)
            .map_err(|e| Error::Registration(e.to_string()))?;
        let mut exports: BTreeSet<_> = self.contracts.exports.iter().collect();
        for provider in &self.providers {
            let op = &provider.operation;
            if !exports.remove(op)
                || provider.implementation_revision == 0
                || provider.signature.phase.is_empty()
            {
                return Err(Error::InvalidProvider(op.clone()));
            }
            if provider.signature.rights & !self.rights != 0 {
                return Err(Error::Unauthorized);
            }
        }
        if let Some(missing) = exports.pop_first() {
            return Err(Error::InvalidProvider(missing.clone()));
        }
        for (key, signature) in &self.subscriptions {
            if !self.contracts.imports.iter().any(|import| {
                import.operation == key.operation && import.generation == key.generation
            }) {
                return Err(Error::UndeclaredImport(key.clone()));
            }
            if signature.rights & !self.rights != 0 {
                return Err(Error::Unauthorized);
            }
        }
        Ok(())
    }

    fn candidate(&self) -> Candidate<'_> {
        let mut candidate = Candidate::new(&self.id, &self.version, &self.contracts);
        for provider in &self.providers {
            if let Some(reason) = &provider.failure {
                candidate.probe_failed(&provider.operation, reason);
            }
        }
        candidate
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Registration(String),
    InvalidProvider(Operation),
    UndeclaredImport(Operation),
    ContractMismatch(Operation),
    Ambiguous(Operation),
    Overlap(Box<Overlap>),
    InvalidBinding,
    ImageMismatch,
    StaleOwner,
    StaleInstance,
    WrongPhase,
    StaleRevision,
    Unauthorized,
    Busy,
    Exhausted,
    RestartRequired(Vec<String>),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let operation = |op: &Operation| format!("{} v{}", op.operation, op.generation);
        match self {
            Self::Registration(reason) => f.write_str(reason),
            Self::InvalidProvider(op) => write!(f, "No valid provider for {}", operation(op)),
            Self::UndeclaredImport(op) => write!(f, "Undeclared import {}", operation(op)),
            Self::ContractMismatch(op) => write!(f, "Contract mismatch for {}", operation(op)),
            Self::Ambiguous(op) => write!(f, "Multiple providers for {}", operation(op)),
            Self::Overlap(conflict) => write!(
                f,
                "{} ({}, offset {:#x}, length {}) overlaps {} ({}, offset {:#x}, length {})",
                conflict.claimant.owner.package,
                conflict.claimant.alias,
                conflict.proposed.offset,
                conflict.proposed.length,
                conflict.owner.owner.package,
                conflict.owner.alias,
                conflict.active.offset,
                conflict.active.length
            ),
            Self::InvalidBinding => f.write_str("Invalid physical binding"),
            Self::ImageMismatch => f.write_str("Binding does not match this game image"),
            Self::StaleOwner => f.write_str("Package generation expired"),
            Self::StaleInstance => f.write_str("Target instance expired"),
            Self::WrongPhase => f.write_str("Invalid delivery side or phase"),
            Self::StaleRevision => f.write_str("Target revision changed"),
            Self::Unauthorized => f.write_str("Operation authority is unavailable"),
            Self::Busy => f.write_str("Delivery in progress"),
            Self::Exhausted => f.write_str("Package generations exhausted"),
            Self::RestartRequired(reasons) => write!(f, "Restart required. {}", reasons.join(". ")),
        }
    }
}

impl std::error::Error for Error {}

struct Route {
    flight: Mutex<Weak<Vec<Owner>>>,
    provider: Owner,
    revision: u64,
    signature: Signature,
    listeners: Vec<Owner>,
    targets: BTreeSet<Instance>,
}

#[derive(Default)]
struct Plan {
    report: Report,
    points: Reservations,
    routes: BTreeMap<Operation, Route>,
}

// Package replacement is infrequent. Recomputing the plan before any adapter
// action keeps a rejected replacement from mutating current subscriptions.
type Packages = BTreeMap<String, (Owner, Activation)>;

impl Plan {
    fn stage(image: [u8; 32], packages: &Packages) -> Result<Self, Error> {
        let candidates = packages
            .values()
            .map(|(_, a)| a.candidate())
            .collect::<Vec<_>>();
        let report = inspect(&candidates);
        let mut routes = BTreeMap::new();
        let mut points = Reservations::default();
        let mut active: Vec<_> = packages
            .values()
            .filter(|(owner, _)| !report.blocked.contains_key(&owner.package))
            .collect();
        // Account for existing claims first, so conflict reports identify
        // the claimant correctly regardless of alphabetical package order.
        active.sort_by_key(|(owner, _)| owner.generation);
        for &(owner, activation) in &active {
            let mut reserve = |alias: &String, binding: &Binding, operation: Option<Operation>| {
                points.reserve(
                    image,
                    binding,
                    Claim {
                        owner: owner.clone(),
                        operation,
                        alias: alias.clone(),
                    },
                )
            };
            for (alias, binding) in &activation.private {
                reserve(alias, binding, None)?;
            }
            for provider in &activation.providers {
                if provider.failure.is_some() {
                    continue;
                }
                let key = &provider.operation;
                let route = Route {
                    flight: Mutex::default(),
                    provider: owner.clone(),
                    revision: provider.implementation_revision,
                    signature: provider.signature.clone(),
                    listeners: Vec::new(),
                    targets: provider
                        .bindings
                        .iter()
                        .filter_map(|(_, point)| match point.location {
                            Location::Component { instance, .. } => Some(instance),
                            Location::Module { .. } => None,
                        })
                        .collect(),
                };
                if routes.insert(key.clone(), route).is_some() {
                    return Err(Error::Ambiguous(key.clone()));
                }
                for (alias, binding) in &provider.bindings {
                    reserve(alias, binding, Some(key.clone()))?;
                }
            }
        }
        // A successful reload keeps the package's scheduling position.
        active.sort_by_key(|(_, activation)| activation.order);
        for (owner, activation) in active {
            for (key, signature) in &activation.subscriptions {
                if let Some(route) = routes.get_mut(key) {
                    if &route.signature != signature {
                        return Err(Error::ContractMismatch(key.clone()));
                    }
                    route.listeners.push(owner.clone());
                }
            }
        }
        Ok(Self {
            report,
            points,
            routes,
        })
    }
}

/// One registry per game session. No image ranges are exposed to consumers.
pub struct Registry {
    image: [u8; 32],
    packages: Packages,
    plan: Plan,
    restart: Option<Vec<String>>,
}

impl Registry {
    pub fn new(image_sha256: [u8; 32]) -> Self {
        Self {
            image: image_sha256,
            packages: Packages::new(),
            plan: Plan::default(),
            restart: None,
        }
    }

    pub fn report(&self) -> &Report {
        &self.plan.report
    }

    pub fn restart_required(&self) -> Option<&[String]> {
        self.restart.as_deref()
    }

    pub fn bindings(&self) -> impl Iterator<Item = (&Binding, &[Claim])> {
        self.plan.points.iter()
    }

    pub(crate) fn reservations(&self) -> &Reservations {
        &self.plan.points
    }

    pub fn provider(&self, operation: &Operation) -> Option<(&Owner, u64)> {
        if self.restart.is_some() {
            return None;
        }
        let route = self.plan.routes.get(operation)?;
        Some((&route.provider, route.revision))
    }

    pub fn subscribers(&self, operation: &Operation) -> &[Owner] {
        self.plan
            .routes
            .get(operation)
            .filter(|_| self.restart.is_none())
            .map_or(&[], |route| &route.listeners)
    }

    pub fn activate(
        &mut self,
        activation: Activation,
        driver: &mut impl Driver,
    ) -> Result<Owner, Error> {
        if self.packages.contains_key(&activation.id) {
            return Err(Error::StaleOwner);
        }
        self.publish(activation, driver)
    }

    pub fn replace(
        &mut self,
        prior: &Owner,
        activation: Activation,
        driver: &mut impl Driver,
    ) -> Result<Owner, Error> {
        self.check_owner(prior)?;
        if activation.id != prior.package {
            return Err(Error::StaleOwner);
        }
        self.publish(activation, driver)
    }

    fn publish(
        &mut self,
        mut activation: Activation,
        driver: &mut impl Driver,
    ) -> Result<Owner, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        activation.validate()?;
        let owner = Owner {
            package: activation.id.clone(),
            generation: NEXT
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .map_err(|_| Error::Exhausted)?,
        };
        let mut packages = self.packages.clone();
        activation.order = packages
            .get(&activation.id)
            .map_or(owner.generation, |(_, old)| old.order);
        packages.insert(activation.id.clone(), (owner.clone(), activation));
        self.update(packages, Some(&owner), driver)?;
        Ok(owner)
    }

    /// Losing a provider expires its dependent routes, leaving unrelated
    /// subscriptions active. Stale unloads cannot affect a replacement.
    pub fn retire(&mut self, owner: &Owner, driver: &mut impl Driver) -> Result<(), Error> {
        self.check_owner(owner)?;
        let mut packages = self.packages.clone();
        packages.remove(&owner.package);
        self.update(packages, None, driver)
    }

    /// A live health check can withdraw a single export. Never retry a
    /// failed probe merely because a consumer asks for the operation.
    pub fn withdraw(
        &mut self,
        owner: &Owner,
        op: &Operation,
        reason: &str,
        driver: &mut impl Driver,
    ) -> Result<(), Error> {
        self.check_owner(owner)?;
        let mut packages = self.packages.clone();
        let (_, activation) = packages.get_mut(&owner.package).ok_or(Error::StaleOwner)?;
        let provider = activation
            .providers
            .iter_mut()
            .find(|p| &p.operation == op)
            .ok_or_else(|| Error::InvalidProvider(op.clone()))?;
        provider.failure = Some(reason.to_owned());
        match self.update(packages, None, driver) {
            Err(Error::Registration(detail)) => {
                // The adapter could not detach a point that failed a live
                // health check. Continuing with the old route is unsafe.
                let reasons = vec![reason.to_owned(), detail];
                self.restart = Some(reasons.clone());
                Err(Error::RestartRequired(reasons))
            }
            result => result,
        }
    }

    fn check_owner(&self, owner: &Owner) -> Result<(), Error> {
        match self.packages.get(&owner.package) {
            Some((current, _)) if owner == current => Ok(()),
            _ => Err(Error::StaleOwner),
        }
    }

    fn ready(&self) -> Result<(), Error> {
        if let Some(reasons) = &self.restart {
            return Err(Error::RestartRequired(reasons.clone()));
        }
        Ok(())
    }

    // A subscriber can unsubscribe inside its callback. Only the frozen
    // roster tells us which generations can still receive this delivery.
    fn carry_deliveries(
        &mut self,
        packages: &Packages,
        next: &mut Plan,
        driver: &impl Driver,
    ) -> Result<(), Error> {
        let mut live = BTreeSet::new();
        for (key, route) in &mut self.plan.routes {
            let flight = route.flight.get_mut().map_err(|_| Error::Busy)?;
            let Some(listeners) = flight.upgrade() else {
                continue;
            };
            let successor = next.routes.get_mut(key).ok_or(Error::Busy)?;
            if successor.provider != route.provider {
                return Err(Error::Busy);
            }
            successor.flight = Mutex::new(flight.clone());
            live.insert(route.provider.clone());
            live.extend(listeners.iter().cloned());
        }
        if live.is_empty() {
            return Ok(());
        }
        for owner in &live {
            let Some((candidate, activation)) = packages.get(&owner.package) else {
                return Err(Error::Busy);
            };
            if candidate != owner || next.report.blocked.contains_key(&owner.package) {
                return Err(Error::Busy);
            }
            for import in &activation.contracts.imports {
                let key = import.contract();
                if self.plan.routes.get(&key).map(|r| &r.provider)
                    != next.routes.get(&key).map(|r| &r.provider)
                {
                    return Err(Error::Busy);
                }
            }
        }
        self.plan.points.check_live(&next.points, &live, driver)
    }

    fn update(
        &mut self,
        packages: Packages,
        activating: Option<&Owner>,
        driver: &mut impl Driver,
    ) -> Result<(), Error> {
        self.ready()?;
        let mut plan = Plan::stage(self.image, &packages)?;
        self.carry_deliveries(&packages, &mut plan, driver)?;
        if let Some(owner) = activating {
            for (id, reason) in &plan.report.blocked {
                if *id == owner.package || !self.plan.report.blocked.contains_key(id) {
                    return Err(Error::Registration(reason.clone()));
                }
            }
            for (key, route) in &plan.routes {
                if self
                    .plan
                    .routes
                    .get(key)
                    .is_some_and(|old| old.signature != route.signature)
                {
                    return Err(Error::ContractMismatch(key.clone()));
                }
            }
        }
        if let Err(error) = self.plan.points.transition(&plan.points, driver) {
            if let Error::RestartRequired(reasons) = &error {
                self.restart = Some(reasons.clone());
            }
            return Err(error);
        }
        self.plan = plan;
        self.packages = packages;
        Ok(())
    }
}
