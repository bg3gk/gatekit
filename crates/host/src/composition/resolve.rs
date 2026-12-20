use super::*;

pub(crate) fn agreement<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|v| v == first).then_some(first)
}

impl Policy {
    pub(super) fn accepts(&self, baseline: &Value) -> bool {
        match (self, baseline) {
            (Self::Exclusive, Value::Flag(_) | Value::Integer(_) | Value::Name(_))
            | (Self::Cancellable, Value::Pending) => true,
            (Self::Membership { member }, Value::Flag(_)) => !member.is_empty(),
            (Self::Add { unit, min, max }, Value::Integer(n)) => {
                !unit.is_empty() && min <= n && n <= max
            }
            (Self::Ordered, Value::Steps(steps)) => steps.is_empty(),
            _ => false,
        }
    }

    pub(super) fn valid(&self, baseline: &Value, proposal: &Proposal) -> bool {
        match (self, proposal) {
            (_, Proposal::Observe)
            | (Self::Cancellable, Proposal::Veto)
            | (Self::Add { .. }, Proposal::Delta(_)) => true,
            (Self::Exclusive | Self::Membership { .. }, Proposal::Replace(v)) => {
                std::mem::discriminant(v) == std::mem::discriminant(baseline)
                    && !matches!(v, Value::Name(name) if name.len() > 4096)
            }
            (Self::Ordered, Proposal::Step(step)) => (1..=4096).contains(&step.len()),
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reason {
    NoProposals,
    Agreement,
    Combined,
    Cancelled,
    Allowed,
    Player,
    Compatibility,
    ConflictingRules,
    Disagreement,
    OrderRequired,
    OutOfBounds,
    InvalidInputs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    /// None requests checked release to the original state. This field never
    /// stands in for an acknowledgement or an independent observation.
    pub value: Option<Value>,
    pub reason: Reason,
    /// For ordered effects this is the actual execution order.
    pub accepted: Vec<String>,
    pub preference: Option<RuleStatus>,
    /// Entries correspond to the compatibility rules retained in Inputs.
    pub compatibility: Vec<RuleStatus>,
}

impl Inputs {
    pub(super) fn participants(&self) -> BTreeSet<&str> {
        self.contributions
            .iter()
            .filter_map(|(id, c)| (c.proposal != Proposal::Observe).then_some(id.as_str()))
            .collect()
    }

    /// Offered alternatives for a replacement. For ordered effects the
    /// inspector supplies a complete permutation of the contributing IDs.
    pub fn choices(&self) -> Vec<Choice> {
        let ids = self.participants();
        if ids.len() < 2 {
            return vec![];
        }
        match &self.target.selector.policy {
            Policy::Cancellable => vec![],
            Policy::Exclusive | Policy::Membership { .. } => std::iter::once(Choice::Baseline)
                .chain(ids.into_iter().map(|id| Choice::Prefer(id.to_owned())))
                .collect(),
            Policy::Ordered | Policy::Add { .. } => vec![Choice::Baseline],
        }
    }

    pub fn resolve(&self) -> Decision {
        let ids = self.participants();
        let preference = self.preference.as_ref().map(|p| p.status(self, &ids));
        let compatibility = self
            .compatibility
            .iter()
            .map(|c| c.status(self, &ids))
            .collect::<Vec<_>>();
        let choice = if preference == Some(RuleStatus::Eligible) {
            self.preference
                .as_ref()
                .map(|p| (Reason::Player, p.choice.clone()))
        } else {
            let mut applicable = self
                .compatibility
                .iter()
                .zip(&compatibility)
                .filter(|(_, status)| **status == RuleStatus::Eligible)
                .filter_map(|(rule, _)| rule.choice());
            applicable.next().map(|first| {
                if applicable.all(|c| c == first) {
                    (Reason::Compatibility, first)
                } else {
                    (Reason::ConflictingRules, Choice::Baseline)
                }
            })
        };
        let mut decision = Decision {
            preference,
            compatibility,
            value: None,
            reason: Reason::NoProposals,
            accepted: Vec::new(),
        };
        let policy = &self.target.selector.policy;
        let baseline = &self.baseline.value;
        if !policy.accepts(baseline)
            || self.contributions.len() > 256
            || self
                .contributions
                .values()
                .any(|c| !policy.valid(baseline, &c.proposal))
        {
            decision.reason = Reason::InvalidInputs;
            return decision;
        }
        if ids.is_empty() && !matches!(policy, Policy::Cancellable) {
            return decision;
        }
        let all = || ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let proposal = |id: &str| &self.contributions[id].proposal;
        match policy {
            Policy::Cancellable => {
                decision.value = Some(Value::Flag(!ids.is_empty()));
                decision.reason = if ids.is_empty() {
                    Reason::Allowed
                } else {
                    Reason::Cancelled
                };
                decision.accepted = all();
            }
            Policy::Exclusive | Policy::Membership { .. } => {
                let Proposal::Replace(value) =
                    (if let Some(common) = agreement(ids.iter().map(|id| proposal(id))) {
                        decision.reason = Reason::Agreement;
                        common
                    } else if let Some((reason, Choice::Prefer(id))) = choice.as_ref() {
                        decision.reason = *reason;
                        proposal(id)
                    } else {
                        decision.reason = choice.map_or(Reason::Disagreement, |(reason, _)| reason);
                        return decision;
                    })
                else {
                    unreachable!("checked replacement")
                };
                decision.value = Some(value.clone());
                decision.accepted = ids
                    .into_iter()
                    .filter_map(|id| match proposal(id) {
                        Proposal::Replace(v) if v == value => Some(id.to_owned()),
                        _ => None,
                    })
                    .collect();
            }
            Policy::Add { min, max, .. } => {
                if let Some((reason, Choice::Baseline)) = choice {
                    decision.reason = reason;
                    return decision;
                }
                let Value::Integer(origin) = baseline else {
                    unreachable!("checked integer")
                };
                // The 256 signed 64-bit deltas fit i128 even when an
                // intermediate value would exceed the final i64 range.
                let sum = ids.iter().fold(i128::from(*origin), |sum, id| {
                    let Proposal::Delta(delta) = proposal(id) else {
                        unreachable!("checked delta")
                    };
                    sum + i128::from(*delta)
                });
                if (i128::from(*min)..=i128::from(*max)).contains(&sum) {
                    decision.value = Some(Value::Integer(sum as i64));
                    decision.reason = Reason::Combined;
                    decision.accepted = all();
                } else {
                    decision.reason = Reason::OutOfBounds;
                }
            }
            Policy::Ordered => {
                let (reason, order) = match choice {
                    Some((reason, Choice::Order(order))) => (reason, order),
                    Some((reason, _)) => {
                        decision.reason = reason;
                        return decision;
                    }
                    None if ids.len() == 1 => (Reason::Agreement, all()),
                    None => {
                        decision.reason = Reason::OrderRequired;
                        return decision;
                    }
                };
                let steps = order
                    .iter()
                    .map(|id| {
                        let Proposal::Step(step) = proposal(id) else {
                            unreachable!("checked step")
                        };
                        step.clone()
                    })
                    .collect();
                decision.value = Some(Value::Steps(steps));
                decision.reason = reason;
                decision.accepted = order;
            }
        }
        decision
    }
}
