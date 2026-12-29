//! The Lantern Guild is local to this example. Its points never alter a
//! BG3 faction, game resource or save. See README.md for the full exercise.

mod contracts;
#[path = "vote.rs"]
mod history;
mod state;
#[path = "adjust.rs"]
mod transform;

use contracts::{CHANGE, READ, RESULT, SCORE, WRITTEN, change, read, score};
use gatekit_sdk::{
    extensions::{
        Decision,
        provider::{Change, Context, Plan, Provider},
    },
    inapi::{Error, Target},
};
use history::VOTE;
use state::{Ledger, Start};
use transform::{ADJUST, adjust};

fn controlled(ctx: &Context) -> Result<Target, Error> {
    ctx.controlled.ok_or(Error::Unavailable)
}

fn read_points(ledger: &Ledger, ctx: Context, req: read::Read) -> Result<read::Score, Error> {
    if req.faction != 1 {
        return Err(Error::Invalid);
    }
    ledger.read(controlled(&ctx)?)
}

fn read_score(ledger: &Ledger, ctx: Context, req: score::Target) -> Result<score::Score, Error> {
    let entry = ledger.read(Target {
        world: ctx.call.world,
        uuid: req.uuid,
        instance: req.instance,
    })?;
    Ok(score::Score {
        value: entry.value,
        revision: entry.revision,
    })
}

fn prepare(
    ledger: &Ledger,
    ctx: &Context,
    req: change::Change,
) -> Result<Plan<adjust::Snapshot, change::Ticket>, Error> {
    Ok(
        match ledger.start(&ctx.call.caller, req, controlled(ctx)?)? {
            Start::Replay(ticket) => Plan::Replay(ticket),
            Start::Resolve(snapshot) => Plan::Resolve(snapshot),
        },
    )
}

fn apply(
    ledger: &mut Ledger,
    ctx: Context,
    req: change::Change,
    decision: Decision,
) -> Change<change::Ticket> {
    let current = controlled(&ctx)?;
    let mut event = None;
    let ticket = ledger.finish(
        ctx.call.caller,
        ctx.call.id,
        req,
        current,
        decision,
        |key, fact, score| {
            event = Some(WRITTEN.stage(key, fact, score)?);
            Ok(())
        },
    )?;
    Ok((ticket, event))
}

fn publications() -> Provider<Ledger> {
    let mut provider = Provider::new(Ledger::new);
    provider.query(READ, read_points);
    provider.query(RESULT, |ledger, _, req| ledger.result(req.key));
    provider.query(VOTE, |ledger, _, req| ledger.vote(req));
    provider.query(SCORE, read_score);
    provider.watched(WRITTEN);
    provider.transformed(CHANGE, ADJUST, prepare, apply);
    provider
}

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn gatekit_provider(length: i32) -> i32 {
    use contracts::{result, written};
    use history::vote;
    let size = gatekit_sdk::wasm_provider!(
        length,
        Ledger,
        publications,
        [read, result, vote, score, written, adjust, change]
    );
    #[cfg(feature = "bad-schema")]
    if length == 0 && size > 0 {
        // Simulate an incompatible package that changed a signed score to
        // an unsigned one without changing its operation ID or record size.
        let offset = gatekit_sdk::services::wasm::gatekit_buffer() as *mut u8;
        // SAFETY: dispatch returned a catalog in the SDK scratch area.
        let catalog = unsafe { std::slice::from_raw_parts_mut(offset, size as usize) };
        let index = catalog
            .windows(3)
            .position(|bytes| bytes == b"i32")
            .unwrap();
        catalog[index] = b'u';
    }
    #[cfg(any(feature = "trap", feature = "invalid-reply", feature = "fuel"))]
    if size
        == (2
            + change::Ticket::SIZE
            + written::Target::SIZE
            + written::Fact::SIZE
            + score::Score::SIZE) as i32
    {
        // The ledger has changed and the complete write is already in
        // scratch. None of it may escape on a fault or a short reply.
        #[cfg(feature = "trap")]
        core::arch::wasm32::unreachable();
        #[cfg(feature = "fuel")]
        loop {
            core::hint::spin_loop();
        }
        #[cfg(feature = "invalid-reply")]
        return size - 1;
    }
    size
}

// Distinguish the replacement artifact without altering the service contract.
#[cfg(all(target_arch = "wasm32", feature = "replacement"))]
#[used]
#[unsafe(link_section = "reputation.build")]
static BUILD: [u8; 1] = [2];
