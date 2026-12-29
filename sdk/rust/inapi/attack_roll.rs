crate::__gatekit_record! {
    /// One server attack roll. The rule changes the critical threshold before
    /// BG3 rolls. The game chooses the natural die, modifiers and outcome.
    /// A zero original means no matching call was observed. A zero threshold
    /// means BG3 supplied no verified threshold. A zero natural means the
    /// result could not be verified. Check Story separately.
    #[derive(Default)]
    AttackRoll {
        /// Critical threshold offered by BG3, in natural d20 points.
        original: i32,
        /// Threshold passed to the game after resolving the rule.
        applied: i32,
        /// Threshold read from the game's returned roll.
        threshold: i32,
        /// Selected d20 face, from 1 to 20.
        natural: i32,
        /// Roll total including modifiers.
        total: i32,
        /// Original difficulty class.
        dc: i32,
        /// BG3 roll classification. 0 ordinary, 1 critical hit, 2 critical miss.
        critical: u32,
        /// 1 after verification of the original game call on release.
        restored: u32,
        /// Time spent in the matched adapter, excluding BG3's own roll.
        elapsed_ns: u64,
    }
}

impl AttackRoll {
    /// Check the shape of the observation, including missing results.
    /// An observation alone does not establish an executed hit.
    pub fn valid(&self) -> bool {
        if self.restored > 1 {
            return false;
        }
        if self.original == 0 {
            return *self
                == Self {
                    restored: self.restored,
                    ..Self::default()
                };
        }
        if !(2..=20).contains(&self.original) || !(2..=20).contains(&self.applied) {
            return false;
        }
        if self.natural == 0 {
            return self.threshold == 0 && self.total == 0 && self.critical == 0;
        }
        matches!(self.threshold, 0 | 2..=20)
            && (1..=20).contains(&self.natural)
            && self.critical <= 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_threshold_is_distinct_from_the_observed_result() {
        let mut roll = AttackRoll::default();
        assert!(roll.valid());
        roll.original = 20;
        assert!(!roll.valid());
        roll.applied = 2;
        assert!(roll.valid());
        roll.natural = 13;
        assert!(roll.valid());
        roll.threshold = 1;
        assert!(!roll.valid());
        roll.threshold = 20;
        roll.total = 18;
        roll.dc = 10;
        roll.restored = 1;
        assert!(roll.valid());
        assert_ne!(roll.applied, roll.threshold);
        let mut bytes = [0; AttackRoll::SIZE];
        roll.encode(&mut bytes).unwrap();
        assert_eq!(AttackRoll::decode(&bytes), Some(roll));
        assert!(AttackRoll::decode(&bytes[1..]).is_none());
        roll.natural = 21;
        assert!(!roll.valid());
        roll.natural = 1;
        roll.critical = 3;
        assert!(!roll.valid());
    }
}
