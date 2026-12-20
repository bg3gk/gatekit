use super::{Contract, Error, Instance, Operation, Owner, Registry, Side};
use std::{marker::PhantomData, rc::Rc, sync::Arc};

/// A verified delivery opportunity. The provider assigns a fresh epoch
/// when it re-enters the same phase, even within the same game frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub side: Side,
    pub phase: String,
    pub epoch: u64,
    pub instance: Option<Instance>,
    pub revision: u64,
    pub rights: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handle {
    consumer: Owner,
    provider: Owner,
    operation: Operation,
}

impl Handle {
    pub fn provider(&self) -> &Owner {
        &self.provider
    }
}

/// Frozen delivery list. Dropping a batch before finish cancels delivery
/// and discards its staged proposals. It cannot move to another thread.
pub struct Batch<I, O> {
    operation: Operation,
    provider: Owner,
    context: Context,
    listeners: Arc<Vec<Owner>>,
    marker: PhantomData<(I, O, Rc<()>)>,
}

pub struct Collected<I, O> {
    batch: Batch<I, O>,
    proposals: Vec<(Owner, O)>,
    failures: Vec<(Owner, String)>,
}

/// Commit only through the semantic resolver and the provider's checked
/// comparison against this same instance and revision.
#[derive(Debug)]
pub struct Outcome<O> {
    pub operation: Operation,
    pub provider: Owner,
    pub context: Context,
    pub proposals: Vec<(Owner, O)>,
    pub failures: Vec<(Owner, String)>,
}

impl<I, O> Batch<I, O> {
    /// Pass one owned sample to all listeners. Each successful handler
    /// returns its complete proposal. A failure contributes nothing.
    pub fn collect(
        self,
        sample: I,
        mut deliver: impl FnMut(&Owner, &I) -> Result<Option<O>, String>,
    ) -> Collected<I, O> {
        let mut proposals = Vec::new();
        let mut failures = Vec::new();
        for owner in self.listeners.iter() {
            match deliver(owner, &sample) {
                Ok(Some(value)) => proposals.push((owner.clone(), value)),
                Ok(None) => {}
                Err(reason) => failures.push((owner.clone(), reason)),
            }
        }
        Collected {
            batch: self,
            proposals,
            failures,
        }
    }
}

impl Registry {
    /// An unavailable optional import is an ordinary branch. A caller may
    /// only acquire a contract discovered in this package's own metadata.
    pub fn acquire<I, O>(
        &self,
        consumer: &Owner,
        contract: &Contract<I, O>,
    ) -> Result<Option<Handle>, Error> {
        self.check_owner(consumer)?;
        if let Some(reasons) = &self.restart {
            return Err(Error::RestartRequired(reasons.clone()));
        }
        if let Some(reason) = self.plan.report.blocked.get(&consumer.package) {
            return Err(Error::Registration(reason.clone()));
        }
        let key = &contract.key;
        let activation = &self.packages[&consumer.package].1;
        let import = activation
            .contracts
            .imports
            .iter()
            .find(|i| i.operation == key.operation && i.generation == key.generation)
            .ok_or_else(|| Error::UndeclaredImport(key.clone()))?;
        if contract.signature.rights & !activation.rights != 0 {
            return Err(Error::Unauthorized);
        }
        let Some(route) = self.plan.routes.get(key) else {
            return if import.optional {
                Ok(None)
            } else {
                Err(Error::InvalidProvider(key.clone()))
            };
        };
        if route.signature != contract.signature {
            return Err(Error::ContractMismatch(key.clone()));
        }
        Ok(Some(Handle {
            consumer: consumer.clone(),
            provider: route.provider.clone(),
            operation: key.clone(),
        }))
    }

    pub fn current(&self, handle: &Handle) -> bool {
        self.restart.is_none()
            && self.check_owner(&handle.consumer).is_ok()
            && !self
                .plan
                .report
                .blocked
                .contains_key(&handle.consumer.package)
            && self
                .plan
                .routes
                .get(&handle.operation)
                .is_some_and(|route| route.provider == handle.provider)
    }

