use std::{
    fmt::Write,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const WINDOW: Duration = Duration::from_millis(250);
pub(super) const MAX_WINDOW_MS: u64 = 10_000;
const CAPACITY: usize = 64;
const RESULT_CAPACITY: usize = 24;
static ACTIVE: AtomicBool = AtomicBool::new(false);
static TRACE: Mutex<Windows> = Mutex::new(Windows {
    active: None,
    expired: None,
});

struct Windows {
    active: Option<Trace>,
    expired: Option<Trace>,
}

impl Windows {
    fn expire(&mut self, now: Instant) {
        if self.active.as_ref().is_some_and(|trace| now >= trace.end) {
            ACTIVE.store(false, Ordering::SeqCst);
            if self
                .active
                .as_ref()
                .is_some_and(|trace| trace.ticket.is_some())
            {
                self.expired = self.active.take();
            }
        }
    }
}

struct Event {
    elapsed_ns: u128,
    thread: u32,
    result: i32,
}

struct Trace {
    ticket: Option<String>,
    start: Instant,
    end: Instant,
    start_unix_ns: u128,
    total: u64,
    events: Vec<Event>,
    results: Vec<(i32, u64)>,
    other_results: u64,
}

impl Trace {
    fn new(
        ticket: Option<String>,
        start: Instant,
        duration: Duration,
        start_unix_ns: u128,
    ) -> Self {
        Self {
            ticket,
            start,
            end: start + duration,
            start_unix_ns,
            total: 0,
            events: Vec::with_capacity(CAPACITY),
            results: Vec::with_capacity(RESULT_CAPACITY),
            other_results: 0,
        }
    }

    fn record(&mut self, at: Instant, thread: u32, result: i32) {
        if at < self.start || at >= self.end {
            return;
        }
        self.total += 1;
        if let Some((_, count)) = self.results.iter_mut().find(|(code, _)| *code == result) {
            *count += 1;
        } else if self.results.len() < RESULT_CAPACITY {
            self.results.push((result, 1));
        } else {
            self.other_results += 1;
        }
        if self.events.len() < CAPACITY {
            self.events.push(Event {
                elapsed_ns: (at - self.start).as_nanos(),
                thread,
                result,
            });
        }
    }

    fn report(self, command: &str, detail: &str) -> String {
        let mut report = format!(
            "executed={command}\nobserved=window-complete\n{detail}api=vkQueuePresentKHR\nscope=layer-return-observations-all-threads\nstart_unix_ns={}\nwindow_ns={}\ntotal={}\nretained={}\ndropped={}\n",
            self.start_unix_ns,
            (self.end - self.start).as_nanos(),
            self.total,
            self.events.len(),
            self.total - self.events.len() as u64
        );
        for (code, count) in self.results {
            writeln!(report, "result_{code}={count}").expect("writing to a String cannot fail");
        }
        writeln!(report, "result_other={}", self.other_results)
            .expect("writing to a String cannot fail");
        for (index, event) in self.events.iter().enumerate() {
            writeln!(
                report,
                "event_{}={},{},{}",
                index + 1,
                event.elapsed_ns,
                event.thread,
                event.result
            )
            .expect("writing to a String cannot fail");
        }
        report
    }
}

pub(super) fn record(result: i32) {
    if !ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(mut state) = TRACE.lock() {
        // The in-process Vulkan callback supplies the thread identity. The
        // lock serializes observation timestamps and the report's event order.
        let now = Instant::now();
        state.expire(now);
        if let Some(trace) = state.active.as_mut() {
            let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            trace.record(now, thread, result);
        }
    }
}

pub(super) fn expire() {
    if ACTIVE.load(Ordering::SeqCst)
        && let Ok(mut state) = TRACE.lock()
    {
        state.expire(Instant::now());
    }
}

pub(super) fn begin(ticket: &str, duration_ms: u64, until: Instant, creation: u64) -> String {
    let response = |observed| {
        format!(
            "executed=trace-present-begin\nobserved={observed}\nticket={ticket}\nprocess_creation_filetime={creation}\n"
        )
    };
    let Ok(mut state) = TRACE.lock() else {
        return response("trace-window-unavailable");
    };
    let start = Instant::now();
    state.expire(start);
    if state.active.is_some() {
        return response("trace-window-busy");
    }
    let duration = Duration::from_millis(duration_ms);
    if !(1..=MAX_WINDOW_MS).contains(&duration_ms) || start + duration > until {
        return response("trace-window-unavailable");
    }
    let Ok(wall) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return response("trace-window-unavailable");
    };
    state.active = Some(Trace::new(
        Some(ticket.into()),
        start,
        duration,
        wall.as_nanos(),
    ));
    ACTIVE.store(true, Ordering::SeqCst);
    format!(
        "{}api=vkQueuePresentKHR\nscope=layer-return-observations-all-threads\nstart_unix_ns={}\nmax_window_ns={}\n",
        response("window-armed"),
        wall.as_nanos(),
        duration.as_nanos()
    )
}

