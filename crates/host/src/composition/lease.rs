use super::*;
use crate::Sample;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot<T = Value> {
    pub value: T,
    /// Must advance on every write including same-value writes and authority changes.
    pub revision: u64,
}

impl From<Sample> for Snapshot<bool> {
    fn from(sample: Sample) -> Self {
        Self {
            value: sample.visible,
            revision: sample.revision,
        }
    }
}

impl From<Snapshot<bool>> for Sample {
    fn from(sample: Snapshot<bool>) -> Self {
        Self {
            visible: sample.value,
            revision: sample.revision,
        }
    }
}

/// The provider owns the compare-and-write boundary. The lease only survives
/// while a fresh read still agrees with the exact acknowledgement.
pub(crate) struct Lease<T> {
    pub(super) owned: Option<(Snapshot<T>, Snapshot<T>)>,
    pub(crate) quarantine: Option<String>,
}

impl<T> Default for Lease<T> {
    fn default() -> Self {
        Self {
            owned: None,
            quarantine: None,
        }
    }
}

impl<T: Clone + Eq> Lease<T> {
    pub(crate) fn invalidate(&mut self, sample: &Snapshot<T>) -> bool {
        if self
            .owned
            .as_ref()
            .is_some_and(|(_, expected)| sample != expected)
        {
            self.owned = None;
            return true;
        }
        false
    }

    pub(super) fn baseline<'a>(&'a self, before: &'a Snapshot<T>) -> &'a Snapshot<T> {
        self.owned.as_ref().map_or(before, |(baseline, _)| baseline)
    }

    pub(crate) fn apply(
        &mut self,
        before: &Snapshot<T>,
        decision: Option<&T>,
        submit: impl FnOnce(&T) -> Result<Snapshot<T>, DispatchError>,
    ) -> Option<Result<Snapshot<T>, DispatchError>> {
        if self.quarantine.is_some() {
            return None;
        }
        let baseline = self.baseline(before);
        let target = decision.unwrap_or(&baseline.value);
        if target == &before.value {
            if decision.is_none() {
                self.owned = None;
            }
            return None;
        }
        let ack = submit(target);
        let suspension = match &ack {
            Ok(sample) if sample.value != *target || sample.revision <= before.revision => {
                Some("Provider acknowledgement violates the write contract.".to_owned())
            }
            Err(DispatchError::UnknownCompletion(reason)) => {
                Some(format!("Completion is unknown. {reason}"))
            }
            Err(DispatchError::Rejected(_)) => return Some(ack),
            Ok(sample) => {
                self.owned = decision.map(|_| (baseline.clone(), sample.clone()));
                return Some(ack);
            }
        };
        self.owned = None;
        self.quarantine = suspension;
        Some(ack)
    }
}
