//! Developer selectors 1 and 2 start independent health readers on the
//! currently controlled character. 3 starts a reaction reader. 4–6 stop
//! the corresponding readers. 7 follows membership within 15 metres of
//! the current hero and 8 stops it. Selector 9 writes the buffered trace.
//! Only registration and Wake poll a task.
use gatekit_sdk::{self as sdk, Client, inapi::Error};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Wake, Waker},
};

type Task = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;
static CLIENT: OnceLock<Client> = OnceLock::new();
static TASKS: [Mutex<Option<Task>>; 4] = [const { Mutex::new(None) }; 4];

// Wake runs on the dispatch thread. Keep synchronous file output out of
// the path to the next reader. Bound even a full replacement of the set.
static TRACE: Mutex<String> = Mutex::new(String::new());
const FULL: &str = "Trace full. Use selector 9.\n";

fn append(trace: &mut String, line: &str) {
    if trace.ends_with(FULL) {
        return;
    }
    if trace.len() + line.len() + 1 + FULL.len() > 8000 {
        trace.push_str(FULL);
        return;
    }
    trace.push_str(line);
    trace.push('\n');
}

fn record(line: &str) {
    let Ok(mut trace) = TRACE.try_lock() else {
        return;
    };
    append(&mut trace, line);
}

fn flush(client: Client) {
    let batch = TRACE.try_lock().ok().map(|mut t| std::mem::take(&mut *t));
    if let Some(trace) = batch {
        client.log(&trace);
    }
}

#[test]
fn bounded_trace_reports_loss_once_and_preserves_the_prefix() {
    let mut trace = String::new();
    append(&mut trace, "Wake");
    append(&mut trace, &"x".repeat(8000));
    append(&mut trace, "Pending");
    assert_eq!(trace, format!("Wake\n{FULL}"));
}

struct Reader(usize);

impl Reader {
    fn resume(self: Arc<Self>) {
        // Host serializes this example's callbacks. Release the slot before
        // polling so that no lock spans an SDK call or a destructor.
        let Some(mut task) = TASKS[self.0]
            .try_lock()
            .ok()
            .and_then(|mut slot| slot.take())
        else {
            return;
        };
        let waker = Waker::from(self.clone());
        match task.as_mut().poll(&mut Context::from_waker(&waker)) {
            std::task::Poll::Pending => {
                if let Ok(mut slot) = TASKS[self.0].try_lock() {
                    *slot = Some(task);
                }
                record(&format!("reader={} Pending", self.0 + 1));
            }
            std::task::Poll::Ready(result) => {
                record(&format!("reader={} finished {result:?}", self.0 + 1))
            }
        }
    }
}

impl Wake for Reader {
    fn wake(self: Arc<Self>) {
        record(&format!("reader={} Wake", self.0 + 1));
        self.resume();
    }
}

async fn observe(client: Client, reader: usize) -> Result<(), Error> {
    let game = client.game();
    if reader == 3 {
        let mut stream = game.combat().subscribe_ready().await?;
        record(&format!("reader=3 {:?}", stream.initial()));
        loop {
            let update = stream.next().await?;
            record(&format!(
                "reader=3 {:?} {}",
                update.cursor,
                update.event.name()
            ));
        }
    }
    let hero = game.party().controlled()?;
    if reader == 4 {
        let mut watch = game.world().around(&hero, 15.0).characters().watch()?;
        record(&format!("reader=4 {:?}", watch.initial()));
        loop {
            let update = watch.next().await?;
            record(&format!("reader=4 {update:?}"));
            if update.event.ended() {
                watch.unsubscribe()?;
                return Ok(());
            }
        }
    }
    let mut watch = hero.watch_health()?;
    record(&format!(
        "reader={reader} {} {} {:?}",
        hero.uuid(),
        hero.instance,
        watch.initial()
    ));
    loop {
        let update = watch.next().await?;
        record(&format!("reader={reader} {update:?}"));
        if update.event.current() == Ok(None) {
            break;
        }
    }
    watch.unsubscribe()?;
    Ok(())
}

fn stop(index: usize) {
    let task = TASKS[index]
        .try_lock()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(task) = task {
        drop(task);
        record(&format!("reader={} cancelled", index + 1));
    }
}

unsafe extern "C" fn callback(event: *const sdk::Event) {
    let (Some(&client), Some(event)) = (CLIENT.get(), unsafe { event.as_ref() }) else {
        return;
    };
    let _ = std::panic::catch_unwind(|| {
        if event.kind != sdk::RESEARCH {
            for i in 0..TASKS.len() {
                stop(i);
            }
            return;
        }
        let index = match event.value {
            1..=3 => event.value as usize - 1,
            4..=6 => return stop(event.value as usize - 4),
            7 => 3,
            8 => return stop(3),
            9 => return flush(client),
            _ => return,
        };
        let Ok(mut slot) = TASKS[index].try_lock() else {
            return;
        };
        if slot.is_some() {
            return;
        }
        *slot = Some(Box::pin(observe(client, index + 1)));
        drop(slot);
        Arc::new(Reader(index)).resume();
    });
}

/// # Safety
/// Host supplies an immutable process-lifetime API table.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn GateKitPluginInit(api: *const sdk::Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    if !client.supports(sdk::CAN_WORLD | sdk::CAN_RESEARCH) || CLIENT.set(client).is_err() {
        return 2;
    }
    for kind in [sdk::WORLD_LEAVE, sdk::SHUTDOWN, sdk::RESEARCH] {
        if !client.subscribe(kind, callback) {
            return 3;
        }
    }
    0
}
