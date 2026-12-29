//! Hide and restore the Character Panel decoration from a native worker.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{
        Error, Ui, UiDispatch, UiKey, UiProperty, UiPropertyWatch,
        UiVisibility::{self, Hidden, Visible},
    },
};
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Error>;
static CLIENT: OnceLock<Client> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<State> = Mutex::new(State::Idle);

enum State {
    Idle,
    Applied {
        original: UiProperty,
        applied: UiProperty,
        watch: Option<UiPropertyWatch>,
    },
    Restored(UiProperty),
}

// Only the worker waits. A deadline never certifies an edit.
fn collect<T>(mut read: impl FnMut() -> Result<T>) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(180);
    while !STOP.load(Ordering::Acquire) && Instant::now() < deadline {
        match read() {
            Err(Error::Busy) => thread::sleep(Duration::from_millis(8)),
            reply => return reply,
        }
    }
    Err(Error::OutcomeUnknown)
}

// Global searches may hit their visit limit before covering the whole page.
// Require a unique match in each complete child range instead.
fn target(client: Client, bound: bool) -> Result<UiKey> {
    let ui = client.game().ui();
    let pages = collect(|| ui.find("CharacterPanel", "CharacterPanel", "surface"))?;
    let mut key = pages.unique()?.ok_or(Error::Unavailable)?.key;
    let (container, name, role) = if bound {
        ("", "CharacterSheetPage", "container")
    } else {
        ("HeaderContents", "HeaderDecor", "image")
    };
    for child in [
        "bgFade",
        "Panel",
        "BGpanel",
        "ContentParent",
        "ContentHolder",
        "",
        "CharacterPanelContents",
        container,
        name,
    ] {
        let mut batch = collect(|| ui.children(key, 0))?;
        let node = if child.is_empty() {
            // The panel's unnamed content grid has named siblings.
            if batch.nodes.iter().any(|node| node.name.is_none()) {
                return Err(Error::Unavailable);
            }
            batch.nodes.retain(|node| node.name.as_deref() == Some(""));
            batch.unique()
        } else {
            batch.named(child)
        }
        .and_then(|row| row.ok_or(Error::Unavailable))
        .inspect_err(|_| {
            client.log(&format!(
                "Missing or ambiguous child {child:?} under {key:?}"
            ))
        })?;
        if child == name && node.role.as_deref() != Some(role) {
            return Err(Error::Unavailable);
        }
        key = node.key;
    }
    Ok(key)
}

#[derive(Clone, Copy)]
struct View {
    client: Client,
    ui: Ui,
    key: UiKey,
    watch: Option<UiPropertyWatch>,
}
impl View {
    fn observe(self) -> Result<UiProperty> {
        let event = if let Some(watch) = self.watch {
            let row = collect(|| self.ui.next_property(watch))?;
            self.client.log(&format!("watch {row:?}"));
            Some(row)
        } else {
            None
        };
        let start = Instant::now();
        let row = collect(|| self.ui.property(self.key))?;
        self.client.log(&format!(
            "read {row:?} read_us={}",
            start.elapsed().as_micros()
        ));
        if !row.available || event.is_some_and(|changed| changed != row) {
            return Err(Error::Changed);
        }
        Ok(row)
    }

    fn change(self, from: UiProperty, value: Option<UiVisibility>) -> Result<UiProperty> {
        let start = Instant::now();
        let ticket = self.ui.edit_property(from, value)?;
        self.client.log(&format!(
            "sent {ticket:?} admit_us={}",
            start.elapsed().as_micros()
        ));
        collect(|| match self.ui.property_status(ticket)? {
            UiDispatch::Pending => Err(Error::Busy),
            UiDispatch::Dispatched => Ok(()),
            UiDispatch::Rejected(e) => Err(e),
            UiDispatch::Unknown => Err(Error::OutcomeUnknown),
        })?;
        self.client
            .log(&format!("dispatched_us={}", start.elapsed().as_micros()));
        let row = self.observe()?;
        if row.revision == from.revision || row.local != value {
            return Err(Error::Changed);
        }
        self.client
            .log(&format!("confirmed_us={}", start.elapsed().as_micros()));
        Ok(row)
    }

