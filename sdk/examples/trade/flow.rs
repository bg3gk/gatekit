//! Follow a single offer on a worker. Only Watch supplies candidate changes.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{
        Error, Trade, TradeAction, TradeClient, TradeLocation::*, TradeMode, TradeRow, TradeStatus,
        TradeTicket, TradeWatch,
    },
};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Trial = fn(&Barter) -> Result<(), Error>;
static PLUGIN: OnceLock<(Client, Trial)> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);

pub struct Barter {
    pub api: TradeClient,
    watch: TradeWatch,
    deadline: Instant,
}

pub fn note(message: impl std::fmt::Display) {
    if let Some((client, _)) = PLUGIN.get()
        && !STOP.load(Ordering::Acquire)
    {
        client.log(&format!("trade pid={} {message}", std::process::id()));
    }
}

// Busy permits collecting again. A timeout says nothing about an action's effect.
fn collect<T>(until: Instant, op: impl Fn() -> Result<T, Error>) -> Result<T, Error> {
    while !STOP.load(Ordering::Acquire) && Instant::now() < until {
        match op() {
            Err(Error::Busy) => thread::sleep(Duration::from_millis(8)),
            result => return result,
        }
    }
    Err(Error::OutcomeUnknown)
}

pub fn empty(page: &Trade) -> bool {
    page.mode == TradeMode::Barter
        && page.character_total == 0
        && page.trader_total == 0
        && page
            .rows
            .iter()
            .all(|r| matches!(r.location, Party | Trader))
}

pub fn single_offer(page: &Trade) -> Option<&TradeRow> {
    let mut rows = page
        .rows
        .iter()
        .filter(|r| matches!(r.location, CharacterOffer | TraderOffer));
    let row = rows.next()?;
    (rows.next().is_none()
        && row.location == TraderOffer
        && row.movable
        && row.quantity == 1
        && row.price > 0
        && page.trader_total == row.price
        && page.character_total == 0)
        .then_some(row)
}

// Ignore visual order and slot reassignment. Preserve all item and owner identities.
fn contents<'a>(
    page: &'a Trade,
    except: Option<&str>,
) -> Vec<(u8, &'a str, &'a str, u64, i32, i32)> {
    let mut rows: Vec<_> = page
        .rows
        .iter()
        .filter(|r| except != Some(r.item.as_str()))
        .map(|r| {
            (
                r.location as u8,
                r.owner.as_str(),
                r.item.as_str(),
                r.instance,
                r.quantity,
                r.price,
            )
        })
        .collect();
    rows.sort_unstable();
    rows
}

pub fn action(page: &Trade, item: &TradeRow) -> Result<TradeAction, Error> {
    let mut rows = page.rows.iter().filter(|r| r.item == item.item);
    let row = rows.next().ok_or(Error::Stale)?;
    if rows.next().is_some()
        || row.instance != item.instance
        || row.owner != page.trader
        || !row.movable
        || row.quantity != 1
        || row.price != item.price
        || row.price <= 0
    {
        return Err(Error::Changed);
    }
    Ok(TradeAction {
        revision: page.revision,
        player: page.player,
        item: row.item.clone(),
        instance: row.instance,
        location: row.location,
    })
}

impl Barter {
    pub fn observation(&self) -> Result<Option<Trade>, Error> {
        loop {
            let observed = collect(self.deadline, || self.api.next(self.watch));
            let start = Instant::now();
            let direct = collect(self.deadline, || self.api.read());
            note(format_args!(
                "watch={:?} read={:?} read_us={}",
                observed.as_ref().map(|p| p.as_ref().map(|v| v.revision)),
                direct.as_ref().map(|p| p.as_ref().map(|v| v.revision)),
                start.elapsed().as_micros()
            ));
            // A separate source read can overtake a queued update.
            match (observed, direct) {
                (Err(Error::Unavailable | Error::NotControlled), Ok(_))
                | (Ok(_), Err(Error::Unavailable | Error::NotControlled))
                | (
                    Err(Error::Unavailable | Error::NotControlled),
                    Err(Error::Unavailable | Error::NotControlled),
                ) => continue,
                (Err(e), _) | (_, Err(e)) => return Err(e),
                (Ok(event), Ok(read)) if event == read => return Ok(read),
                _ => continue,
            }
        }
    }

