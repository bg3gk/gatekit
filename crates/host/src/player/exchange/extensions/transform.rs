//! Resolve one immutable snapshot per action. Contributions are exclusive
//! replacements, not deltas. No arithmetic or package order breaks a tie.
use super::*;

pub(super) fn resolve(
    invocation: &Invocation,
    schema: &Schema,
    token: u64,
    input: &[u8],
) -> Result<Decision> {
    let original = schema.original(input).ok_or(Error::Invalid)?;
    let provider = &invocation.provider;
    let point = provider.lookup(schema)?;
    if point.token != token {
        return Err(Error::Stale);
    }
    let rules = invocation
        .session
        .scripts
        .rules(invocation.call.world, token)?;
    invocation
        .point
        .set((point, rules))
        .map_err(|_| Error::Busy)?;
    let op = contract(schema);
    let mut handlers = Vec::new();
    // Installed routes were resolved at startup. A publisher introduced
    // later can satisfy only an explicit optional import in its namespace.
    if match provider {
        Endpoint::Package(ctx) => ctx.services.routes.allows(&ctx.id, &op),
        Endpoint::Script(_) => true,
    } {
        for &ctx in invocation.session.extension_endpoints() {
            if !ctx.active.load(Ordering::Acquire)
                || !ctx.contracts.imports.iter().any(|i| {
                    i.operation == op.operation
                        && i.generation == op.generation
                        && (i.optional || matches!(provider, Endpoint::Package(_)))
                })
            {
                continue;
            }
            let state = ctx.registered.try_read().map_err(|_| Error::Busy)?;
            if let Some(slot) = state.handlers.get(&op).and_then(Slot::extension) {
                if &slot.schema != schema {
                    return Err(Error::Invalid);
                }
                if handlers.len() == MAX_PROPOSALS {
                    return Err(Error::Capacity);
                }
                handlers.push((Endpoint::Package(ctx), slot.clone()));
            }
        }
    }
    for rule in &invocation.point.get().unwrap().1 {
        if handlers.len() == MAX_PROPOSALS {
            return Err(Error::Capacity);
        }
        let slot = rule.inspect(|state, generation| {
            state
                .handlers
                .get(&op)
                .and_then(Slot::extension)
                .filter(|slot| slot.current(generation) && &slot.schema == schema)
                .cloned()
                .ok_or(Error::Stale)
        })?;
        handlers.push((rule.clone(), slot));
    }
    // Canonical order makes traces comparable, independent of load order.
    handlers.sort_unstable_by(|(a, _), (b, _)| a.id().cmp(b.id()));
    let mut proposals = Vec::with_capacity(handlers.len());
    if !handlers.is_empty() {
        let call = Call {
            caller: provider.id().to_owned(),
            id: invocation.call.id,
            world: invocation.call.world,
        };
        let mut request = call.encode().ok_or(Error::Invalid)?;
        request.extend_from_slice(input);
        for (endpoint, slot) in handlers {
            invocation.current()?;
            if let Endpoint::Package(ctx) = &endpoint
                && !live(ctx, slot.generation)
            {
                return Err(Error::Stale);
            }
            let proposal = if let Some(handler) = slot.handler {
                let ctx = endpoint.package()?;
                let mut out = [u8::MAX; 5];
                PROPOSING.set(true);
                let status = ctx.call(SERVING, call.world, || unsafe {
                    handler(request.as_ptr(), request.len(), out.as_mut_ptr(), out.len())
                });
                PROPOSING.set(false);
                if status == 0 {
                    Proposal::decode(&out)
                } else {
                    Proposal::Invalid
                }
            } else {
                let mut guard = endpoint.guest().try_lock().map_err(|_| Error::Busy)?;
                let Some(proposal) = guard.as_mut().ok_or(Error::Stale)?.propose(&op, &request)
                else {
                    continue;
                };
                proposal.unwrap_or_else(|error| {
                    endpoint.fail_rule(error);
                    Proposal::Invalid
                })
            };
            if let Endpoint::Package(ctx) = &endpoint
                && !live(ctx, slot.generation)
            {
                return Err(Error::Stale);
            }
            proposals.push(Contribution {
                owner: endpoint.id().to_owned(),
                token: slot.token,
                proposal,
            });
        }
    }
    invocation.current()?;
    Ok(decide(original, schema.cancel, proposals))
}

pub(in crate::player) fn decide(
    original: i32,
    cancel: bool,
    proposals: Vec<Contribution>,
) -> Decision {
    let mut replacement = None;
    let mut conflict = false;
    let mut cancelled = false;
    let mut invalid = false;
    for p in &proposals {
        match p.proposal {
            Proposal::Abstain => {}
            Proposal::Replace(value) => {
                conflict |= *replacement.get_or_insert(value) != value;
            }
            Proposal::Cancel if cancel => cancelled = true,
            Proposal::Cancel | Proposal::Invalid => invalid = true,
        }
    }
    let (value, reason) = if invalid {
        (original, Reason::Invalid)
    } else if cancelled {
        (original, Reason::Cancelled)
    } else if conflict {
        (original, Reason::Conflict)
    } else if let Some(value) = replacement {
        (value, Reason::Replaced)
    } else {
        (original, Reason::Original)
    };
    Decision {
        original,
        value,
        reason,
        proposals,
    }
}