    fn stop(self) -> Result<()> {
        if let Some(watch) = self.watch {
            collect(|| self.ui.stop_property(watch))?;
        }
        Ok(())
    }

    fn stale(self, row: UiProperty) -> Result<()> {
        let reply = self.ui.edit_property(row, Some(Hidden));
        self.client.log(&format!("old edit {reply:?}"));
        if reply != Err(Error::Stale) {
            return Err(Error::OutcomeUnknown);
        }
        Ok(())
    }
}

fn run(client: Client, selector: u64) -> Result<()> {
    let ui = client.game().ui();
    let mut state = STATE.lock().map_err(|_| Error::Internal)?;
    match selector {
        1 | 2 | 5 if !matches!(*state, State::Applied { .. }) => {
            let key = target(client, false)?;
            let watch = if selector == 5 {
                None
            } else {
                Some(collect(|| ui.watch_property(key))?)
            };
            let view = View {
                client,
                ui,
                key,
                watch,
            };
            let result = (|| {
                let original = view.observe()?;
                if original.effective != Visible {
                    return Err(Error::Unavailable);
                }
                if selector == 1 {
                    client.log("Ready for independent hide");
                    let hidden = view.observe()?;
                    if hidden.local != Some(Hidden) || hidden.revision == original.revision {
                        return Err(Error::Changed);
                    }
                    client.log("Ready for independent restore");
                    let restored = view.observe()?;
                    if restored.local != original.local
                        || restored.effective != Visible
                        || restored.revision == hidden.revision
                    {
                        return Err(Error::Changed);
                    }
                    // Same value again, but the old revision must still fail.
                    view.stale(original)?;
                } else {
                    let applied = view.change(original, Some(Hidden))?;
                    *state = State::Applied {
                        original,
                        applied,
                        watch,
                    };
                }
                Ok(())
            })();
            if result.is_err() || selector == 1 {
                view.stop()?;
            }
            result
        }
        3 | 6 => {
            let State::Applied {
                original,
                applied,
                watch,
            } = *state
            else {
                return Err(Error::Invalid);
            };
            if watch.is_some() != (selector == 3) {
                return Err(Error::Invalid);
            }
            let view = View {
                client,
                ui,
                key: original.key,
                watch,
            };
            // Never replace the expected row with a newer writer's value.
            *state = State::Idle;
            let restored = view.change(applied, original.local);
            view.stop()?;
            let restored = restored?;
            if restored.effective != original.effective {
                return Err(Error::Changed);
            }
            *state = State::Restored(restored);
            Ok(())
        }
        4 => {
            let State::Restored(old) = *state else {
                return Err(Error::Invalid);
            };
            let expired = collect(|| ui.property(old.key));
            client.log(&format!("old read {expired:?}"));
            if expired != Err(Error::Stale) {
                return Err(Error::Changed);
            }
            let key = target(client, false)?;
            if key == old.key {
                return Err(Error::Changed);
            }
            let view = View {
                client,
                ui,
                key,
                watch: None,
            };
            view.stale(old)?;
            let fresh = view.observe()?;
            if fresh.effective != old.effective || fresh.local != old.local {
                return Err(Error::Changed);
            }
            Ok(())
        }
        7 if !matches!(*state, State::Applied { .. }) => {
            let key = target(client, true)?;
            let row = collect(|| ui.property(key))?;
            client.log(&format!("bound {row:?}"));
            if row.available {
                return Err(Error::Changed);
            }
            Ok(())
        }
        _ => Err(Error::Invalid),
    }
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
        .name("Visibility".into())
        .spawn(move || {
            let result = run(client, selector);
            RUNNING.store(false, Ordering::Release);
            client.log(&format!("step {selector} {result:?}"));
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