    pub fn wait_for(
        &self,
        base: &mut Trade,
        offered: bool,
        target: Option<&TradeRow>,
    ) -> Result<Trade, Error> {
        // Stock can arrive after the trade page and its first inventory.
        // Follow the most recent empty state only before the first external
        // move. Freeze it once either offer or total has changed.
        let mut opening = offered && target.is_none();
        loop {
            let page = self.observation()?.ok_or(Error::Stale)?;
            if page.world != base.world
                || page.player != base.player
                || page.trader != base.trader
                || page.character != base.character
                || page.mode != TradeMode::Barter
            {
                return Err(Error::Stale);
            }
            if opening && empty(&page) {
                *base = page;
                continue;
            }
            opening = false;
            if page.party_gold != base.party_gold || page.trader_gold != base.trader_gold {
                return Err(Error::Changed);
            }
            // The offer list and its total can arrive separately.
            note(format_args!(
                "revision={} rows={} totals={}/{} funds={}/{}",
                page.revision,
                page.rows.len(),
                page.character_total,
                page.trader_total,
                page.party_gold,
                page.trader_gold
            ));
            if offered {
                if let Some(row) = single_offer(&page)
                    && target.is_none_or(|wanted| {
                        wanted.item == row.item && wanted.instance == row.instance
                    })
                    && action(base, row).is_ok()
                    && action(&page, row).is_ok()
                    && contents(&page, Some(&row.item)) == contents(base, Some(&row.item))
                {
                    return Ok(page);
                }
            } else if empty(&page)
                && contents(&page, None) == contents(base, None)
                && target.is_none_or(|wanted| action(&page, wanted).is_ok())
            {
                return Ok(page);
            }
        }
    }

    pub fn dispatched(&self, ticket: TradeTicket) -> Result<(), Error> {
        let status = collect(self.deadline, || match self.api.status(ticket)? {
            TradeStatus::Pending => Err(Error::Busy),
            other => Ok(other),
        })?;
        note(format_args!("ticket={} status={status:?}", ticket.id));
        match status {
            TradeStatus::Dispatched => Ok(()),
            TradeStatus::Rejected(e) => Err(e),
            _ => Err(Error::OutcomeUnknown),
        }
    }
}

fn run(client: Client, trial: Trial) -> Result<(), Error> {
    let api = client.game().trade();
    let deadline = Instant::now() + Duration::from_secs(900);
    let watch = collect(deadline, || match api.watch() {
        Err(Error::NoWorld) => Err(Error::Busy),
        result => result,
    })?;
    note(format_args!("start watch={}", watch.id));
    let result = trial(&Barter {
        api,
        watch,
        deadline,
    });
    let stop = collect(Instant::now() + Duration::from_secs(1), || api.stop(watch));
    note(format_args!(
        "stop watch={} result={stop:?} trial={result:?}",
        watch.id
    ));
    stop?;
    let after = collect(Instant::now() + Duration::from_secs(1), || api.next(watch));
    note(format_args!(
        "after stop={:?}",
        after.as_ref().map(|p| p.is_some())
    ));
    if after != Err(Error::Stale) {
        return Err(Error::Changed);
    }
    result
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    // SAFETY: Host keeps this event alive during delivery.
    let (Some(&(client, trial)), Some(event)) = (PLUGIN.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    if event.kind == sdk::SHUTDOWN {
        STOP.store(true, Ordering::Release);
    } else if event.kind == sdk::READY
        && thread::Builder::new()
            .name("Barter".into())
            .spawn(move || note(format_args!("finished {:?}", run(client, trial))))
            .is_err()
    {
        client.log("trade worker unavailable");
    }
}

pub unsafe fn init(api: *const sdk::Api, trial: Trial) -> i32 {
    // SAFETY: the plugin entry point forwards the original Host table.
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if PLUGIN.set((client, trial)).is_err()
        || !client.subscribe(sdk::SHUTDOWN, event)
        || !client.subscribe(sdk::READY, event)
    {
        return 2;
    }
    0
}
