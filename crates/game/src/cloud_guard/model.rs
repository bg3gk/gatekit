//! An inert model of store-side persistence. No store client, registry, game,
//! account files or network calls are involved. A debug name belongs to an
//! engine instance, not to a GateKit profile.
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Profile {
    Control,
    A,
    B,
}
use Profile::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum CloudKey {
    PublicSettings,
    PublicSlot,
    DebugSlot(u32),
}
use CloudKey::*;

#[derive(Default)]
struct Store {
    remote: BTreeMap<CloudKey, Profile>,
    pending: Vec<(Profile, CloudKey, Option<Profile>)>,
    events: Vec<(Profile, CloudKey)>,
}

impl Store {
    fn upload(&mut self, from: Profile, key: CloudKey) {
        self.pending.push((from, key, Some(from)));
    }
    fn delete(&mut self, from: Profile, key: CloudKey) {
        self.pending.push((from, key, None));
    }
    fn flush(&mut self) {
        for (from, key, value) in self.pending.drain(..) {
            self.events.push((from, key));
            if let Some(value) = value {
                self.remote.insert(key, value);
            } else {
                self.remote.remove(&key);
            }
        }
    }
    fn restore(&mut self, into: Profile, key: CloudKey) -> Option<Profile> {
        self.events.push((into, key));
        self.remote.get(&key).copied()
    }
}

#[test]
fn delayed_upload_and_restore_are_visible_even_when_endpoints_match() {
    let mut cloud = Store::default();
    cloud.upload(Control, PublicSettings);
    cloud.upload(Control, PublicSlot);
    cloud.flush();
    let before = cloud.remote.clone();
    cloud.upload(A, PublicSettings);
    assert_eq!(cloud.remote, before);
    cloud.flush();
    assert_eq!(cloud.restore(B, PublicSettings), Some(A));
    cloud.delete(A, PublicSlot);
    cloud.flush();
    assert_eq!(cloud.restore(Control, PublicSlot), None);
    cloud.upload(Control, PublicSettings);
    cloud.upload(Control, PublicSlot);
    cloud.flush();
    assert_eq!(cloud.remote, before);
    assert!(cloud.events.contains(&(A, PublicSlot)));
    assert!(cloud.events.contains(&(B, PublicSettings)));
}

#[test]
fn swapped_launch_order_reuses_debug_names_and_conflicts_with_pending_writes() {
    let mut cloud = Store::default();
    cloud.upload(A, DebugSlot(1));
    cloud.flush();
    assert_eq!(cloud.restore(B, DebugSlot(1)), Some(A));
    cloud.upload(B, DebugSlot(1));
    cloud.delete(A, DebugSlot(1));
    cloud.flush();
    assert_eq!(cloud.restore(B, DebugSlot(1)), None);
}

#[test]
fn both_private_profiles_refuse_a_detected_store_before_it_can_queue_changes() {
    for (steam, galaxy) in [(true, false), (false, true)] {
        let mut cloud = Store::default();
        cloud.upload(Control, PublicSlot);
        cloud.flush();
        for profile in [A, B] {
            if super::check_stores(steam, galaxy, |_| Ok(true)).is_ok() {
                cloud.upload(profile, PublicSlot);
            }
        }
        cloud.flush();
        assert_eq!(cloud.restore(Control, PublicSlot), Some(Control));
        assert!(cloud.events.iter().all(|(actor, _)| *actor == Control));
    }
}

#[test]
fn a_client_snapshot_does_not_cover_late_startup() {
    assert!(super::check_stores(true, false, |_| Ok(false)).is_ok());
    assert!(super::check_stores(true, false, |_| Ok(true)).is_err());
    let mut cloud = Store::default();
    cloud.upload(A, PublicSlot);
    cloud.flush();
    assert_eq!(cloud.restore(Control, PublicSlot), Some(A));
}
