//! Open the Character Panel at 1920×1080 with keyboard controls. Click the
//! empty inventory search field once when the package log asks for focus.
use gatekit_sdk::{
    self as sdk, Client,
    inapi::{Error, Ui, UiDispatch, UiFocus, UiFocusWatch, UiFrame, UiInput, UiKey, UiRegion},
};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

static CLIENT: OnceLock<Client> = OnceLock::new();
static WORLD: AtomicU64 = AtomicU64::new(0);
type Result<T> = std::result::Result<T, Error>;

// Include the dark strip above the frame as a negative control. Full source
// pixels are independent of the size of any preview or the desktop.
const BORDER: UiRegion = UiRegion {
    x: 880,
    y: 170,
    width: 220,
    height: 12,
};

struct Run {
    client: Client,
    ui: Ui,
    world: u64,
}

impl Run {
    fn active(&self) -> bool {
        WORLD.load(Ordering::Acquire) == self.world
    }

    // Only this worker waits. Expiration is always an unknown outcome.
    fn collect<T>(&self, read: impl FnMut() -> Result<T>) -> Result<T> {
        self.collect_until(Instant::now() + Duration::from_secs(600), read)
    }

    fn collect_until<T>(
        &self,
        deadline: Instant,
        mut read: impl FnMut() -> Result<T>,
    ) -> Result<T> {
        while self.active() && Instant::now() < deadline {
            match read() {
                Err(Error::Busy) => thread::sleep(Duration::from_millis(8)),
                result => return result,
            }
        }
        Err(Error::OutcomeUnknown)
    }

    fn field(&self) -> Result<UiKey> {
        // During loading or dialogue there may be no visible inventory.
        let holders = self.collect(|| {
            match self
                .ui
                .find("CharacterPanel", "FilteringContainerHolder", "")
            {
                Ok(batch) if batch.nodes.iter().any(|node| node.visible == Some(true)) => Ok(batch),
                Ok(_) | Err(Error::Unavailable | Error::NoWorld | Error::Stale) => Err(Error::Busy),
                Err(e) => Err(e),
            }
        })?;
        let mut queue: std::collections::VecDeque<_> = holders.nodes.into();
        for _ in 0..64 {
            let node = queue.pop_front().ok_or(Error::Unavailable)?;
            if node.visible != Some(true) {
                continue;
            }
            if node.name.as_deref() == Some("PART_FilterSearchBox")
                && node.role.as_deref() == Some("textbox")
            {
                let field = self.collect(|| self.ui.read(node.key))?;
                if field.unique()?.and_then(|n| n.field.as_deref()) != Some("") {
                    return Err(Error::Changed);
                }
                return Ok(node.key);
            }
            if node.children != Some(0) {
                let batch = self.collect(|| self.ui.children(node.key, 0))?;
                if !batch.complete {
                    return Err(Error::Capacity);
                }
                queue.extend(batch.nodes);
            }
        }
        Err(Error::Capacity)
    }

    fn observe(&self, watch: UiFocusWatch, key: UiKey, focused: bool) -> Result<UiFocus> {
        let event = self.collect(|| self.ui.next_focus(watch))?;
        self.client.log(&format!("watch {event:?}"));
        let fresh = self.collect(|| self.ui.focus(key))?;
        self.client.log(&format!("read {fresh:?}"));
        if fresh != event || fresh.world != self.world || fresh.focused != focused {
            return Err(Error::Changed);
        }
        Ok(fresh)
    }

