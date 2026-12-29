//! One-shot, non-blocking delivery shared by deferred game effects.
//! A disconnected client owns no Host subscription after its next drain.
use super::Error;
use gatekit_session::inspector::Wake;
use std::{
    sync::{Arc, Weak, mpsc},
    time::{Duration, Instant},
};

type Delivery<T> = (Instant, Result<T, Error>);

pub(super) struct Signal<T> {
    tx: mpsc::SyncSender<Delivery<T>>,
    wake: Option<Wake>,
}

pub(in crate::player) struct Watch<T> {
    _signal: Arc<Signal<T>>,
    receiver: mpsc::Receiver<Delivery<T>>,
}

impl<T> Watch<T> {
    /// Inspector worker only. Expiry drops the receiver without inferring
    /// whether the UI phase ran.
    pub(super) fn receive(self, limit: Duration) -> Result<T, Error> {
        self.receiver
            .recv_timeout(limit)
            .map_err(|_| Error::Busy)?
            .1
    }

    pub(in crate::player) fn take(&mut self) -> Option<Result<T, Error>> {
        self.take_timed().map(|(_, result)| result)
    }

    pub(in crate::player) fn take_timed(&mut self) -> Option<Delivery<T>> {
        self.receiver.try_recv().ok()
    }
}

pub(super) fn channel<T>(wake: Option<Wake>) -> (Weak<Signal<T>>, Watch<T>) {
    let (tx, receiver) = mpsc::sync_channel(1);
    let signal = Arc::new(Signal { tx, wake });
    (
        Arc::downgrade(&signal),
        Watch {
            _signal: signal,
            receiver,
        },
    )
}

impl<T> Signal<T> {
    pub(super) fn send(&self, result: Result<T, Error>) {
        if self.tx.try_send((Instant::now(), result)).is_ok()
            && let Some(wake) = &self.wake
        {
            wake.notify();
        }
    }
}

#[cfg(test)]
pub(in crate::player) fn fixture<T>(
    wake: &Wake,
) -> (impl Fn(Result<T, Error>) -> bool + use<T>, Watch<T>) {
    let (weak, watch) = channel(Some(wake.clone()));
    (
        move |result| {
            let Some(signal) = weak.upgrade() else {
                return false;
            };
            signal.send(result);
            true
        },
        watch,
    )
}
