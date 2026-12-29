//! Poll once on registration and resume only on a Host wake.
use super::contracts::{WRITTEN, written};
use gatekit_sdk::{Client, inapi::Error};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Wake, Waker},
    time::Instant,
};

async fn observe(client: Client, reader: usize) -> Result<(), Error> {
    let hero = client.game().party().controlled()?.target();
    let target = written::Target {
        uuid: hero.uuid,
        instance: hero.instance,
    };
    if reader == 0 {
        let mut stream = WRITTEN.subscribe(client, target)?;
        record(format!("Event {target:?} {:?}", stream.cursor()));
        loop {
            let fact = stream.next().await?;
            record(format!("Event {fact:?}"));
        }
    }
    let mut watch = WRITTEN.watch(client, target, |s| s.value >= 20)?;
    record(format!(
        "Watch {reader} {target:?} snapshot {:?} {:?}",
        watch.initial(),
        watch.cursor()
    ));
    loop {
        let transition = watch.next().await?;
        record(format!("Watch {reader} {transition:?}"));
    }
}

type Task = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;
static TASKS: [Mutex<Option<Task>>; 3] = [const { Mutex::new(None) }; 3];

struct Reader(usize);

impl Reader {
    fn resume(self: Arc<Self>) -> Result<(), Error> {
        // These callbacks are serialized. Do not hold a lock across poll or
        // drop, either of which can call Host to arm or disarm a wait.
        let id = self.0;
        let mut task = TASKS[id]
            .try_lock()
            .map_err(|_| Error::Busy)?
            .take()
            .ok_or(Error::Unavailable)?;
        let waker = Waker::from(self);
        match task.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Pending => {
                *TASKS[id].try_lock().map_err(|_| Error::Busy)? = Some(task);
                record(format!("reader={id} Pending"));
                Ok(())
            }
            Poll::Ready(result) => {
                record(format!("reader={id} finished {result:?}"));
                result
            }
        }
    }
}

impl Wake for Reader {
    fn wake(self: Arc<Self>) {
        let start = Instant::now();
        record(format!("reader={} Wake", self.0));
        let _ = self.resume();
        let elapsed = start.elapsed().as_nanos();
        if let Ok(mut trace) = TRACE.try_lock() {
            trace.wakes += 1;
            if trace.nanos.len() < 1024 {
                trace.nanos.push(elapsed);
            }
        }
    }
}

fn stop(id: usize) -> Result<(), Error> {
    let task = TASKS[id].try_lock().map_err(|_| Error::Busy)?.take();
    if let Some(task) = task {
        drop(task);
        record(format!("reader={id} cancelled"));
    }
    Ok(())
}

pub fn stop_all() {
    for id in 0..TASKS.len() {
        let _ = stop(id);
    }
}

pub fn control(client: Client, selector: u64) -> Result<(), Error> {
    let id = match selector {
        6 => 0,
        7 => 1,
        8 => return stop(0),
        9 => return stop(1),
        10 => return flush(client),
        11 => 2,
        12 => return stop(2),
        _ => return Err(Error::Invalid),
    };
    let mut slot = TASKS[id].try_lock().map_err(|_| Error::Busy)?;
    if slot.is_some() {
        return Err(Error::Conflict);
    }
    *slot = Some(Box::pin(observe(client, id)));
    drop(slot);
    Arc::new(Reader(id)).resume()
}

// Keep synchronous logging off the delivery path. Only selector 10 writes
// the buffered prefix and the first 1024 wake durations since the last flush.
#[derive(Default)]
struct Trace {
    text: String,
    wakes: u64,
    nanos: Vec<u128>,
}

static TRACE: Mutex<Trace> = Mutex::new(Trace {
    text: String::new(),
    wakes: 0,
    nanos: Vec::new(),
});

fn record(line: String) {
    if let Ok(mut trace) = TRACE.try_lock() {
        trace.append(&line);
    }
}

impl Trace {
    fn append(&mut self, line: &str) {
        const FULL: &str = "Trace full. Flush with selector 10.\n";
        if self.text.ends_with(FULL) {
            return;
        }
        if self.text.len() + line.len() + 1 + FULL.len() > 8192 {
            self.text.push_str(FULL);
        } else {
            self.text.push_str(line);
            self.text.push('\n');
        }
    }
}

fn flush(client: Client) -> Result<(), Error> {
    let mut trace = std::mem::take(&mut *TRACE.try_lock().map_err(|_| Error::Busy)?);
    let active = TASKS
        .each_ref()
        .map(|slot| slot.try_lock().map(|task| task.is_some()).ok());
    client.log(&trace.text);
    trace.nanos.sort_unstable();
    let n = trace.nanos.len();
    let percentile = |p: usize| {
        trace
            .nanos
            .get((n * p).div_ceil(100).saturating_sub(1))
            .copied()
    };
    client.log(&format!(
        "Observer active={active:?} wakes={} n={n} resume_ns p50={:?} p95={:?} p99={:?} max={:?}",
        trace.wakes,
        percentile(50usize),
        percentile(95),
        percentile(99),
        trace.nanos.last()
    ));
    Ok(())
}

#[test]
fn full_trace_preserves_its_prefix_and_signals_loss_once() {
    let mut trace = Trace::default();
    trace.append("Wake");
    trace.append(&"X".repeat(8192));
    trace.append("Pending");
    assert_eq!(trace.text, "Wake\nTrace full. Flush with selector 10.\n");
}

#[test]
fn two_pending_readers_resume_independently() {
    use std::{future::poll_fn, sync::mpsc};

    let (send, receive) = mpsc::channel();
    for id in [1, 2] {
        let send = send.clone();
        let mut first = true;
        let task = poll_fn(move |cx| {
            if std::mem::take(&mut first) {
                send.send((id, cx.waker().clone())).unwrap();
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        });
        *TASKS[id].try_lock().unwrap() = Some(Box::pin(task));
        Arc::new(Reader(id)).resume().unwrap();
    }
    let (1, old) = receive.try_recv().unwrap() else {
        panic!()
    };
    let (2, live) = receive.try_recv().unwrap() else {
        panic!()
    };
    stop(1).unwrap();
    old.wake();
    assert!(TASKS[1].try_lock().unwrap().is_none());
    assert!(TASKS[2].try_lock().unwrap().is_some());
    live.wake();
    assert!(TASKS[2].try_lock().unwrap().is_none());
    let trace = TRACE.try_lock().unwrap();
    assert!(trace.text.contains("reader=1 cancelled"));
    assert!(!trace.text.contains("reader=1 finished"));
    assert!(trace.text.contains("reader=2 finished Ok(())"));
}
