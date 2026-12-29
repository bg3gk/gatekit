//! Wasmi stream model. Both packages use this implementation in separate stores.
#[path = "streams/contract.rs"]
mod contract;
mod shop;

use contract::*;
use gatekit_sdk::{
    self as sdk,
    extensions::{
        Contract,
        consumer::{Listener, cancel},
        provider::{Context, Provider},
    },
    inapi::Error,
};
use shop::*;
use std::cell::Cell;

#[cfg(not(peer))]
declare!("sample/a/follow");
#[cfg(peer)]
declare!("sample/b/follow");

use follow::{Command, Status};
const FOLLOW: Contract<Command, Status> = sdk::extension!(follow, Fair, r#"{"mode":1}"#);

thread_local! {
    static FACTS: Cell<u64> = const { Cell::new(0) };
    static EDGES: Cell<u64> = const { Cell::new(0) };
    static STATE: Cell<Status> = Cell::new(Status::decode(&[0; Status::SIZE]).unwrap());
}

fn update(change: impl FnOnce(&mut Status)) {
    let mut s = STATE.get();
    change(&mut s);
    STATE.set(s);
}

struct Task;
impl Drop for Task {
    fn drop(&mut self) {
        update(|s| s.drops += 1);
    }
}

fn terminal(error: Error) -> Error {
    update(|s| s.error = error as u8);
    error
}

async fn follow(ctx: Context, cmd: Command, ready: Listener<Status>) -> Result<Status, Error> {
    match cmd.mode {
        STATUS => return Ok(STATE.get()),
        STOP_EVENTS | STOP_WATCH => {
            let id = if cmd.mode == STOP_EVENTS {
                FACTS.get()
            } else {
                EDGES.get()
            };
            cancel(id).await?;
            return Ok(STATE.get());
        }
        EVENTS | WATCH | CANCEL_IN_FLIGHT | OTHER_BIN | QUERY | WRITE_THEN_TRAP | TRAP | FUEL
        | MEMORY | ANOTHER_KEY | BEFORE_PARK | OLD_POSITION | WRITE_ONCE | AFTER_REJECTION => {}
        _ => return Err(Error::Invalid),
    }
    let _task = Task;
    let key = supplied::Bin {
        id: if cmd.mode == OTHER_BIN { 2 } else { 1 },
    };
    if cmd.mode == WATCH {
        let mut stream = SUPPLIED.observe(key, |value| value.quantity >= 20).await?;
        EDGES.set(ctx.call.id);
        update(|s| {
            s.initial = stream.initial().quantity;
            s.position = stream.cursor().position;
            s.token = stream.cursor().id;
        });
        ready.started(STATE.get())?;
        loop {
            let edge = stream.next().await.map_err(terminal)?;
            update(|s| {
                s.entries += u32::from(edge.entered);
                s.exits += u32::from(!edge.entered);
                s.transition = edge.value.quantity;
            });
        }
    }
    let mut stream = SUPPLIED.listen(key).await?;
    match cmd.mode {
        ANOTHER_KEY => {
            // Only the last reader opened by this task owns the active key.
            let _other = SUPPLIED.listen(supplied::Bin { id: 2 }).await?;
        }
        BEFORE_PARK | OLD_POSITION => {
            SUPPLY.request(supply::Add { amount: 7 }).await?;
            if cmd.mode == OLD_POSITION {
                let _newer = SUPPLIED.listen(key).await?;
            }
        }
        _ => {}
    }
    FACTS.set(ctx.call.id);
    update(|s| {
        s.position = stream.cursor().position;
        s.token = stream.cursor().id;
    });
    ready.started(STATE.get())?;
    if cmd.mode == AFTER_REJECTION {
        assert_eq!(stream.next().await.unwrap_err(), Error::Capacity);
        SUPPLY.request(supply::Add { amount: 7 }).await?;
        return Err(Error::Capacity);
    }
    loop {
        let fact = stream.next().await.map_err(terminal)?;
        assert_eq!(fact.cursor.world, ctx.call.world);
        assert_eq!(fact.cursor, stream.cursor());
        assert_eq!(fact.cursor.id, fact.cursor.session);
        update(|s| {
            s.facts += 1;
            s.total += fact.value.delta;
            s.position = fact.cursor.position;
            s.call = fact.call_id;
        });
        match cmd.mode {
            CANCEL_IN_FLIGHT if EDGES.get() != 0 => cancel(EDGES.replace(0)).await?,
            QUERY => {
                let value = STOCK.request(stock::Bin { id: 1 }).await?;
                update(|s| s.fresh = value.quantity);
            }
            WRITE_ONCE | WRITE_THEN_TRAP if STATE.get().facts == 1 => {
                let receipt = SUPPLY.request(supply::Add { amount: 7 }).await?;
                if cmd.mode == WRITE_THEN_TRAP {
                    core::arch::wasm32::unreachable();
                }
                update(|s| s.fresh = receipt.quantity);
            }
            TRAP => core::arch::wasm32::unreachable(),
            FUEL => loop {
                std::hint::spin_loop()
            },
            MEMORY => {
                std::hint::black_box(core::arch::wasm32::memory_grow::<0>(256));
            }
            _ => {}
        }
    }
}

fn reader() -> Provider<()> {
    let mut p = Provider::new(|_| {
        FACTS.set(0);
        EDGES.set(0);
        STATE.set(Status::decode(&[0; Status::SIZE]).unwrap());
    });
    p.listener(FOLLOW, follow);
    p
}

#[unsafe(no_mangle)]
pub extern "C" fn gatekit_provider(length: i32) -> i32 {
    #[cfg(peer)]
    {
        // The second package declares the event alone, without its query.
        sdk::wasm_provider!(length, (), reader, [follow], [supplied])
    }
    #[cfg(not(peer))]
    sdk::wasm_provider!(length, (), reader, [follow], [stock, supplied, supply])
}
