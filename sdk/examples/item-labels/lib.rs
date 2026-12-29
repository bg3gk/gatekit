//! Load a save near loose items with Left Alt bound to Show World Tooltips.
//! Leave dialogue and keep the keyboard HUD open. Runs once per launch.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{Error, Key, KeyStatus, KeyTicket, KeyboardPage, KeyboardState, KeyboardWatch, UiKey},
};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

static CLIENT: OnceLock<Client> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
type Result<T> = std::result::Result<T, Error>;

// Only the worker waits. Time limits bound the experiment, never prove a result.
fn collect<T>(seconds: u64, mut read: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !STOP.load(Ordering::Acquire) && Instant::now() < deadline {
        match read() {
            Err(Error::Busy) => thread::sleep(Duration::from_millis(8)),
            result => return result,
        }
    }
    Err(Error::OutcomeUnknown)
}

fn labels(client: Client, expected: bool) -> Result<UiKey> {
    let ui = client.game().ui();
    let revision = collect(5, || {
        let batch = ui.find("WorldTooltips", "NameTxt", "")?;
        let visible = batch.nodes.iter().any(|n| n.visible == Some(true));
        if !visible && (!batch.complete || batch.nodes.iter().any(|n| n.visible.is_none())) {
            return Err(Error::Unavailable);
        }
        (visible == expected)
            .then_some(batch.revision)
            .ok_or(Error::Busy)
    })?;
    // A closed page can also yield an empty search. Keep its exact identity.
    let pages = collect(5, || ui.surfaces())?;
    let page = pages
        .named("WorldTooltips")?
        .filter(|p| p.visible == Some(true))
        .ok_or(Error::Changed)?;
    client.log(&format!(
        "NameTxt visible={expected} UI revision={revision} page={:?}",
        page.key
    ));
    Ok(page.key)
}

fn exercise(client: Client, watch: KeyboardWatch, world: u64) -> Result<()> {
    let input = client.game().input();
    let initial = collect(5, || input.next(watch))?;
    if initial.world != world || initial.recipient()? != KeyboardPage::Gameplay {
        return Err(Error::Stale);
    }
    let page = labels(client, false)?;
    if collect(5, || input.keyboard())? != initial {
        return Err(Error::Changed);
    }
    client.log(&format!("Gameplay {initial:?}"));
    let ticket = input.hold(initial, Key::LeftAlt)?;
    let held = observe(client, ticket, watch, initial, page, KeyStatus::Held);
    // Also request cleanup if a read failed after submission.
    let cancelled = collect(5, || input.cancel(ticket));
    let held = held?;
    cancelled?;
    observe(client, ticket, watch, held, page, KeyStatus::Released)?;
    Ok(())
}

fn observe(
    client: Client,
    ticket: KeyTicket,
    watch: KeyboardWatch,
    previous: KeyboardState,
    page: UiKey,
    expected: KeyStatus,
) -> Result<KeyboardState> {
    let input = client.game().input();
    let status = collect(5, || match input.status(ticket)? {
        KeyStatus::Pending => Err(Error::Busy),
        status => Ok(status),
    })?;
    match status {
        KeyStatus::Rejected(e) => return Err(e),
        KeyStatus::Unknown => return Err(Error::OutcomeUnknown),
        _ if status != expected => return Err(Error::Changed),
        _ => {}
    }
    let event = collect(5, || input.next(watch))?;
    if event.revision <= previous.revision
        || event
            != (KeyboardState {
                revision: event.revision,
                ..previous
            })
    {
        return Err(Error::Changed);
    }
    client.log(&format!("{ticket:?} {expected:?} watch {event:?}"));
    if labels(client, expected == KeyStatus::Held)? != page
        || collect(5, || input.keyboard())? != event
        || collect(5, || input.status(ticket))? != expected
    {
        return Err(Error::Changed);
    }
    Ok(event)
}

fn run(client: Client, world: u64) -> Result<()> {
    let input = client.game().input();
    // WORLD_ENTER can precede the HUD, for example during dialogue.
    collect(300, || match input.keyboard() {
        Ok(s) if s.world == world && s.recipient()? == KeyboardPage::Gameplay => Ok(()),
        Ok(_) | Err(Error::Unavailable | Error::NoWorld | Error::Stale) => Err(Error::Busy),
        Err(e) => Err(e),
    })?;
    let watch = collect(5, || input.watch())?;
    let result = exercise(client, watch, world);
    result.and(collect(5, || input.stop(watch)))
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    // SAFETY: Host lends the event for this callback.
    let (Some(&client), Some(e)) = (CLIENT.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    match e.kind {
        sdk::WORLD_LEAVE | sdk::SHUTDOWN => STOP.store(true, Ordering::Release),
        sdk::WORLD_ENTER
            if e.value == 1 && e.generation != 0 && !STARTED.swap(true, Ordering::AcqRel) =>
        {
            let world = e.generation;
            if thread::Builder::new()
                .spawn(move || {
                    let result = run(client, world);
                    if !STOP.load(Ordering::Acquire) {
                        client.log(&format!("Item Labels {result:?}"));
                    }
                })
                .is_err()
            {
                client.log("Item Labels worker unavailable");
            }
        }
        _ => {}
    }
}

/// # Safety
/// Host supplies its process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if CLIENT.set(client).is_err()
        || ![sdk::SHUTDOWN, sdk::WORLD_LEAVE, sdk::WORLD_ENTER]
            .into_iter()
            .all(|kind| client.subscribe(kind, event))
    {
        return 2;
    }
    0
}
