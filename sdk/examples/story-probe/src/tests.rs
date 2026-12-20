use super::*;
use observations::{mappings, server};
use std::cell::Cell;

#[derive(Clone)]
struct Fixture([u8; 4096]);

impl Fixture {
    fn ptr(&mut self, at: usize, to: usize) {
        self.0[at..at + 8].copy_from_slice(&to.to_le_bytes());
    }

    fn row(&mut self, index: usize, name: &str, id: u32, tags: &[u8]) {
        let at = 32 + index * 24;
        let label = 512 + index * 64;
        self.ptr(at, label);
        self.0[label..label + name.len()].copy_from_slice(name.as_bytes());
        self.0[at + 8..at + 12].copy_from_slice(&id.to_le_bytes());
        self.0[at + 12..at + 16].copy_from_slice(&(tags.len() as u32).to_le_bytes());
        if !tags.is_empty() {
            self.ptr(at + 16, label + 32);
            self.0[label + 32..label + 32 + tags.len()].copy_from_slice(tags);
        }
    }

    fn node(&mut self, at: usize, next: usize, tag: u16, representation: u8) {
        self.ptr(at, next);
        self.ptr(at + 8, usize::MAX); // A value must never be followed as a pointer.
        self.0[at + 16..at + 18].copy_from_slice(&tag.to_le_bytes());
        self.0[at + 18] = representation;
    }
}

impl Memory for Fixture {
    fn copy(&self, address: usize, out: &mut [u8]) -> bool {
        let Some(bytes) = self.0.get(address..).and_then(|rest| rest.get(..out.len())) else {
            return false;
        };
        out.copy_from_slice(bytes);
        true
    }
}

fn fixture() -> Fixture {
    let mut f = Fixture([0; 4096]);
    f.row(0, "RequestCanUse", 0x8000219b, &[6, 7, 1]);
    f.row(1, "GetHostCharacter", 0x8000038a, &[6]);
    f.row(2, "SavegameLoaded", 0x8000222b, &[]);
    f.node(128, 152, 6, 1);
    f.node(152, 176, 7, 1);
    f.node(176, 0, 1, 0);
    f
}

