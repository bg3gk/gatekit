//! Asynchronous InAPI over a guest's own request and delivery channel.
//! Installed [session tasks](crate::session_task) receive [`SessionGame`].
//! [World tasks](crate::world_task) and Console tasks supply
//! [`Game`] as `game`. Another runner can provide its
//! own [`Transport`] without a compiler, JSON or native game pointers.
//!
//! ```no_run
//! use gatekit_sdk::inapi::{Error, HealthEvent, guest::{Game, Transport}};
//!
//! async fn observe(game: Game<impl Transport>) -> Result<HealthEvent, Error> {
//!     let hero = game.party().controlled().await?;
//!     let mut watch = hero.watch_health().await?;
//!     let initial = watch.initial().event;
//!     println!("{initial:?}");
//!     Ok(watch.next().await?.event)
//! }
//! ```
pub use super::task::{SessionGame, WorldGame, emit};
use super::*;

pub use super::{INAPI_COMBAT_WAIT, INAPI_OPEN_WAIT, INAPI_UI_WAIT};

mod input;

/// For a single guest owner and session, deliver exactly one reply to each
/// request using the SDK's operation key and binary payloads. For
/// [`crate::INAPI_COMBAT_SUBSCRIBE`], start observation and retain the
/// request until the first verified snapshot or an error. Suspend a stream
/// read until publication and an action wait until a terminal result or
/// error. Check for buffered results while registering the wait. Never
/// retry an action on transport failure. Reject stale results and release
/// a task's waiters when the task exits or is replaced.
pub trait Transport: Copy {
    fn request(self, key: u32, input: &[u8]) -> impl Future<Output = Result<Vec<u8>, Error>>;
}

/// Access to InAPI through the guest's current session.
#[derive(Clone, Copy)]
pub struct Game<T>(pub T);

impl<T: Transport> Game<T> {
    /// Access local input through the current task.
    pub fn input(self) -> Input<T> {
        Input(self.0)
    }

    /// Read the same character again by its saved identity, even after
    /// switching control. A different world or instance yields `Stale`.
    pub async fn snapshot(self, target: Target) -> Result<Snapshot, Error> {
        let bytes = request(self.0, INAPI_CHARACTER_SNAPSHOT, target).await?;
        decode(&bytes)
    }

    /// Access party queries without choosing a character.
    pub fn party(self) -> Party<T> {
        Party(self.0)
    }

    /// Discover shared Noesis pages and inspect their visual children.
    pub fn ui(self) -> Ui<T> {
        Ui(self.0)
    }

    /// Search for nearby characters and world containers.
    pub fn world(self) -> World<T> {
        World(self.0)
    }

    /// Access the local player's manual reactions and answer tickets.
    pub fn combat(self) -> Combat<T> {
        Combat(self.0)
    }
}

/// Local input owned by this task generation. Session and Console tasks
/// can use it in the menu and in a world. World tasks start on world entry.
/// Mouse and pad support visible, `--hidden` and `--inactive` sessions.
/// Recompute pointer coordinates after a resize and verify the controller's
/// player assignment separately from its connection.
///
/// Start a watch and await its first observation before submitting an
/// action. Check delivery separately from the game's response. Never
/// replay an action after an uncertain reply. A watch may coalesce changes
/// between samples. On [Error::Changed], stop it and start again. Discard
/// observations, watches and tickets on world change. Ending the task
/// releases its watches and held input.
#[derive(Clone, Copy)]
pub struct Input<T>(pub(super) T);

/// Combat requests through this task's transport.
#[derive(Clone, Copy)]
pub struct Combat<T>(pub(super) T);

/// Noesis queries, control activations and row reveals through this task's transport.
#[derive(Clone, Copy)]
pub struct Ui<T>(pub(super) T);

/// A choice bound to this transport. Keep the exact choice and key for recovery.
#[derive(Clone, Copy)]
pub struct Reaction<T> {
    pub(super) client: T,
    pub(super) offer: ReactionOffer,
}

