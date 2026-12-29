//! A single controlled main-hand attack, observed at the server Story drain.
use super::*;
use crate::{
    INAPI_ATTACK_BEGIN, INAPI_ATTACK_COMMAND, INAPI_ATTACK_NEXT, INAPI_ATTACK_UNSUBSCRIBE,
};

/// Two distinct, current character instances in the same world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponAttack {
    pub actor: Target,
    pub enemy: Target,
}
impl WeaponAttack {
    pub const SIZE: usize = Target::SIZE * 2;

    /// Check for two distinct target identities in one world. Host checks combat eligibility.
    pub fn valid(&self) -> bool {
        self.actor.world != 0
            && self.actor.world == self.enemy.world
            && self.actor.uuid != self.enemy.uuid
            && self.actor.instance != self.enemy.instance
            && [self.actor, self.enemy]
                .iter()
                .all(|t| t.uuid != [0; 16] && t.instance != 0)
    }

    /// Encode a valid actor and enemy into exactly [Self::SIZE] bytes.
    pub fn encode(&self, bytes: &mut [u8]) -> Option<()> {
        if !self.valid() || bytes.len() != Self::SIZE {
            return None;
        }
        let (actor, enemy) = bytes.split_at_mut(Target::SIZE);
        self.actor.encode(actor)?;
        self.enemy.encode(enemy)
    }

    /// Decode both targets and reject invalid identities.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (actor, enemy) = bytes.split_at_checked(Target::SIZE)?;
        let key = Self {
            actor: Target::decode(actor)?,
            enemy: Target::decode(enemy)?,
        };
        key.valid().then_some(key)
    }
}