#[test]
fn owned_mapping_survives_release_and_typed_chain_checks_the_end() {
    let mut f = fixture();
    let mut table = mappings(&f, 32, 3).unwrap();
    let rows = table.report["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row["match"] == true));
    f.0[32..104].fill(0xcc);
    f.0[512..720].fill(0xcc);
    let sample = table.sample(&f, 0x8000219b, 128).unwrap();
    assert_eq!(sample["tags"], json!([6, 7, 1]));
    assert_eq!(sample["byte18"], json!([1, 1, 0]));
    assert_eq!(sample["match"], true);
    assert_eq!(table.sample(&f, 0x8000222b, 0).unwrap()["match"], true);
    assert_eq!(table.sample(&f, 0x8000222b, 128).unwrap()["match"], false);
    assert!(table.sample(&f, 0x8000038a, 128).is_none());
    for next in [128, 4096, usize::MAX] {
        f.ptr(128, next);
        assert_eq!(table.sample(&f, 0x8000219b, 128).unwrap()["match"], false);
    }
    f.ptr(128, 152);
    f.ptr(176, 128);
    assert_eq!(table.sample(&f, 0x8000219b, 128).unwrap()["match"], false);
    f.ptr(176, 0);
    f.0[144] = 5;
    assert_eq!(table.sample(&f, 0x8000219b, 128).unwrap()["match"], false);
}

#[test]
fn rejected_signature_never_becomes_an_event() {
    for (name, handle, tags) in [
        ("RequestCanUse", 0x8000219b, &[5, 7, 1][..]),
        ("RequestCanUse", 0x8000219b, &[6, 7]),
        ("RequestCanUse", 0x8000219a, &[6, 7, 1]),
        ("RequestCanUseExtra", 0x8000219b, &[6, 7, 1]),
    ] {
        let mut f = Fixture([0; 4096]);
        f.row(0, name, handle, tags);
        let mut table = mappings(&f, 32, 1).unwrap();
        assert!(table.sample(&f, handle, 128).is_none());
    }
}

#[test]
fn invalid_ranges_aliases_and_stale_generations_are_rejected() {
    let f = fixture();
    for (base, n) in [
        (0, 1),
        (32, 0),
        (32, 20_001),
        (33, 1),
        (usize::MAX - 7, 1),
        (4088, 2),
    ] {
        assert!(mappings(&f, base, n).is_err());
    }
    for (at, to) in [(32, 0), (48, 0), (32, 4100), (48, 4100), (56, 512)] {
        let mut bad = f.clone();
        bad.ptr(at, to);
        assert!(mappings(&bad, 32, 3).is_err());
    }
    let mut bad = f.clone();
    bad.row(1, "GetHostCharacter", 0x8000219b, &[6]);
    let mut state = State::default();
    state.publish(1, 33, mappings(&f, 32, 3));
    let active = state.active.as_ref().unwrap();
    assert!(active.current(1, 33));
    assert!(!active.current(1, 44));
    assert!(!active.current(2, 33));
    let report = state.publish(2, 33, mappings(&bad, 32, 3));
    assert_eq!(report["error"], "duplicate handle");
    assert!(state.active.is_none());
    state.publish(3, 44, mappings(&f, 32, 3));
    assert!(state.active.unwrap().current(3, 44));
}

#[test]
fn cap_each_event_independently_per_mapping() {
    let f = fixture();
    for _ in 0..2 {
        let mut table = mappings(&f, 32, 3).unwrap();
        for n in 1..=8 {
            assert_eq!(table.sample(&f, 0x8000219b, 128).unwrap()["sample"], n);
        }
        assert!(table.sample(&f, 0x8000219b, 128).is_none());
        assert_eq!(table.sample(&f, 0x8000222b, 0).unwrap()["sample"], 1);
    }
}

#[test]
fn server_snapshot_compares_both_reads_with_the_image_specific_sample() {
    let mut f = Fixture([0; 4096]);
    f.ptr(104, 160);
    f.ptr(160 + 0xa0, 512);
    f.ptr(520, 704);
    f.ptr(704, 0x57fc468 + 64);
    f.ptr(528, 13);
    f.ptr(160 + 0x2b0, 1024);
    f.0[1024 + 0x191] = 1;
    assert_eq!(
        server(&f, 64, 40, 0x57fc468).unwrap()["matches_loaded_sample"],
        true
    );
    assert_eq!(
        server(&f, 64, 40, 0x57e7878).unwrap()["matches_loaded_sample"],
        false
    );
    struct Replacement(Fixture, Cell<bool>);
    impl Memory for Replacement {
        fn copy(&self, address: usize, out: &mut [u8]) -> bool {
            if address == 104 && self.1.replace(true) {
                out.copy_from_slice(&192usize.to_le_bytes());
                true
            } else {
                self.0.copy(address, out)
            }
        }
    }
    let changed = server(&Replacement(f.clone(), Cell::new(false)), 64, 40, 0x57fc468).unwrap();
    assert_eq!(changed["stable"], false);
    assert_eq!(changed["matches_loaded_sample"], false);
    f.ptr(160 + 0xa0, 0);
    assert!(server(&f, 64, 40, 0x57fc468).is_none());
}

#[test]
#[cfg(feature = "inventory")]
fn inventory_requires_all_four_verified_signatures() {
    let mut f = Fixture([0; 4096]);
    f.row(0, "TemplateIsInInventory", 0x80000a72, &[21, 5, 1]);
    f.row(1, "GetItemByTemplateInInventory", 0x80000a8a, &[21, 5, 7]);
    f.row(2, "GetInventoryOwner", 0x800010ca, &[5, 5]);
    f.row(3, "GetTemplate", 0x80001dca, &[5, 5]);
    assert!(mappings(&f, 32, 4).unwrap().inventory());
    assert!(!mappings(&f, 32, 3).unwrap().inventory());
    f.row(1, "GetItemByTemplateInInventory", 0x80000a8a, &[21, 5, 5]);
    assert!(!mappings(&f, 32, 4).unwrap().inventory());
}

#[test]
#[cfg(feature = "dialogue")]
fn dialogue_requires_actor_query_tags_and_never_accepts_a_call_handle() {
    use observations::Read;
    let mut f = Fixture([0; 4096]);
    let rows = [
        Read::Exists,
        Read::Character,
        Read::OnStage,
        Read::InCombat,
        Read::HasDialog,
        Read::Template,
        Read::Region,
        Read::Position,
    ];
    for (index, op) in rows.into_iter().enumerate() {
        f.row(index, op.name(), op.handle(), op.types());
    }
    assert!(mappings(&f, 32, 8).unwrap().dialogue());
    assert!(!mappings(&f, 32, 7).unwrap().dialogue());
    f.row(0, "Exists", Read::Exists.handle() - 1, &[5, 1]);
    assert!(!mappings(&f, 32, 8).unwrap().dialogue());
    f.row(0, "Exists", Read::Exists.handle(), &[6, 1]);
    assert!(!mappings(&f, 32, 8).unwrap().dialogue());
}

#[test]
#[cfg(feature = "dialogue")]
fn dialogue_request_name_must_survive_the_first_32_bytes() {
    let mut f = Fixture([0; 4096]);
    let name = "CharacterMoveToAndTalkRequestDialog";
    f.row(0, name, 0x80000803, &[6, 5, 11, 4]);
    // The 35-byte label occupies the fixture's usual type position.
    f.ptr(48, 4000);
    f.0[512..512 + name.len()].copy_from_slice(name.as_bytes());
    f.0[512 + name.len()] = 0;
    f.0[4000..4004].copy_from_slice(&[6, 5, 11, 4]);
    let t = mappings(&f, 32, 1).unwrap();
    assert_eq!(t.report["rows"][0]["match"], true);
    f.0[512 + name.len()] = b'X';
    assert_eq!(mappings(&f, 32, 1).unwrap().report["rows"], json!([]));
}

#[test]
fn sample_requires_the_exact_retail_event_all_five_verified_queries_and_mapping_thread() {
    const ID: u32 = 0x800020eb;
    let mut f = Fixture([0; 4096]);
    f.row(0, "LevelGameplayStarted", ID, &[4, 1]);
    f.row(1, "GetUserCount", 0x800016c2, &[1]);
    f.row(2, "GetHostCharacter", 0x8000038a, &[6]);
    f.row(3, "IsPlayer", 0x80000562, &[6, 1]);
    f.row(4, "GetRegion", 0x800019a2, &[5, 4]);
    f.row(5, "GetPosition", 0x800010fa, &[5, 3, 3, 3]);
    f.node(2048, 2072, 4, 1);
    f.node(2072, 0, 1, 0);
    f.ptr(2080, 0);
    let mut incomplete = mappings(&f, 32, 5).unwrap();
    assert!(!incomplete.take_start(&f, ID, 2048, true));
    let mut bad = f.clone();
    bad.row(3, "IsPlayer", 0x80000562, &[5, 1]);
    assert!(
        !mappings(&bad, 32, 6)
            .unwrap()
            .take_start(&f, ID, 2048, true)
    );
    let mut table = mappings(&f, 32, 6).unwrap();
    assert!(!table.take_start(&f, ID, 2048, false));
    assert!(!table.take_start(&f, 0x8000222b, 2048, true));
    for offset in [2048, 2064, 2066, 2072, 2080, 2088, 2090] {
        let mut bad = f.clone();
        bad.0[offset] ^= 1;
        assert!(!table.take_start(&bad, ID, 2048, true));
    }
    assert!(table.take_start(&f, ID, 2048, true));
    assert!(!table.take_start(&f, ID, 2048, true));
    assert!(mappings(&f, 32, 6).unwrap().take_start(&f, ID, 2048, true));
}