impl<T> std::ops::Deref for Reaction<T> {
    type Target = ReactionOffer;
    fn deref(&self) -> &Self::Target {
        &self.offer
    }
}

impl<T> std::fmt::Debug for Reaction<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.offer.fmt(f)
    }
}

/// A task-owned reader. Replacing the subscription or ending the task
/// releases it. Unsubscribe explicitly to release it while the task runs.
#[must_use]
pub struct ReactionStream<T> {
    pub(super) client: T,
    pub(super) initial: ReactionUpdate,
    pub(super) latest: ReactionUpdate,
    pub(super) closed: bool,
}

impl<T: Transport> ReactionStream<T> {
    /// First verified snapshot and its matching position.
    pub fn initial(&self) -> ReactionUpdate {
        self.initial
    }

    /// Position of the last successfully delivered observation.
    pub fn cursor(&self) -> ReactionCursor {
        self.latest.cursor
    }

    /// Last delivered choice. Host rechecks it when answering.
    pub fn current(&self) -> Result<Option<Reaction<T>>, Error> {
        if self.closed {
            return Err(Error::Stale);
        }
        Ok(self.latest.event.current()?.map(|offer| Reaction {
            client: self.client,
            offer,
        }))
    }
}

/// Search access on the current level.
#[derive(Clone, Copy)]
pub struct World<T>(pub(super) T);

/// Party queries for the single local player.
#[derive(Clone, Copy)]
pub struct Party<T>(pub(super) T);

/// A saved selection. Its identity stays fixed across changes of control.
/// Select again after a world change.
#[derive(Clone, Copy)]
pub struct Character<T> {
    pub(super) client: T,
    pub(super) selection: Controlled,
}

impl<T> std::ops::Deref for Character<T> {
    type Target = Controlled;
    fn deref(&self) -> &Controlled {
        &self.selection
    }
}

impl<T> std::fmt::Debug for Character<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.selection.fmt(f)
    }
}

pub(super) async fn request<R: Record>(
    client: impl Transport,
    key: u32,
    input: R,
) -> Result<Vec<u8>, Error> {
    let mut bytes = vec![0; R::LAYOUT.size];
    input.encode(&mut bytes).ok_or(Error::Invalid)?;
    client.request(key, &bytes).await
}

/// A reader held by the task. A new subscription in the same
/// task replaces this one. Use [`Self::unsubscribe`] to release it early.
/// Completing or cancelling the task releases it too.
#[must_use]
pub struct HealthWatch<T> {
    pub(super) client: T,
    pub(super) initial: HealthUpdate,
    pub(super) latest: HealthUpdate,
    pub(super) closed: bool,
}

impl<T: Transport> HealthWatch<T> {
    /// Snapshot and position captured together during registration.
    pub fn initial(&self) -> HealthUpdate {
        self.initial
    }

    /// Position through which this reader has consumed observations.
    pub fn cursor(&self) -> HealthCursor {
        self.latest.cursor
    }

    /// Await a change, gap or permanent loss. Reset any running delta on
    /// [`HealthEvent::Gap`]. After [`HealthEvent::Ended`] select a new target.
    pub async fn next(&mut self) -> Result<HealthUpdate, Error> {
        if self.closed || self.latest.event.current() == Ok(None) {
            return Err(Error::Stale);
        }
        let bytes = request(self.client, crate::INAPI_HEALTH_NEXT, self.cursor()).await?;
        self.latest =
            health::decode_update(&bytes, Some(self.cursor()))?.ok_or(Error::Unavailable)?;
        Ok(self.latest)
    }

    /// Release this reader without ending the task. Repeated calls return
    /// the same subscription. A closed reader rejects [`Self::next`].
    pub async fn unsubscribe(&mut self) -> Result<HealthSubscription, Error> {
        let id = self.cursor().subscription();
        if !self.closed {
            let bytes = request(self.client, crate::INAPI_HEALTH_UNSUBSCRIBE, id).await?;
            if decode::<HealthSubscription>(&bytes)? != id {
                return Err(Error::Unavailable);
            }
            self.closed = true;
        }
        Ok(id)
    }
}
