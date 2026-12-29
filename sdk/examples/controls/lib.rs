//! Launch each step from the developer console after opening its page.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{Error, Ui, UiCheck, UiDispatch},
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
static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
type Result<T> = std::result::Result<T, Error>;

// Only this worker waits. Busy permits collection, never a second toggle.
fn collect<T>(mut read: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(180);
    while !STOP.load(Ordering::Acquire) && Instant::now() < deadline {
        match read() {
            Err(Error::Busy) => thread::sleep(Duration::from_millis(8)),
            result => return result,
        }
    }
    Err(Error::OutcomeUnknown)
}

fn filter(ui: Ui) -> Result<String> {
    // The box can fall beyond the panel search budget. Start higher and
    // read the first visible match within the realized filter template.
    let found = collect(|| ui.find("CharacterPanel", "FilteringContainerHolder", ""))?;
    let mut queue: std::collections::VecDeque<_> = found.nodes.into();
    for _ in 0..64 {
        let node = queue.pop_front().ok_or(Error::Unavailable)?;
        if node.visible != Some(true) {
            continue;
        }
        if node.name.as_deref() == Some("PART_FilterSearchBox")
            && node.role.as_deref() == Some("textbox")
        {
            let read = collect(|| ui.read(node.key))?;
            return read.nodes[0].field.clone().ok_or(Error::Unavailable);
        }
        if node.children != Some(0) {
            let children = collect(|| ui.children(node.key, 0))?;
            if !children.complete {
                return Err(Error::Capacity);
            }
            queue.extend(children.nodes);
        }
    }
    Err(Error::Capacity)
}

fn round_trip(client: Client, ui: Ui) -> Result<()> {
    let watch = collect(|| ui.watch_check())?;
    let observe = || -> Result<UiCheck> {
        let row = collect(|| {
            let row = ui.next_check(watch)?.ok_or(Error::Stale)?;
            client.log(&format!("watch {row:?}"));
            // IsChecked can change before Value. Only a later notification
            // from the source can complete this transition.
            if row.checked != row.value {
                return Err(Error::Busy);
            }
            Ok(row)
        })?;
        let fresh = collect(|| ui.check())?.ok_or(Error::Stale)?;
        client.log(&format!("read {fresh:?}"));
        if fresh != row || !row.available || row.checked != row.value {
            return Err(Error::Changed);
        }
        Ok(row)
    };
    let result = (|| {
        let mut current = observe()?;
        client.log("Toggle Follow Flying Creatures and wait for confirmation before returning it.");
        for step in 0..4 {
            if step >= 2 {
                let ticket = ui.toggle(current)?;
                client.log(&format!("sent {ticket:?}"));
                collect(|| match ui.toggle_status(ticket)? {
                    UiDispatch::Pending => Err(Error::Busy),
                    UiDispatch::Dispatched => Ok(()),
                    UiDispatch::Rejected(e) => Err(e),
                    UiDispatch::Unknown => Err(Error::OutcomeUnknown),
                })?;
            }
            let next = observe()?;
            if next.option != current.option
                || next.world != current.world
                || next.revision == current.revision
                || next.value == current.value
            {
                return Err(Error::Changed);
            }
            current = next;
            if step == 0 {
                client.log("Confirmed. Return the checkbox now.");
            }
        }
        Ok(())
    })();
    collect(|| ui.stop_check(watch))?;
    result
}

fn run(client: Client, selector: u64) -> Result<()> {
    let ui = client.game().ui();
    match selector {
        1 => {
            let pages = collect(|| ui.surfaces())?;
            let page = pages
                .nodes
                .iter()
                .find(|n| n.name.as_deref() == Some("HotBar"))
                .ok_or(Error::Unavailable)?;
            let batch = collect(|| ui.slot(page.key, 0, 0))?;
            client.log(&format!("slot {:?}", batch.slot));
        }
        2 => client.log(&format!("filter {:?}", filter(ui)?)),
        3 => round_trip(client, ui)?,
        _ => return Err(Error::Invalid),
    }
    Ok(())
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    // SAFETY: Host lends the event only for the duration of this callback.
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    if event.kind == sdk::SHUTDOWN {
        STOP.store(true, Ordering::Release);
    }
    if event.kind != sdk::RESEARCH || event.generation == 0 || RUNNING.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let selector = event.value;
    if thread::Builder::new()
        .name("Controls".into())
        .spawn(move || {
            let result = run(client, selector);
            client.log(&format!("step {selector} {result:?}"));
            RUNNING.store(false, Ordering::Release);
        })
        .is_err()
    {
        RUNNING.store(false, Ordering::Release);
        client.log("Worker unavailable");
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
        || !client.subscribe(sdk::SHUTDOWN, event)
        || !client.subscribe(sdk::RESEARCH, event)
    {
        return 2;
    }
    0
}
