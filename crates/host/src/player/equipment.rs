//! Resolve equipment proposals against a single immutable observation.
//! The engine provider retains the live row. A decision is not a write receipt.
mod inspector;
use super::{Context, developer, message};
use crate::{
    composition::{
        Contribution, Inputs, Policy, Preferences, Proposal, Selector, Snapshot, Target, Value,
    },
    contracts::{Instance, Operation, Owner, Side},
};
use gatekit_sdk::equipment::visibility::{
    self, GENERATION as VISIBILITY_GENERATION, OPERATION as VISIBILITY, Observation, Resolution,
};
use gatekit_sdk::equipment::withdraw::Withdrawal;
pub(crate) use inspector::semantic;
pub(super) use inspector::{keyboard, panel_open, refresh, shutdown, start};
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Default)]
pub(super) struct Equipment {
    sequence: AtomicU64,
    preferences: Mutex<Arc<Preferences>>,
    recent: inspector::History,
}

impl Equipment {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            preferences: Mutex::new(Arc::new(Preferences::open(path)?)),
            ..Self::default()
        })
    }
}

/// Correlate a provider's report with one specific, unexpired submission.
pub(super) fn acknowledge(
    provider: &Context,
    receipt: u64,
    applied: Option<bool>,
    observed: Option<bool>,
) -> bool {
    provider.services.equipment.recent.confirm(
        &owner(provider),
        provider.services.revision.load(Ordering::Acquire),
        receipt,
        applied,
        observed,
    )
}

pub(super) fn withdraw(provider: &Context, rows: &[Withdrawal]) -> bool {
    provider
        .services
        .equipment
        .recent
        .withdraw(&owner(provider), rows)
        && developer::withdraw(rows)
}

pub(super) fn subscribed(ctx: &Context) -> bool {
    ctx.contracts
        .imports
        .iter()
        .any(|import| import.operation == VISIBILITY && import.generation == VISIBILITY_GENERATION)
}

fn invalid(row: &Observation) -> bool {
    [row.world, row.subject, row.item, row.generation].contains(&0)
        || row.slot >= 4
        || row.proposal > 2
        || [row.visible, row.drawn, row.cinematic, row.dialogue]
            .iter()
            .any(|b| *b > 1)
}

fn owner(ctx: &Context) -> Owner {
    Owner {
        package: ctx.id.clone(),
        generation: ctx.generation(),
    }
}

fn offer(ctx: &Context, value: bool) -> Contribution {
    Contribution {
        generation: ctx.generation(),
        revision: ctx.revision(),
        proposal: Proposal::Replace(Value::Flag(value)),
    }
}

fn proposals(bytes: &[u8]) -> io::Result<Vec<Option<bool>>> {
    bytes
        .chunks(Resolution::SIZE)
        .map(|record| match Resolution::decode(record) {
            Some(Resolution {
                choice: 0,
                receipt: 0,
            }) => Ok(None),
            Some(Resolution { choice, receipt: 0 }) if choice <= 2 => Ok(Some(choice == 2)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid visibility proposal",
            )),
        })
        .collect()
}

