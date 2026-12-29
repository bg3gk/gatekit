//! Scores and their receipts have one owner and one world lifetime.

use crate::{
    contracts::{change, read, result, score, written},
    history::vote,
    transform::adjust,
};
use gatekit_sdk::{
    extensions::{Contribution, Decision, Proposal, Reason},
    inapi::{Error, Target},
};
use std::collections::BTreeMap;

const INITIAL: i32 = 0;

// Keep every accepted key until world leave. Reject new changes at the
// limit instead of forgetting which requests have already taken effect.
const MAX_CHANGES: usize = 1024;
// A bounded, flat vote log avoids thousands of owner allocations and
// their destructors on the first metered call in the next world.
const MAX_VOTES: usize = 4096;

fn owner(name: &str) -> Result<[u8; 128], Error> {
    if name.is_empty() || name.contains('\0') {
        return Err(Error::Invalid);
    }
    let mut bytes = [0; 128];
    bytes
        .get_mut(..name.len())
        .ok_or(Error::Invalid)?
        .copy_from_slice(name.as_bytes());
    Ok(bytes)
}

fn recorded(item: &Contribution) -> Result<vote::Vote, Error> {
    let (kind, value) = match item.proposal {
        Proposal::Abstain => (0, 0),
        Proposal::Replace(value) => (1, value),
        Proposal::Cancel => (2, 0),
        Proposal::Invalid => (3, 0),
    };
    Ok(vote::Vote {
        owner: owner(&item.owner)?,
        token: item.token,
        kind,
        value,
    })
}

pub struct Ledger {
    world: u64,
    scores: BTreeMap<([u8; 16], u64), read::Score>,
    changes: BTreeMap<u64, Receipt>,
    votes: Vec<vote::Vote>,
}

struct Receipt {
    caller: [u8; 128],
    request: change::Change,
    outcome: result::Outcome,
    proposals: std::ops::Range<usize>,
}

pub enum Start {
    Replay(change::Ticket),
    Resolve(adjust::Snapshot),
}

impl Ledger {
    pub const fn new(world: u64) -> Self {
        Self {
            world,
            scores: BTreeMap::new(),
            changes: BTreeMap::new(),
            votes: Vec::new(),
        }
    }

    pub fn check(&self, world: u64) -> Result<(), Error> {
        if world == 0 || self.world != world {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn read(&self, target: Target) -> Result<read::Score, Error> {
        let Target {
            world,
            uuid,
            instance,
        } = target;
        self.check(world)?;
        Ok(self
            .scores
            .get(&(uuid, instance))
            .copied()
            .unwrap_or(read::Score {
                world,
                uuid,
                instance,
                value: INITIAL,
                revision: 0,
            }))
    }

    pub fn start(
        &self,
        caller: &str,
        req: change::Change,
        controlled: Target,
    ) -> Result<Start, Error> {
        self.check(req.world)?;
        if req.key == 0 {
            return Err(Error::Invalid);
        }
        if let Some(entry) = self.changes.get(&req.key) {
            if entry.caller != owner(caller)? || entry.request != req {
                return Err(Error::Conflict);
            }
            return Ok(Start::Replay(change::Ticket {
                ticket: entry.outcome.ticket,
            }));
        }
        if self.changes.len() >= MAX_CHANGES {
            return Err(Error::Capacity);
        }
        let score = self.read(controlled)?;
        if score.uuid != req.uuid || score.instance != req.instance {
            return Err(Error::NotControlled);
        }
        if score.revision != req.revision {
            return Err(Error::Changed);
        }
        Ok(Start::Resolve(adjust::Snapshot {
            uuid: req.uuid,
            instance: req.instance,
            revision: req.revision,
            before: score.value,
            original: req.amount,
        }))
    }

    pub fn finish(
        &mut self,
        caller: String,
        ticket: u64,
        req: change::Change,
        controlled: Target,
        decision: Decision,
        emit: impl FnOnce(written::Target, written::Fact, score::Score) -> Result<(), Error>,
    ) -> Result<change::Ticket, Error> {
        let snapshot = match self.start(&caller, req, controlled)? {
            Start::Replay(previous) => return Ok(previous),
            Start::Resolve(snapshot) => snapshot,
        };
        if decision.original != snapshot.original {
            return Err(Error::Invalid);
        }
        let caller = owner(&caller)?;
        if decision.proposals.len() > MAX_VOTES - self.votes.len() {
            return Err(Error::Capacity);
        }
        let records = decision
            .proposals
            .iter()
            .map(recorded)
            .collect::<Result<Vec<_>, _>>()?;
        let mut outcome = result::Outcome {
            ticket,
            before: snapshot.before,
            original: snapshot.original,
            decided: decision.value,
            reason: decision.reason as u8,
            applied: 0,
            value: snapshot.before,
            revision: snapshot.revision,
            votes: decision.proposals.len() as u32,
        };
        if !matches!(decision.reason, Reason::Cancelled | Reason::Invalid) {
            if let Some(value) = snapshot.before.checked_add(decision.value) {
                let revision = snapshot.revision.checked_add(1).ok_or(Error::Capacity)?;
                let Target {
                    world,
                    uuid,
                    instance,
                } = controlled;
                // Stage the event before changing the private ledger. Host
                // validates the complete reply and appends the event before
                // another call can read this instance.
                emit(
                    written::Target { uuid, instance },
                    written::Fact {
                        world,
                        uuid,
                        instance,
                        before: snapshot.before,
                        value,
                        revision,
                        key: req.key,
                        ticket,
                    },
                    score::Score { value, revision },
                )?;
                self.scores.insert(
                    (uuid, instance),
                    read::Score {
                        world,
                        uuid,
                        instance,
                        value,
                        revision,
                    },
                );
                outcome.applied = 1;
                outcome.value = value;
                outcome.revision = revision;
            } else {
                outcome.reason = 5;
            }
        }
        let first = self.votes.len();
        self.votes.extend(records);
        self.changes.insert(
            req.key,
            Receipt {
                caller,
                request: req,
                outcome,
                proposals: first..self.votes.len(),
            },
        );
        Ok(change::Ticket { ticket })
    }

    pub fn result(&self, key: u64) -> Result<result::Outcome, Error> {
        self.changes
            .get(&key)
            .map(|r| r.outcome)
            .ok_or(Error::Unavailable)
    }

    pub fn vote(&self, req: vote::Lookup) -> Result<vote::Vote, Error> {
        let entry = self.changes.get(&req.key).ok_or(Error::Unavailable)?;
        self.votes[entry.proposals.clone()]
            .get(req.index as usize)
            .copied()
            .ok_or(Error::Invalid)
    }
}

#[cfg(test)]
mod tests;
