//! Only cooperative providers enter this table. A matching declaration says
//! nothing about the author of an external change to a live field.
use super::{Error, Instance, Operation, Owner};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub enum Location {
    Module {
        image_sha256: [u8; 32],
        module_sha256: [u8; 32],
    },
    /// Provider-resolved storage identity shared by aliases of a component.
    /// An instance change expires all prior access to that storage.
    Component { storage: u64, instance: Instance },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub enum Access {
    Observe,
    Exclusive,
}

/// Canonical managed point. Names and package IDs do not distinguish
/// overlapping bytes. Offsets into modules are RVAs, never process addresses.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize)]
pub struct Binding {
    pub location: Location,
    pub offset: u32,
    pub length: u32,
    pub representation: String,
    pub access: Access,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Claim {
    pub owner: Owner,
    pub operation: Option<Operation>,
    pub alias: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Space {
    Module([u8; 32]),
    Component(u64),
}

#[derive(Default)]
pub(crate) struct Reservations {
    points: BTreeMap<(Space, u32), (Binding, Vec<Claim>)>,
}

impl Reservations {
    pub(super) fn check_live(
        &self,
        next: &Self,
        live: &std::collections::BTreeSet<Owner>,
        driver: &impl Driver,
    ) -> Result<(), Error> {
        for (key, (point, claims)) in &self.points {
            if claims.iter().any(|claim| live.contains(&claim.owner))
                && !next.points.get(key).is_some_and(|(other, owners)| {
                    point == other && claims == owners && driver.retain(point, true)
                })
            {
                return Err(Error::Busy);
            }
        }
        Ok(())
    }

    fn space(binding: &Binding) -> Space {
        match binding.location {
            Location::Module { module_sha256, .. } => Space::Module(module_sha256),
            Location::Component { storage, .. } => Space::Component(storage),
        }
    }

    /// Intervals within each storage space are disjoint. Only the last
    /// start below the requested end can intersect without an earlier hit.
    fn intersect(&self, binding: &Binding) -> Result<Option<(Space, u32)>, Error> {
        let space = Self::space(binding);
        let end = binding
            .offset
            .checked_add(binding.length)
            .ok_or(Error::InvalidBinding)?;
        if binding.length == 0 {
            return Err(Error::InvalidBinding);
        }
        Ok(self
            .points
            .range((space, 0)..(space, end))
            .next_back()
            .filter(|(_, (active, _))| active.offset + active.length > binding.offset)
            .map(|(key, _)| *key))
    }

    /// One of the two tables contains only exclusive field leases.
    pub(crate) fn check_disjoint(&self, binding: &Binding, claimant: &Claim) -> Result<(), Error> {
        if let Some(key) = self.intersect(binding)? {
            let (active, users) = &self.points[&key];
            return Err(Error::Overlap(Box::new(Overlap {
                active: active.clone(),
                owner: users[0].clone(),
                proposed: binding.clone(),
                claimant: claimant.clone(),
            })));
        }
        Ok(())
    }

    pub(crate) fn release_exclusive(&mut self, binding: &Binding) {
        let key = (Self::space(binding), binding.offset);
        if binding.access == Access::Exclusive
            && self
                .points
                .get(&key)
                .is_some_and(|(active, _)| active == binding)
        {
            self.points.remove(&key);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Binding, &[Claim])> {
        self.points
            .values()
            .map(|(binding, claims)| (binding, claims.as_slice()))
    }

    pub fn reserve(
        &mut self,
        image: [u8; 32],
        binding: &Binding,
        claim: Claim,
    ) -> Result<(), Error> {
        match binding.location {
            Location::Module {
                image_sha256,
                module_sha256,
            } => {
                if image_sha256 != image || image == [0; 32] || module_sha256 == [0; 32] {
                    return Err(Error::ImageMismatch);
                }
            }
            Location::Component { storage, instance } => {
                if storage == 0 || instance.world == 0 || instance.generation == 0 {
                    return Err(Error::StaleInstance);
                }
            }
        };
        if binding.representation.is_empty() || claim.alias.is_empty() {
            return Err(Error::InvalidBinding);
        }
        if let Some(key) = self.intersect(binding)? {
            let (active, users) = self.points.get_mut(&key).unwrap();
            if binding == active && binding.access == Access::Observe {
                users.push(claim);
                return Ok(());
            }
            return Err(Error::Overlap(Box::new(Overlap {
                active: active.clone(),
                owner: users[0].clone(),
                proposed: binding.clone(),
                claimant: claim,
            })));
        }
        self.points.insert(
            (Self::space(binding), binding.offset),
            (binding.clone(), vec![claim]),
        );
        Ok(())
    }

    /// Registration is quiescent throughout transfer. A failed adapter action
    /// must say whether it left the previous state intact. Any lost rollback
    /// proof prevents subsequent use of the registry.
    pub fn transition(&self, next: &Self, driver: &mut impl Driver) -> Result<(), Error> {
        // A second observer must not inherit a point whose live ownership
        // has changed since its original attachment.
        for (key, (point, users)) in &self.points {
            if let Some((other, next_users)) = next.points.get(key)
                && point == other
                && users != next_users
                && driver.retain(point, false)
                && let Err(failure) = driver.verify(point)
            {
                return Err(match failure {
                    Failure::Rejected(reason) => Error::Registration(reason),
                    Failure::Uncertain(reason) => Error::RestartRequired(vec![reason]),
                });
            }
        }
        let mut undo = Vec::new();
        for (from, to, attach) in [(self, next, false), (next, self, true)] {
            let mut entries = from.points.iter();
            while let Some((key, (point, users))) = if attach {
                entries.next()
            } else {
                entries.next_back()
            } {
                if to.points.get(key).is_some_and(|(other, next_users)| {
                    point == other && driver.retain(point, users == next_users)
                }) {
                    continue;
                }
                if let Err(failure) = driver.change(point, attach) {
                    let mut uncertain = matches!(failure, Failure::Uncertain(_));
                    let mut reasons = vec![failure.reason()];
                    for (binding, restore) in undo.into_iter().rev() {
                        if let Err(e) = driver.rollback(binding, restore) {
                            uncertain = true;
                            reasons.push(e.reason());
                        }
                    }
                    return Err(if uncertain {
                        Error::RestartRequired(reasons)
                    } else {
                        Error::Registration(reasons.remove(0))
                    });
                }
                undo.push((point, !attach));
            }
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Overlap {
    pub active: Binding,
    pub owner: Claim,
    pub proposed: Binding,
    pub claimant: Claim,
}

#[derive(Debug)]
pub enum Failure {
    /// No state changed.
    Rejected(String),
    /// The point's state after this attempt could not be established.
    Uncertain(String),
}

impl Failure {
    fn reason(self) -> String {
        match self {
            Self::Rejected(reason) | Self::Uncertain(reason) => reason,
        }
    }
}

/// One host-owned adapter per session. Verify the image, live representation,
/// instance, ownership and revision at each change, including rollback. Detach
/// only the owned observation. Never restore bytes to a replacement object.
pub trait Driver {
    fn change(&mut self, binding: &Binding, attach: bool) -> Result<(), Failure>;

    /// A provider-backed driver may transfer a shared point when the
    /// original adapter retires while observers remain.
    fn retain(&self, binding: &Binding, same_claims: bool) -> bool {
        binding.access == Access::Observe || same_claims
    }

    fn verify(&self, _: &Binding) -> Result<(), Failure> {
        Ok(())
    }

    fn rollback(&mut self, binding: &Binding, restore: bool) -> Result<(), Failure> {
        self.change(binding, restore)
    }
}

/// Pure package services have no physical points.
impl Driver for () {
    fn change(&mut self, _: &Binding, _: bool) -> Result<(), Failure> {
        Err(Failure::Rejected("No binding adapter".into()))
    }
}
