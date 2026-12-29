//! Request a Lantern Guild award from another package. See the Reputation
//! example for a complete exercise, including how to recover a lost reply.

#[path = "../reputation/contracts.rs"]
pub mod contracts;

use contracts::{CHANGE, READ, RESULT, change, read, result};
use gatekit_sdk::{
    extension,
    extensions::{
        Contract, Reference,
        provider::{Context, Provider},
    },
    inapi::Error,
    service,
};
use std::cell::Cell;

service! {
    pub mod award {
        operation: "gatekit/courier/award",
        generation: 1, side: "client", phase: "action",
        description: "Request an award under a fresh key. Set repeat to 1 to resend only after receiving the first ticket. Confirm a lost reply with gatekit/reputation/result.",
        request Request { key: u64, amount: i32, repeat: u8 },
        response Confirmation {
            ticket: u64, before: i32, original: i32, decided: i32, reason: u8,
            applied: u8, value: i32, revision: u64, votes: u32,
            observed: i32, observed_revision: u64, world: u64, uuid: [u8; 16], instance: u64
        }
    }
}

const AWARD: Contract<award::Request, award::Confirmation> =
    extension!(award, Cheat, r#"{"key":"1","amount":12,"repeat":1}"#);

async fn award(ctx: Context, input: award::Request) -> Result<award::Confirmation, Error> {
    if input.key == 0 || input.repeat > 1 {
        return Err(Error::Invalid);
    }
    // Pin each registration before issuing the action. A missing result
    // query should prevent dispatch, and replacement must invalidate it.
    let scores = READ.acquire().await?;
    let action = CHANGE.acquire().await?;
    let results = RESULT.acquire().await?;
    let query = read::Read { faction: 1 };
    let before = scores.send(query).await?;
    if before.world != ctx.call.world {
        return Err(Error::Stale);
    }
    let request = change::Change {
        world: before.world,
        uuid: before.uuid,
        instance: before.instance,
        revision: before.revision,
        amount: input.amount,
        key: input.key,
    };
    let ticket = action.send(request).await?;
    #[cfg(target_arch = "wasm32")]
    if cfg!(feature = "trap") {
        // Fault injection after acceptance. The supplier owns the receipt.
        core::arch::wasm32::unreachable();
    }
    if input.repeat == 1 && action.send(request).await? != ticket {
        return Err(Error::Changed);
    }
    let receipt = results.send(result::Lookup { key: input.key }).await?;
    let after = scores.send(query).await?;
    confirm(request, ticket, before, receipt, after)
}

fn confirm(
    request: change::Change,
    ticket: change::Ticket,
    before: read::Score,
    receipt: result::Outcome,
    after: read::Score,
) -> Result<award::Confirmation, Error> {
    if receipt.ticket != ticket.ticket
        || receipt.before != before.value
        || receipt.original != request.amount
        || receipt.applied > 1
        || before.revision.checked_add(u64::from(receipt.applied)) != Some(receipt.revision)
        || before.value.checked_add(if receipt.applied == 1 {
            receipt.decided
        } else {
            0
        }) != Some(receipt.value)
        || after.value != receipt.value
        || after.revision != receipt.revision
        || after.world != before.world
        || after.uuid != before.uuid
        || after.instance != before.instance
    {
        return Err(Error::Changed);
    }
    Ok(award::Confirmation {
        ticket: ticket.ticket,
        before: before.value,
        original: receipt.original,
        decided: receipt.decided,
        reason: receipt.reason,
        applied: receipt.applied,
        value: receipt.value,
        revision: receipt.revision,
        votes: receipt.votes,
        observed: after.value,
        observed_revision: after.revision,
        world: after.world,
        uuid: after.uuid,
        instance: after.instance,
    })
}

service! {
    pub mod check {
        operation: "gatekit/courier/check",
        generation: 1, side: "client", phase: "action",
        description: "Read and save a reference (1), use the saved reference (2), try an unknown operation (3) or an unavailable generation (4).",
        request Request { mode: u8 },
        response Score { value: i32, revision: u64 }
    }
}

const CHECK: Contract<check::Request, check::Score> = extension!(check, Fair, r#"{"mode":1}"#);

// Two optional imports with the same record layout as the real read.
// Neither should resolve to the current operation.
service! {
    pub mod missing {
        operation: "gatekit/reputation/missing",
        generation: 1, side: "client", phase: "query",
        description: "Read the controlled character's points in the Lantern Guild (faction 1).",
        request Read { faction: u8 },
        response Score { world: u64, uuid: [u8; 16], instance: u64, value: i32, revision: u64 }
    }
}
service! {
    pub mod future {
        operation: "gatekit/reputation/read",
        generation: 2, side: "client", phase: "query",
        description: "Read the controlled character's points in the Lantern Guild (faction 1).",
        request Read { faction: u8 },
        response Score { world: u64, uuid: [u8; 16], instance: u64, value: i32, revision: u64 }
    }
}
const MISSING: Contract<missing::Read, missing::Score> =
    extension!(missing, Fair, r#"{"faction":1}"#);
const FUTURE: Contract<future::Read, future::Score> = extension!(future, Fair, r#"{"faction":1}"#);

thread_local! {
    static SAVED: Cell<Option<Reference<read::Read, read::Score>>> = const { Cell::new(None) };
}

async fn check(_: Context, input: check::Request) -> Result<check::Score, Error> {
    let scores = match input.mode {
        1 => READ.acquire().await?,
        2 => SAVED.get().ok_or(Error::Unavailable)?,
        3 => {
            MISSING.acquire().await?;
            return Err(Error::Conflict);
        }
        4 => {
            FUTURE.acquire().await?;
            return Err(Error::Conflict);
        }
        _ => return Err(Error::Invalid),
    };
    let score = scores.send(read::Read { faction: 1 }).await?;
    if input.mode == 1 {
        SAVED.set(Some(scores));
    }
    Ok(check::Score {
        value: score.value,
        revision: score.revision,
    })
}

fn publications() -> Provider<()> {
    let mut provider = Provider::new(|_| ());
    provider.relay(AWARD, award);
    provider.relay(CHECK, check);
    provider
}

#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn gatekit_provider(length: i32) -> i32 {
    gatekit_sdk::wasm_provider!(
        length,
        (),
        publications,
        [award, check],
        [read, change, result, missing, future]
    )
}

#[test]
fn a_lost_action_reply_never_requests_a_repeat() {
    use gatekit_sdk::{
        extensions::{
            Call,
            consumer::resume,
            provider::{Reply, decode_catalog, decode_reply, encode_call},
        },
        services::Record,
    };

    fn encode<T: Record>(record: T) -> Vec<u8> {
        let mut bytes = vec![0; T::LAYOUT.size];
        record.encode(&mut bytes).unwrap();
        bytes
    }

    let mut guest = publications();
    let schemas = decode_catalog(&guest.process(&[]).unwrap()).unwrap();
    let call = Call {
        world: 1,
        id: 5,
        caller: "example/test".into(),
    };
    let input = award::Request {
        key: 1,
        amount: 12,
        repeat: 1,
    };
    let mut message = encode_call(0, &call, None, &encode(input), None).unwrap();
    let before = read::Score {
        world: 1,
        uuid: [1; 16],
        instance: 17,
        value: 0,
        revision: 0,
    };

    for (operation, token, response) in [
        (read::OPERATION, None, Ok(encode_handle(1))),
        (change::OPERATION, None, Ok(encode_handle(2))),
        (result::OPERATION, None, Ok(encode_handle(3))),
        (read::OPERATION, Some(1), Ok(encode(before))),
        (change::OPERATION, Some(2), Err(Error::Unavailable)),
    ] {
        let bytes = guest.process(&message).unwrap();
        let Reply::Request(request) = decode_reply(&schemas, 0, &bytes).unwrap() else {
            panic!("Expected a request for {operation}");
        };
        assert_eq!(request.schema.operation, operation);
        assert_eq!(request.handle, token.map(|id| (id, call.world)));
        message = resume(0, &call, response).unwrap();
    }
    let bytes = guest.process(&message).unwrap();
    assert_eq!(
        decode_reply(&schemas, 0, &bytes),
        Some(Reply::Rejected(Error::Unavailable))
    );

    fn encode_handle(id: u64) -> Vec<u8> {
        [id.to_le_bytes(), 1_u64.to_le_bytes()].concat()
    }
}