    fn capture(&self, expected: UiFocus, control: Option<&UiFrame>) -> Result<UiFrame> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut first = true;
        loop {
            let request = Instant::now();
            let ticket = self.collect_until(deadline, || self.ui.frame(expected, BORDER))?;
            let frame = self
                .collect_until(deadline, || self.ui.read_frame(ticket))
                .inspect_err(|_| {
                    if self.active() {
                        let _ = self.ui.cancel_frame(ticket);
                    }
                })?;
            let elapsed = request.elapsed();
            let row = self.collect_until(deadline, || self.ui.focus(expected.key))?;
            let i = frame.info;
            if row != expected
                || (i.width, i.height) != (1920, 1080)
                || (i.x, i.y, i.region_width, i.region_height)
                    != (BORDER.x, BORDER.y, BORDER.width, BORDER.height)
            {
                return Err(Error::Changed);
            }
            let matched = if let Some(reference) = control {
                let (border, neighbor) = difference(reference, &frame)?;
                self.client.log(&format!(
                    "frame={} delta_gt_24={border} neighbor_gt_24={neighbor}",
                    i.frame
                ));
                neighbor == 0
                    && if expected.focused {
                        border >= 220
                    } else {
                        border == 0
                    }
            } else {
                // The field can already exist while the panel is still being drawn.
                // Require a visible upper edge above its dark background.
                let width = BORDER.width as usize * 3;
                frame.pixels[6 * width..10 * width]
                    .chunks_exact(width)
                    .any(|line| {
                        line.chunks_exact(3)
                            .filter(|p| p[0] > 64 && p[0] > p[2])
                            .count()
                            >= 200
                    })
            };
            if matched || first {
                first = false;
                let center: Vec<_> = frame
                    .pixels
                    .chunks_exact(BORDER.width as usize * 3)
                    .map(|line| &line[330..333])
                    .collect();
                self.client.log(&format!(
                    "frame {i:?} bytes={} collect_us={} center_rgb={center:?}",
                    frame.pixels.len(),
                    elapsed.as_micros()
                ));
            }
            // Another acquisition is justified only by missing visual evidence.
            if matched {
                return Ok(frame);
            }
        }
    }

    fn exercise(&self, key: UiKey, watch: UiFocusWatch) -> Result<()> {
        let initial = self.observe(watch, key, false)?;
        let denied = self.ui.input(initial, UiInput::Escape);
        self.client.log(&format!("unfocused {denied:?}"));
        if denied != Err(Error::Unavailable) {
            return Err(Error::Internal);
        }
        let control = self.capture(initial, None)?;
        self.client.log("Ready for focus");
        let focused = self.observe(watch, key, true)?;
        if !transition(initial, focused) {
            return Err(Error::Changed);
        }
        let unused = self.collect(|| self.ui.frame(focused, BORDER))?;
        self.collect(|| self.ui.cancel_frame(unused))?;
        let expired = self.collect(|| self.ui.read_frame(unused));
        self.client.log(&format!(
            "cancelled frame {unused:?} read={:?}",
            expired.as_ref().err()
        ));
        if expired != Err(Error::Stale) {
            return Err(Error::Internal);
        }
        let before = self.capture(focused, Some(&control))?;

        let mut ticket = self.ui.input(focused, UiInput::Escape)?;
        let cancelled = self.collect(|| self.ui.cancel_input(ticket));
        self.client.log(&format!("cancel {ticket:?} {cancelled:?}"));
        match cancelled {
            Ok(()) => {
                let state = self.collect(|| self.ui.input_status(ticket))?;
                self.client.log(&format!("cancel status {state:?}"));
                if state != UiDispatch::Rejected(Error::Stale)
                    || self.collect(|| self.ui.focus(key))? != focused
                {
                    return Err(Error::Changed);
                }
                ticket = self.ui.input(focused, UiInput::Escape)?;
            }
            // Dispatch won the race. Follow the original ticket.
            Err(Error::Stale) => {}
            Err(e) => return Err(e),
        }
        let duplicate = self.ui.input(focused, UiInput::Escape);
        self.client
            .log(&format!("sent {ticket:?} duplicate {duplicate:?}"));
        if !matches!(duplicate, Err(Error::Busy | Error::Stale)) {
            return Err(Error::Internal);
        }
        let status = self
            .collect_until(Instant::now() + Duration::from_secs(5), || {
                match self.ui.input_status(ticket)? {
                    UiDispatch::Pending => Err(Error::Busy),
                    status => Ok(status),
                }
            })
            .inspect_err(|_| {
                if self.active() {
                    let _ = self.ui.cancel_input(ticket);
                }
            })?;
        self.client.log(&format!("dispatch {ticket:?} {status:?}"));
        match status {
            UiDispatch::Dispatched => (),
            UiDispatch::Rejected(e) => return Err(e),
            _ => return Err(Error::OutcomeUnknown),
        }
        let after = self.observe(watch, key, false)?;
        if !transition(focused, after) {
            return Err(Error::Changed);
        }
        let restored = self.capture(after, Some(&control))?;
        let (changed, neighbor) = difference(&before, &restored)?;
        self.client.log(&format!(
            "Escape delta_gt_24={changed} neighbor_gt_24={neighbor}"
        ));
        if changed < 220 || neighbor != 0 {
            return Err(Error::Changed);
        }
        let stale = self.ui.input(focused, UiInput::Escape);
        self.client.log(&format!("stale {stale:?}"));
        if stale != Err(Error::Stale) {
            return Err(Error::Internal);
        }
        Ok(())
    }

    fn run(&self) -> Result<()> {
        self.client.log("Open inventory with an empty search field");
        let key = self.field()?;
        let watch = self.collect(|| self.ui.watch_focus(key))?;
        let result = self.exercise(key, watch);
        self.collect(|| self.ui.stop_focus(watch))?;
        let ended = self.collect(|| self.ui.next_focus(watch));
        self.client
            .log(&format!("released {watch:?} next={ended:?}"));
        if ended != Err(Error::Stale) {
            return Err(Error::Internal);
        }
        result
    }
}

fn transition(a: UiFocus, b: UiFocus) -> bool {
    a.focused != b.focused
        && b.revision > a.revision
        && b == UiFocus {
            revision: b.revision,
            focused: b.focused,
            ..a
        }
}

fn difference(a: &UiFrame, b: &UiFrame) -> Result<(usize, usize)> {
    let (i, j) = (a.info, b.info);
    if (i.session, i.generation, i.format, i.vulkan)
        != (j.session, j.generation, j.format, j.vulkan)
        || i.frame >= j.frame
        || i.qpc_100ns >= j.qpc_100ns
    {
        return Err(Error::Changed);
    }
    let mut changed = [0; 2];
    for (n, (u, v)) in a
        .pixels
        .chunks_exact(3)
        .zip(b.pixels.chunks_exact(3))
        .enumerate()
    {
        if u.iter().zip(v).any(|(l, r)| l.abs_diff(*r) > 24) {
            let y = n / BORDER.width as usize;
            if (6..10).contains(&y) {
                changed[0] += 1;
            }
            if y < 4 {
                changed[1] += 1;
            }
        }
    }
    Ok((changed[0], changed[1]))
}

unsafe extern "C" fn event(raw: *const sdk::Event) {
    // SAFETY: Host lends this event for the callback.
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { raw.as_ref() }) else {
        return;
    };
    match event.kind {
        sdk::WORLD_LEAVE | sdk::SHUTDOWN => WORLD.store(0, Ordering::Release),
        sdk::WORLD_ENTER if event.value == 1 && event.generation != 0 => {
            let world = event.generation;
            WORLD.store(world, Ordering::Release);
            if thread::Builder::new()
                .name("Focus Frame".into())
                .spawn(move || {
                    let run = Run {
                        client,
                        ui: client.game().ui(),
                        world,
                    };
                    let result = run.run();
                    if run.active() {
                        client.log(&format!("Focus Frame result {result:?}"));
                    }
                })
                .is_err()
            {
                client.log("Worker unavailable");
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