pub(super) fn end(ticket: &str, creation: u64) -> String {
    let failure = |observed| {
        format!(
            "executed=trace-present-end\nobserved={observed}\nticket={ticket}\nprocess_creation_filetime={creation}\n"
        )
    };
    let Ok(mut state) = TRACE.lock() else {
        return failure("trace-window-unavailable");
    };
    let now = Instant::now();
    state.expire(now);
    let owns = |trace: &Trace| trace.ticket.as_deref() == Some(ticket);
    let (trace, completion) = if state.active.as_ref().is_some_and(owns) {
        ACTIVE.store(false, Ordering::SeqCst);
        let mut trace = state.active.take().expect("matching active trace");
        trace.end = now;
        (trace, "ended")
    } else if state.expired.as_ref().is_some_and(owns) {
        (
            state.expired.take().expect("matching expired trace"),
            "expired",
        )
    } else {
        return failure("trace-ticket-unavailable");
    };
    trace.report(
        "trace-present-end",
        &format!(
            "ticket={ticket}\ncompletion={completion}\nprocess_creation_filetime={creation}\n"
        ),
    )
}

pub(super) fn run(until: Instant) -> String {
    let unavailable = || "executed=unknown\nobserved=trace-window-unavailable\n".into();
    let Ok(mut state) = TRACE.lock() else {
        return unavailable();
    };
    let Ok(wall) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return unavailable();
    };
    let start = Instant::now();
    state.expire(start);
    if state.active.is_some() {
        return unavailable();
    }
    let end = start + WINDOW;
    if end > until {
        ACTIVE.store(false, Ordering::SeqCst);
        return unavailable();
    }
    state.active = Some(Trace::new(None, start, WINDOW, wall.as_nanos()));
    ACTIVE.store(true, Ordering::SeqCst);
    drop(state);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        if left.is_zero() {
            break;
        }
        thread::sleep(left);
    }
    ACTIVE.store(false, Ordering::SeqCst);
    match TRACE.lock().ok().and_then(|mut state| state.active.take()) {
        Some(trace) => trace.report("trace-present", ""),
        None => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_only_in_window_and_counts_overflow() {
        let start = Instant::now();
        let end = start + WINDOW;
        let mut trace = Trace::new(None, start, WINDOW, 1234);
        trace.record(start - Duration::from_nanos(1), 1, -4);
        trace.record(end, 1, -4);
        trace.record(start, 3, -1000001004);
        for _ in 0..CAPACITY {
            trace.record(end - Duration::from_nanos(1), 7, 0);
        }
        let report = trace.report("trace-present", "");
        assert!(report.contains("total=65\nretained=64\ndropped=1\n"));
        assert!(report.contains("event_1=0,3,-1000001004\n"));
        assert!(report.contains("event_64=249999999,7,0\n"));
        assert!(report.contains("result_-1000001004=1\nresult_0=64\nresult_other=0\n"));
        assert!(!report.contains("event_65="));
    }

    #[test]
    fn owner_ticket_controls_end_and_expired_report_remains_readable() {
        let until = Instant::now() + Duration::from_secs(30);
        assert!(begin("a", 1000, until, 123).contains("observed=window-armed"));
        assert!(begin("b", 1000, until, 123).contains("observed=trace-window-busy"));
        assert!(end("b", 123).contains("observed=trace-ticket-unavailable"));
        record(0);
        let report = end("a", 123);
        assert!(report.contains("ticket=a\ncompletion=ended\nprocess_creation_filetime=123"));
        assert!(report.contains("total=1\nretained=1\ndropped=0"));

        assert!(begin("c", 1000, until, 123).contains("observed=window-armed"));
        {
            let mut state = TRACE.lock().unwrap();
            let deadline = state.active.as_ref().unwrap().end;
            state.expire(deadline);
        }
        assert!(!ACTIVE.load(Ordering::SeqCst));
        assert!(begin("d", 1000, until, 123).contains("observed=window-armed"));
        let report = end("c", 123);
        assert!(report.contains("ticket=c\ncompletion=expired"));
        assert!(report.contains("window_ns=1000000000"));
        assert!(ACTIVE.load(Ordering::SeqCst));
        assert!(end("d", 123).contains("completion=ended"));
    }
}