// Service fields are scalars or arrays. Keep the nested roll typed in Rust
// while exposing its exact fixed-width byte array to the wire codec.
macro_rules! attack_state {
    ($($(#[$doc:meta])* $field:ident: $ty:ty),+ $(,)?) => {
        mod wire {
            use super::AttackRoll;
            crate::__gatekit_record! { AttackState { $($field: $ty,)+ roll: [u8; AttackRoll::SIZE] } }
        }
        /// One observation. Handles are opaque server identities in this world.
        #[derive(Clone, Copy, Debug, Default, PartialEq)]
        pub struct AttackState {
            $($(#[$doc])* pub $field: $ty,)+
            /// Engine roll associated with the attack, if observed.
            pub roll: AttackRoll,
        }
        impl Record for AttackState {
            const LAYOUT: crate::services::Layout = wire::AttackState::LAYOUT;
            fn decode(bytes: &[u8]) -> Option<Self> {
                let w = wire::AttackState::decode(bytes)?;
                Some(Self { $($field: w.$field,)+ roll: AttackRoll::decode(&w.roll)? })
            }
            fn encode(&self, bytes: &mut [u8]) -> Option<()> {
                let mut roll = [0; AttackRoll::SIZE];
                self.roll.encode(&mut roll)?;
                wire::AttackState { $($field: self.$field,)+ roll }.encode(bytes)
            }
        }
    }
}
attack_state! {
    actor_handle: u64,
    enemy_handle: u64,
    combat: u64,
    /// Combat round.
    turn: u32,
    /// One during the actor's turn.
    active: u32,
    /// One if the supported main-hand attack meets the adapter's prerequisites.
    available: u32,
    /// Remaining action points.
    actions: u32,
    /// Enemy hit points at sampling time.
    hp: i32,
    /// Equipped weapon UUID.
    weapon: [u8;16],
    /// Main hand, 1 for melee and 2 for ranged.
    spell: u32,
    /// Zero for ordinary rolls, otherwise the installed critical threshold.
    threshold: i32,
    /// Story action joining the use and hit or miss notifications.
    action_id: i32,
    /// Main-hand spell observed on the Story action, independent of current availability.
    action_spell: u32,
    /// Damage reported by AttackedBy.
    damage: i32,
    /// One when CriticalHitBy corroborates the Story action.
    critical_hit: u32,
    /// 0 sample, 1 use, 2 miss, 3 damage, 4 zero damage without a confirmed miss.
    outcome: u32,
    /// Zero for the baseline and passive observations.
    request: u64,
}
impl AttackState {
    pub const SIZE: usize = wire::AttackState::SIZE;
    /// Check the encoded identities, ranges and consistency of this observation.
    pub fn valid(&self) -> bool {
        self.actor_handle != 0
            && self.enemy_handle != 0
            && self.actor_handle != self.enemy_handle
            && self.active <= 1
            && self.available <= 1
            && self.spell <= 2
            && self.action_spell <= 2
            && self.critical_hit <= 1
            && matches!(self.threshold, 0 | 2..=20)
            && self.roll.valid()
            && (self.available == 0
                || (self.combat != 0
                    && self.active == 1
                    && self.actions > 0
                    && self.spell != 0
                    && self.weapon != [0; 16]))
            && (self.outcome == 0 || (self.action_spell != 0 && self.request == 0))
            && (self.critical_hit == 0 || self.outcome >= 3)
            && (self.outcome != 1 || self.roll == AttackRoll::default())
            && match self.outcome {
                0 => {
                    self.damage == 0
                        && ((self.action_id == 0
                            && self.action_spell == 0
                            && self.roll == AttackRoll::default())
                            || (self.request > 0
                                && self.action_id > 0
                                && self.action_spell > 0
                                && self.roll.original != 0))
                }
                1 | 2 | 4 => self.action_id > 0 && self.damage == 0,
                3 => self.action_id > 0 && self.damage > 0,
                _ => false,
            }
    }
}
impl server_watch::Sample for AttackState {
    fn valid_at(&self, position: u64) -> bool {
        self.valid() && (position != 1 || (self.request == 0 && self.outcome == 0))
    }
}
pub type AttackUpdate = server_watch::Update<AttackState>;
pub type AttackCommand = server_watch::Command<INAPI_ATTACK_COMMAND>;
#[doc(hidden)]
pub const ATTACK_UPDATE_SIZE: usize = AttackUpdate::SIZE;
#[doc(hidden)]
pub fn encode_attack_update(result: Result<Option<AttackUpdate>, Error>) -> Vec<u8> {
    server_watch::encode_update(result)
}

/// One native subscription. Closing cancels pending work and ends observation.
/// It cannot undo an attack already submitted to BG3.
#[must_use]
pub struct AttackWatch(server_watch::Reader);
impl Game {
    /// Watch a controlled actor and an enemy in offline combat on the reference Steam build.
    /// Read the baseline before issuing commands. A gap ends continuity.
    /// Only one reader can be active. An invalid pair returns [Error::Invalid].
    /// A world change can invalidate the reader with [Error::Stale].
    ///
    /// This example expects a direct main-hand attack costing one Action Point,
    /// with no other attacks by the same pair. Poll from native callbacks on
    /// the actor's turn. A missing observation leaves the outcome unknown.
    ///
    /// ```no_run
    /// use gatekit_sdk::inapi::{AttackState, Error, Game, Target, WeaponAttack};
    ///
    /// async fn strike(game: Game, enemy: Target) -> Result<AttackState, Error> {
    ///     let actor = game.party().controlled()?.target();
    ///     let mut watch = game.watch_attack(WeaponAttack { actor, enemy })?;
    ///     let before = watch.next().await?.state;
    ///     if before.available != 1 { return Err(Error::Unavailable); }
    ///     watch.attack(1)?;
    ///     let sent = watch.next().await?.state;
    ///     if sent.request != 1 { return Err(Error::OutcomeUnknown); }
    ///     let used = watch.next().await?.state;
    ///     if used.outcome != 1 || used.action_spell != before.spell {
    ///         return Err(Error::OutcomeUnknown);
    ///     }
    ///     let result = watch.next().await?.state;
    ///     if result.action_id != used.action_id || result.outcome < 2
    ///         || result.actions.checked_add(1) != Some(before.actions) {
    ///         return Err(Error::OutcomeUnknown);
    ///     }
    ///     watch.unsubscribe()?;
    ///     Ok(result)
    /// }
    /// ```
    pub fn watch_attack(&self, key: WeaponAttack) -> Result<AttackWatch, Error> {
        let mut input = [0; WeaponAttack::SIZE];
        key.encode(&mut input).ok_or(Error::Invalid)?;
        let id: ReactionSubscription = read(self.0, INAPI_ATTACK_BEGIN, &input)?;
        let watch = AttackWatch(server_watch::Reader::new(self.0, id));
        if id.world != key.actor.world {
            return Err(Error::Stale);
        }
        Ok(watch)
    }
}
impl AttackWatch {
    /// Supported critical thresholds in natural d20 points.
    pub const THRESHOLDS: std::ops::RangeInclusive<i32> = 2..=20;
    /// Position of the last delivered observation, initially zero.
    pub fn cursor(&self) -> ReactionCursor {
        self.0.cursor
    }
    /// Wait for a buffered observation. Dropping this future cancels just the wait.
    pub async fn next(&mut self) -> Result<AttackUpdate, Error> {
        self.0
            .next(INAPI_ATTACK_NEXT, &mut [0; ATTACK_UPDATE_SIZE])
            .await
    }
    /// Consume one buffered update without requesting another sample.
    pub fn try_next(&mut self) -> Result<Option<AttackUpdate>, Error> {
        self.0
            .try_next(INAPI_ATTACK_NEXT, &mut [0; ATTACK_UPDATE_SIZE])
    }
    /// At a result cursor this also reads the recorded decision, if available.
    /// The action ID, spell and roll refer to that past attack. Action points
    /// and HP are sampled again. The next roll has no proposal yet.
    /// Request a fresh server observation. Use increasing nonzero numbers for
    /// all commands and await the corresponding update before the next command.
    pub fn sample(&mut self, request: u64) -> Result<(), Error> {
        self.0.command::<INAPI_ATTACK_COMMAND>(0, request)
    }
    /// Request Attack with AlwaysHit off. Admission does not imply execution.
    /// The numbered update contains the pre-dispatch state.
    /// Check the passive outcome and action cost. Never replay an uncertain attack.
    pub fn attack(&mut self, request: u64) -> Result<(), Error> {
        self.0.command::<INAPI_ATTACK_COMMAND>(1, request)
    }
    /// Cheat. Replace the critical threshold before the engine rolls.
    /// Values outside [Self::THRESHOLDS] return [Error::Invalid].
    pub fn install(&mut self, request: u64, threshold: i32) -> Result<(), Error> {
        if !Self::THRESHOLDS.contains(&threshold) {
            return Err(Error::Invalid);
        }
        self.0
            .command::<INAPI_ATTACK_COMMAND>(threshold as u32, request)
    }
    /// Withdraw the correction for subsequent attacks.
    /// Wait for a numbered update with threshold zero.
    pub fn remove(&mut self, request: u64) -> Result<(), Error> {
        self.0.command::<INAPI_ATTACK_COMMAND>(21, request)
    }
    /// Release this reader. A dispatched attack can still take effect.
    pub fn unsubscribe(&mut self) -> Result<(), Error> {
        self.0.unsubscribe(INAPI_ATTACK_UNSUBSCRIBE)
    }
}
impl Drop for AttackWatch {
    fn drop(&mut self) {
        let _ = self.unsubscribe();
    }
}

#[cfg(test)]
mod tests;