pub(super) fn resolve(
    provider: &Context,
    op: &Operation,
    request: usize,
    response: usize,
    bytes: &[u8],
) -> Option<Vec<u8>> {
    if op.operation != visibility::OPERATION
        || op.generation != visibility::GENERATION
        || provider.bindings.is_none()
        || request != Observation::SIZE
        || response != Resolution::SIZE
        || bytes.len() / request > 256
        || !bytes.len().is_multiple_of(request)
    {
        return None;
    }
    let rows = bytes
        .chunks_exact(request)
        .map(Observation::decode)
        .collect::<Option<Vec<_>>>()?;
    if rows.is_empty() || rows.iter().any(invalid) {
        return None;
    }
    let service = &provider.services.equipment;
    let endpoints = provider.services.endpoints.get()?;
    let mut generation = provider.services.revision.load(Ordering::Acquire);
    developer::visibility(&rows);
    let mut failures = Vec::new();
    let mut replies = Vec::new();
    // Route outside listeners only. The provider retains its own proposals,
    // observations, receipts and withdrawals even with no selected consumer.
    let available = provider.services.routes.allows(&provider.id, op);
    let mut snapshot = None;
    for &ctx in endpoints {
        if !available
            || !ctx.active.load(Ordering::Acquire)
            || !std::sync::Arc::ptr_eq(&ctx.services, &provider.services)
            || !subscribed(ctx)
        {
            continue;
        }
        if ctx.release.manifest.is_wasm() {
            // Contributors see the same original slot and cannot inspect
            // the provider's intent or manufacture a Host receipt.
            let input = snapshot.get_or_insert_with(|| {
                let mut input = vec![0; bytes.len()];
                for (dst, &row) in input.chunks_exact_mut(request).zip(&rows) {
                    Observation { proposal: 0, ..row }.encode(dst).unwrap();
                }
                input
            });
            let mut guard = ctx.guest.try_lock().ok()?;
            let guest = guard.as_mut()?;
            let result =
                guest.apply_checked(op, input, response * rows.len(), |bytes| proposals(&bytes));
            drop(guard);
            match result {
                Ok(Some(values)) => replies.push((ctx, values)),
                Ok(None) => {}
                Err(error) => {
                    // Only our own handler retirement may advance this snapshot.
                    let next = generation.checked_add(1)?;
                    ctx.services
                        .revision
                        .compare_exchange(generation, next, Ordering::AcqRel, Ordering::Acquire)
                        .ok()?;
                    generation = next;
                    let error = format!("Visibility handler disabled: {error}");
                    message(&ctx.home, &error);
                    failures.push((owner(ctx), error));
                }
            }
        }
    }
    if provider.services.revision.load(Ordering::Acquire) != generation {
        return None;
    }
    let mut output = vec![0; response * rows.len()];
    let preferences = service.preferences.lock().ok()?.clone();
    let rules = endpoints
        .iter()
        .filter(|ctx| ctx.active.load(Ordering::Acquire))
        .flat_map(|ctx| ctx.rules.iter())
        .collect::<Vec<_>>();
    for (i, row) in rows.iter().enumerate() {
        if row.drawn != 0 {
            service
                .recent
                .clear_slot(&owner(provider), &Withdrawal::from(row));
            continue;
        }
        let mut contributions = BTreeMap::new();
        if row.proposal != 0 {
            contributions.insert(provider.id.clone(), offer(provider, row.proposal == 2));
        }
        for (ctx, values) in &replies {
            if let Some(value) = values[i] {
                contributions.insert(ctx.id.clone(), offer(ctx, value));
            }
        }
        let target = Target {
            selector: Selector {
                operation: op.clone(),
                side: Side::Client,
                phase: visibility::PHASE.into(),
                property: "visible".into(),
                scene: if row.dialogue != 0 {
                    "Dialogue"
                } else if row.cinematic != 0 {
                    "Cinematic"
                } else {
                    "Gameplay"
                }
                .into(),
                slot: gatekit_sdk::equipment::VISIBILITY_SLOTS[row.slot as usize].into(),
                view: row.view.to_string(),
                policy: Policy::Exclusive,
            },
            provider: owner(provider),
            provider_revision: generation,
            instance: Instance {
                world: row.world,
                entity: row.subject,
                model: row.model,
                skeleton: row.skeleton,
                generation: row.generation,
            },
            item: row.item,
            camera: row.camera,
        };
        let baseline = Snapshot {
            value: Value::Flag(row.visible != 0),
            revision: row.generation,
        };
        let mut inputs = Inputs {
            sequence: service.sequence.fetch_add(1, Ordering::Relaxed) + 1,
            epoch: Some(row.world),
            target,
            evidence: Vec::new(),
            baseline: baseline.clone(),
            before: baseline,
            contributions,
            failures: failures.clone(),
            preference: None,
            compatibility: Vec::new(),
        };
        inputs.select(&preferences, rules.iter().copied());
        let decision = inputs.resolve();
        let choice = match decision.value {
            Some(Value::Flag(false)) => 1,
            Some(Value::Flag(true)) => 2,
            _ => 0,
        };
        Resolution {
            choice,
            receipt: inputs.sequence,
        }
        .encode(&mut output[i * response..(i + 1) * response])?;
        service.recent.record(inputs);
    }
    (provider.services.revision.load(Ordering::Acquire) == generation).then_some(output)
}
