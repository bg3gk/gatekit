//! Two independent lanes per frontend. Only the initial linked Query calls
//! package code. Queue it on the SDL owner through the normal publication
//! boundary. After that each wake consumes at most one owned journal entry.
use super::super::{ExtensionFeed, ExtensionSample, stream_extension};
use crate::research::inspector::extension_stream::{Request, Source};
use gatekit_session::inspector::Wake;
use serde_json::{Value, json};
use std::{
    io,
    sync::{
        Arc, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

const TAIL: u64 = u64::MAX;

pub(super) struct Snapshot {
    caller: &'static str,
    source: Source,
    result: OnceLock<Result<ExtensionSample, String>>,
    ready: Arc<AtomicBool>,
    wake: Wake,
    feed: OnceLock<Arc<ExtensionFeed>>,
}

impl Snapshot {
    pub(super) fn dispatch(task: Weak<Self>) -> io::Result<u64> {
        // A stop or disconnect before dispatch cancels admission. If it
        // races an admitted read, a successor cannot observe the reply.
        if let Some(task) = task.upgrade() {
            let source = &task.source;
            let sample = stream_extension(
                task.caller,
                &source.registration,
                &source.input,
                source.watch(),
                task.ready.clone(),
                task.wake.clone(),
            )
            .and_then(|(sample, feed)| {
                task.feed.set(feed).map_err(|_| "Duplicate subscription")?;
                Ok(sample)
            });
            task.result
                .set(sample)
                .map_err(|_| io::Error::other("Duplicate stream snapshot"))?;
        }
        Ok(0)
    }
}

struct Reader {
    task: Arc<Snapshot>,
    position: Option<u64>,
    matched: Option<bool>,
    pending: Option<Value>,
    failure: Option<String>,
}

impl Reader {
    fn new(caller: &'static str, source: Source, wake: &Wake) -> Self {
        Self {
            task: Arc::new(Snapshot {
                caller,
                source,
                result: OnceLock::new(),
                ready: Arc::default(),
                feed: OnceLock::new(),
                wake: wake.clone(),
            }),
            position: None,
            matched: None,
            pending: None,
            failure: None,
        }
    }

    fn arm(&self, _: &Wake) -> Result<(), String> {
        self.task.feed.get().ok_or("Missing subscription")?.rearm();
        Ok(())
    }

    fn advance(&mut self, sample: &ExtensionSample) -> Result<(), String> {
        if sample.cursor == TAIL || self.position.is_none() && sample.call_id != 0 {
            return Err("Invalid initial stream position".into());
        }
        if let Some(last) = self.position {
            if sample.cursor < last || sample.call_id != 0 && sample.cursor == last {
                return Err("Stale stream sample".into());
            }
            if sample.call_id == 0 {
                // Entries for other targets can move the shared tail.
                self.position = Some(sample.cursor);
                return Ok(());
            }
        }
        self.pending = self.task.source.update(sample, &mut self.matched)?;
        self.position = Some(sample.cursor);
        Ok(())
    }

    fn pump(&mut self, wake: &Wake) -> bool {
        self.collect(
            wake,
            |reader| {
                reader.task.feed.get().ok_or("No package feed")?.read(
                    reader.position.ok_or("Missing stream position")?,
                    reader.task.source.watch(),
                )
            },
            Self::arm,
        )
    }

    fn collect(
        &mut self,
        wake: &Wake,
        read: impl FnOnce(&Self) -> Result<ExtensionSample, String>,
        arm: impl FnOnce(&Self, &Wake) -> Result<(), String>,
    ) -> bool {
        if self.pending.is_some() {
            return false;
        }
        let read = if let Some(error) = self.failure.take() {
            Err(error)
        } else if self.position.is_none() {
            let task = self.task.clone();
            let Some(result) = task.result.get() else {
                return false;
            };
            result
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|sample| self.advance(sample))
        } else if self.task.ready.swap(false, Ordering::Acquire) {
            read(self).and_then(|sample| self.advance(&sample))
        } else {
            return false;
        };
        if let Err(error) = read.and_then(|()| arm(self, wake)) {
            if self.pending.is_some() {
                // An already returned copy survives concurrent removal.
                self.failure = Some(error);
                wake.notify();
            } else {
                // Query can itself return Changed before there is a baseline.
                // Only a reader with a cursor can lose retained history.
                let reason = if error == "gap" && self.position.is_none() {
                    "Initial query changed"
                } else {
                    error.as_str()
                };
                self.pending = Some(json!({
                    "subscription":self.task.source.subscription, "position":self.position.map(|v| v.to_string()),
                    "event":if reason == "gap" {"Gap"} else {"Ended"}, "reason":reason
                }));
            }
        }
        self.pending.is_some()
    }
}

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Delivery {
    event: Option<Reader>,
    watch: Option<Reader>,
}

impl Delivery {
    pub(super) fn command(
        &mut self,
        caller: &'static str,
        request: Request,
        world: u64,
        wake: &Wake,
    ) -> Result<Value, String> {
        let slot = if request.watch() {
            &mut self.watch
        } else {
            &mut self.event
        };
        let Some(source) = request.prepare(world)? else {
            *slot = None;
            return Ok(json!({"watching":false}));
        };
        if slot.is_some() {
            return Err("Stop the current package stream first".into());
        }
        let ack = json!({"watching":true,"queued":true,"subscription":source.subscription});
        let reader = Reader::new(caller, source, wake);
        *slot = Some(reader);
        Ok(ack)
    }

    pub(super) fn snapshot(&self) -> Option<Weak<Snapshot>> {
        [self.watch.as_ref(), self.event.as_ref()]
            .into_iter()
            .flatten()
            .find(|reader| reader.task.result.get().is_none())
            .map(|reader| Arc::downgrade(&reader.task))
    }

    pub(super) fn pump(&mut self, wake: &Wake) -> bool {
        self.event.as_mut().is_some_and(|r| r.pump(wake))
            | self.watch.as_mut().is_some_and(|r| r.pump(wake))
    }

    pub(super) fn take(&mut self, mut send: impl FnMut(&str, Value)) {
        for (name, slot) in [
            ("extensionEvent", &mut self.event),
            ("extensionWatch", &mut self.watch),
        ] {
            if let Some(row) = slot.as_mut().and_then(|r| r.pending.take()) {
                if matches!(row["event"].as_str(), Some("Gap" | "Ended")) {
                    *slot = None;
                }
                send(name, row);
            }
        }
    }
}
