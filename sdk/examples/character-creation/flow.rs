//! One worker drains Watch and checks each delivery against a fresh read.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{
        Creation, CreationAction, CreationClient, CreationGroup, CreationPage, CreationStatus,
        CreationWatch, Error,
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

type Trial = fn(&Editor, &Creation, &Creation) -> Result<(), Error>;
static PLUGIN: OnceLock<(Client, Trial)> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);

pub struct Editor {
    pub api: CreationClient,
    watch: CreationWatch,
}

pub fn note(message: impl std::fmt::Display) {
    static START: OnceLock<Instant> = OnceLock::new();
    if let Some((client, _)) = PLUGIN.get()
        && !STOP.load(Ordering::Acquire)
    {
        client.log(&format!(
            "creation pid={} us={} {message}",
            std::process::id(),
            START.get_or_init(Instant::now).elapsed().as_micros()
        ));
    }
}

// Only this worker waits. A delay merely yields the CPU while the source is busy.
fn collect<T>(op: impl Fn() -> Result<T, Error>) -> Result<T, Error> {
    while !STOP.load(Ordering::Acquire) {
        match op() {
            Err(Error::Busy) => thread::sleep(Duration::from_millis(8)),
            result => return result,
        }
    }
    Err(Error::Stale)
}

fn editable(row: &Creation) -> bool {
    row.page == CreationPage::CharacterCreation
        && row.group == CreationGroup::Appearance
        && row.modal.is_none()
        && row.selected.is_some()
        && row.displayed.is_some()
        && ["NextIdentity", "PrevIdentity"]
            .iter()
            .all(|&name| row.available.iter().any(|v| v == name))
}

fn matches_choice(a: &Creation, b: &Creation) -> bool {
    a.player == b.player && a.selected == b.selected && a.displayed == b.displayed
}

impl Editor {
    fn observation(&self) -> Result<Option<Creation>, Error> {
        loop {
            let event = collect(|| self.api.next(self.watch));
            note(format_args!("watch={} event={event:?}", self.watch.id));
            let observed = event?;
            let direct = collect(|| self.api.read());
            note(format_args!("read={direct:?}"));
            if direct? == observed {
                return Ok(observed);
            }
            // A newer observation overtook this one. Wait for its own delivery.
        }
    }

    fn external_pair(&self) -> Result<(Creation, Creation), Error> {
        let mut original = None;
        let mut alternate = None;
        loop {
            let state = match self.observation() {
                Ok(row) => row,
                Err(Error::Unavailable | Error::NoWorld) => None,
                Err(err) => return Err(err),
            };
            let Some(row) = state.filter(editable) else {
                original = None;
                alternate = None;
                continue;
            };
            let Some(first) = &original else {
                note("ready NextIdentity");
                original = Some(row);
                continue;
            };
            if row.player != first.player {
                return Err(Error::Stale);
            }
            if row.selected != first.selected && row.displayed != first.displayed {
                note("ready PrevIdentity");
                alternate = Some(row);
            } else if matches_choice(&row, first)
                && let Some(other) = alternate
            {
                note("external pair confirmed");
                return Ok((row, other));
            }
        }
    }

    pub fn step(
        &self,
        from: &Creation,
        option: &str,
        expected: &Creation,
    ) -> Result<Creation, Error> {
        if STOP.load(Ordering::Acquire)
            || !editable(from)
            || !from.available.iter().any(|v| v == option)
        {
            return Err(Error::Unavailable);
        }
        let start = Instant::now();
        let ticket = self.api.select(CreationAction {
            player: from.player,
            revision: from.revision,
            option: option.into(),
        })?;
        note(format_args!(
            "submit {option} revision={} ticket={}",
            from.revision, ticket.id
        ));
        let status = collect(|| match self.api.status(ticket)? {
            CreationStatus::Pending => Err(Error::Busy),
            other => Ok(other),
        })?;
        note(format_args!("ticket={} status={status:?}", ticket.id));
        match status {
            CreationStatus::Dispatched => {}
            CreationStatus::Rejected(e) => return Err(e),
            _ => return Err(Error::OutcomeUnknown),
        }
        loop {
            let row = self.observation()?.ok_or(Error::Stale)?;
            if row.player != from.player
                || row.modal.is_some()
                || row.group != CreationGroup::Appearance
            {
                return Err(Error::Stale);
            }
            if row.revision != from.revision && matches_choice(&row, expected) && editable(&row) {
                note(format_args!(
                    "confirmed {option} elapsed_us={}",
                    start.elapsed().as_micros()
                ));
                return Ok(row);
            }
        }
    }
}

fn run(client: Client, trial: Trial) -> Result<(), Error> {
    let api = client.game().creation();
    loop {
        let watch = collect(|| api.watch())?;
        note(format_args!("start watch={}", watch.id));
        let editor = Editor { api, watch };
        let pair = editor.external_pair();
        let restart = matches!(pair, Err(Error::Stale | Error::Changed));
        let result = pair.and_then(|(first, other)| trial(&editor, &first, &other));
        let stop = collect(|| api.stop(watch));
        note(format_args!(
            "stop watch={} result={stop:?} trial={result:?}",
            watch.id
        ));
        if restart && matches!(stop, Ok(()) | Err(Error::Stale)) {
            continue;
        }
        return result.and(stop);
    }
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    // SAFETY: the event remains valid inside this callback.
    let (Some(&(client, trial)), Some(event)) = (PLUGIN.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    if event.kind == sdk::SHUTDOWN {
        STOP.store(true, Ordering::Release);
    } else if event.kind == sdk::READY
        && thread::Builder::new()
            .name("Character creation".into())
            .spawn(move || note(format_args!("finished {:?}", run(client, trial))))
            .is_err()
    {
        client.log("creation worker unavailable");
    }
}

pub unsafe fn init(api: *const sdk::Api, trial: Trial) -> i32 {
    // SAFETY: plugin initialization passes the API table directly from Host.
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