    /// A batch already in flight keeps its original subscribers. Reentrant
    /// changes become observable when the next batch begins.
    pub fn set_subscription<I, O>(
        &mut self,
        handle: &Handle,
        contract: &Contract<I, O>,
        enabled: bool,
    ) -> Result<(), Error> {
        let key = &contract.key;
        let owner = &handle.consumer;
        if !self.current(handle) || &handle.operation != key {
            return Err(Error::StaleOwner);
        }
        let route = self.plan.routes.get_mut(key).ok_or(Error::StaleOwner)?;
        if route.signature != contract.signature {
            return Err(Error::ContractMismatch(key.clone()));
        }
        let (_, activation) = self
            .packages
            .get_mut(&owner.package)
            .ok_or(Error::StaleOwner)?;
        if enabled {
            if let Some(reason) = activation.failures.get(key) {
                return Err(Error::Registration(reason.clone()));
            }
            if activation
                .subscriptions
                .insert(key.clone(), contract.signature.clone())
                .is_none()
            {
                route.listeners.push(owner.clone());
                route
                    .listeners
                    .sort_by_key(|o| self.packages[&o.package].1.order);
            }
        } else {
            activation.subscriptions.remove(key);
            route.listeners.retain(|o| o != owner);
        }
        Ok(())
    }

    /// None means no subscribers. Skip sampling the game in this case.
    pub fn begin<I, O>(
        &self,
        provider: &Owner,
        contract: &Contract<I, O>,
        context: Context,
    ) -> Result<Option<Batch<I, O>>, Error> {
        self.ready()?;
        let key = &contract.key;
        let route = self
            .plan
            .routes
            .get(key)
            .ok_or_else(|| Error::InvalidProvider(key.clone()))?;
        if &route.provider != provider {
            return Err(Error::StaleOwner);
        }
        if route.signature != contract.signature {
            return Err(Error::ContractMismatch(key.clone()));
        }
        if context.side != route.signature.side
            || context.phase != route.signature.phase
            || context.epoch == 0
        {
            return Err(Error::WrongPhase);
        }
        if route.signature.rights & !context.rights != 0 {
            return Err(Error::Unauthorized);
        }
        if (route.signature.instance && context.instance.is_none())
            || context
                .instance
                .is_some_and(|instance| instance.generation == 0 || instance.world == 0)
            || (!route.targets.is_empty()
                && !context.instance.is_some_and(|i| route.targets.contains(&i)))
        {
            return Err(Error::StaleInstance);
        }
        let mut flight = route.flight.try_lock().map_err(|_| Error::Busy)?;
        if flight.strong_count() != 0 {
            return Err(Error::Busy);
        }
        if route.listeners.is_empty() {
            return Ok(None);
        }
        let listeners = Arc::new(route.listeners.clone());
        *flight = Arc::downgrade(&listeners);
        Ok(Some(Batch {
            operation: key.clone(),
            provider: provider.clone(),
            context,
            listeners,
            marker: PhantomData,
        }))
    }

    pub fn finish<I, O>(
        &mut self,
        collected: Collected<I, O>,
        current: &Context,
    ) -> Result<Outcome<O>, Error> {
        let Collected {
            batch,
            proposals,
            failures,
        } = collected;
        self.ready()?;
        let route = self
            .plan
            .routes
            .get_mut(&batch.operation)
            .ok_or(Error::StaleOwner)?;
        if !route
            .flight
            .get_mut()
            .map_err(|_| Error::Busy)?
            .ptr_eq(&Arc::downgrade(&batch.listeners))
        {
            return Err(Error::StaleOwner);
        }
        let key = &batch.operation;
        for (owner, reason) in &failures {
            let (_, activation) = self
                .packages
                .get_mut(&owner.package)
                .ok_or(Error::StaleOwner)?;
            activation.failures.insert(key.clone(), reason.clone());
            activation.subscriptions.remove(key);
            let route = self.plan.routes.get_mut(key).ok_or(Error::StaleOwner)?;
            route.listeners.retain(|id| id != owner);
        }
        let before = &batch.context;
        if before.epoch != current.epoch
            || before.side != current.side
            || before.phase != current.phase
        {
            return Err(Error::WrongPhase);
        }
        if before.instance != current.instance {
            return Err(Error::StaleInstance);
        }
        if before.revision != current.revision {
            return Err(Error::StaleRevision);
        }
        if before.rights != current.rights {
            return Err(Error::Unauthorized);
        }
        Ok(Outcome {
            operation: key.clone(),
            provider: batch.provider.clone(),
            context: before.clone(),
            proposals,
            failures,
        })
    }
}
