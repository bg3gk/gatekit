use super::*;
use std::cell::Cell;

const CLIENT: usize = 0x100;
const MACHINE: usize = 0x300;
const STATE: usize = 0x400;
const WORLD: usize = 0x500;
const SERVER: usize = 0x800;
const SERVER_MACHINE: usize = 0xb00;
const SERVER_STATE: usize = 0xc00;
const SERVER_WORLD: usize = 0xd00;

#[repr(align(8))]
struct Bytes([u8; 0x4000]);

pub(in crate::player) struct Fixture {
    pub(in crate::player) provider: Provider,
    data: Box<Bytes>,
}

impl Fixture {
    pub(in crate::player) fn loaded() -> protocol::Slot {
        protocol::Slot {
            name: "Slot".into(),
            time: 42,
            keys: [0x10, 0x100010],
        }
    }

    pub(in crate::player) fn destination() -> protocol::Slot {
        protocol::Slot {
            name: "Other".into(),
            time: 53,
            keys: [0x10, 0x200010],
        }
    }

    fn new(image: Layout) -> Self {
        let data = Box::new(Bytes([0; 0x4000]));
        let base = data.0.as_ptr() as usize;
        // Relocate the globals and one dereferenced table into this page.
        let image = Layout {
            client: 0,
            server: 8,
            manager: 16,
            strings: 24,
            authority_table: 0x1800,
            authority: 0x1860,
            ..image
        };
        let mut f = Self {
            provider: Provider { base, image },
            data,
        };
        for (offset, target) in [
            (image.client, CLIENT),
            (image.server, SERVER),
            (image.manager, 0x1620),
            (image.strings, 0x2000),
            (0x3140, 0x3200),
            (0x3208, 0x3300),
            (CLIENT + 0x88, 0x1020),
            (CLIENT + 0x98, 0x1030),
            (0x1020, image.authority_table),
            (image.authority_table + 0x48, image.authority),
            (CLIENT + 0x90, MACHINE),
            (CLIENT + 0x1a8, WORLD),
            (MACHINE, STATE),
            (STATE, image.client_running),
            (STATE + 8, MACHINE),
            (WORLD + 0x30, 0xf00),
            (WORLD + 0x210, 0xf10),
            (SERVER + 0xa0, SERVER_MACHINE),
            (SERVER + 0x2b0, SERVER_WORLD),
            (SERVER_MACHINE + 8, SERVER_STATE),
            (SERVER_STATE, image.server_running),
            (SERVER_STATE + 8, SERVER_MACHINE),
        ] {
            f.pointer(offset, target);
        }
        f.word(MACHINE + 8, RUNNING);
        f.word(STATE + 16, RUNNING);
        f.word(WORLD + 0x38, 933);
        f.word(WORLD + 0x3c, 933);
        f.data.0[WORLD + 0x191] = 1;
        f.word(SERVER_MACHINE + 16, SERVER_RUNNING);
        f.word(SERVER_STATE + 16, SERVER_RUNNING);
        f.data.0[SERVER_WORLD + 0x191] = 1;
        f.word(0x1030 + 0x56c, 1);
        f.data.0[image.authority..][..39].copy_from_slice(&image.server_check());
        f.data.0[0x1620 + 0xfd] = 1;
        f.data.0[0x1720..0x1724].copy_from_slice(b"Slot");
        f.word(0x1730, 4);
        f.word(0x1734, 15);
        let slot = Self::loaded();
        f.word(CLIENT + 0xd0, Self::destination().keys[1]);
        f.word(CLIENT + 0xd4, slot.keys[0]);
        f.word(0x1774, slot.keys[0]);
        f.word(0x1778, slot.keys[1]);
        f.word(0x1788, 42);
        f.word(0x3088, 64);
        f.word(0x3090, 3);
        f.word(0x30c0, 2);
        for (i, id) in [
            "aaaaaaaa-1234-1234-1234-123456789abc",
            "bbbbbbbb-1234-1234-1234-123456789abc",
            "cccccccc-1234-1234-1234-123456789abc",
        ]
        .into_iter()
        .enumerate()
        {
            let start = 0x3300 + i * 64;
            f.word(start + 8, 36);
            f.data.0[start + 24..][..36].copy_from_slice(id.as_bytes());
        }
        f
    }

    pub(in crate::player) fn local() -> Self {
        Self::new(VULKAN)
    }

    pub(in crate::player) fn replace_session(&mut self) {
        self.word(CLIENT + 0xd0, Self::loaded().keys[1]);
    }

    fn pointer(&mut self, offset: usize, target: usize) {
        let bytes = (self.provider.base + target).to_le_bytes();
        self.data.0[offset..][..8].copy_from_slice(&bytes);
    }

    fn word(&mut self, offset: usize, n: u32) {
        self.data.0[offset..][..4].copy_from_slice(&n.to_le_bytes());
    }

    pub(in crate::player) fn phase(&mut self, phase: u32) -> Option<Sample> {
        let state = if phase == RUNNING { STATE } else { STATE + 32 };
        self.pointer(MACHINE, state);
        self.word(MACHINE + 8, phase);
        self.pointer(
            state,
            if phase == SAVE {
                self.provider.image.client_save
            } else {
                self.provider.image.client_running + (state - STATE)
            },
        );
        self.pointer(state + 8, MACHINE);
        self.word(state + 16, phase);
        self.provider.current()
    }

    pub(in crate::player) fn server(&mut self, saving: bool) {
        let (phase, table, address) = if saving {
            (
                SERVER_SAVE,
                self.provider.image.server_save,
                SERVER_STATE + 32,
            )
        } else {
            (
                SERVER_RUNNING,
                self.provider.image.server_running,
                SERVER_STATE + 64,
            )
        };
        self.pointer(SERVER_MACHINE + 8, address);
        self.word(SERVER_MACHINE + 16, phase);
        self.pointer(address, table);
        self.pointer(address + 8, SERVER_MACHINE);
        self.word(address + 16, phase);
    }
}

#[test]
fn process_keys_select_two_checked_uuids_without_persisting_the_indexes() {
    for image in [DX11, VULKAN] {
        let mut f = Fixture::new(image);
        let expected = "aaaaaaaa-1234-1234-1234-123456789abc";
        let first = "bbbbbbbb-1234-1234-1234-123456789abc";
        let second = "cccccccc-1234-1234-1234-123456789abc";
        let loaded = f.provider.select(Fixture::loaded()).unwrap();
        assert!(loaded.matches(expected, first));
        assert!(!loaded.matches(expected, second));
        assert!(!loaded.matches(first, expected));
        let prior = f.provider.current().unwrap();
        assert_eq!(prior.campaign_key, loaded.slot.keys[0]);
        f.word(CLIENT + 0xd4, 0x200010);
        let replacement = f.provider.current().unwrap();
        assert!(!replacement.continues(prior, Resume::Save));
        assert!(!replacement.continues(prior, Resume::Pause));
        // Reusing the same slot name and time cannot replace the archive ID.
        let mut changed = Fixture::loaded();
        changed.keys = Fixture::destination().keys;
        assert!(
            f.provider
                .select(changed)
                .unwrap()
                .matches(expected, second)
        );
        for key in [u32::MAX, 0x20, 0x300010, 0x11] {
            let mut bad = Fixture::loaded();
            bad.keys[0] = key;
            assert!(f.provider.select(bad).is_none());
        }
        for field in [
            0x3088, 0x3090, 0x30c0, 0x3140, 0x3208, 0x3308, 0x3318, 0x333c,
        ] {
            let old = word(&f.data.0, field);
            f.word(field, if old == 0 { 1 } else { 0 });
            assert!(f.provider.select(Fixture::loaded()).is_none(), "{field:x}");
            f.word(field, old);
        }
    }
}

#[test]
fn a_loaded_record_alone_does_not_establish_save_authority() {
    for image in [DX11, VULKAN] {
        let mut f = Fixture::new(image);
        let slot = Fixture::loaded();
        assert!(f.provider.loaded(&slot));
        for field in [0x1774, 0x1778] {
            let key = word(&f.data.0, field);
            f.word(field, key + 9);
            assert!(!f.provider.loaded(&slot));
            f.word(field, key);
        }
        f.word(0x1788, 41);
        assert!(!f.provider.loaded(&slot));
        let running = f.provider.current().unwrap();
        assert!(f.provider.qualified(running, false));
        assert!(!f.provider.qualified(running, true));
        let early = f.phase(SAVE).unwrap();
        assert!(!f.provider.qualified(early, true));
        f.server(true);
        let saving = f.provider.current().unwrap();
        assert!(f.provider.qualified(saving, true));
        for n in [1, 2, 3] {
            f.word(0x1030 + 0x56c, n);
            assert!(f.provider.qualified(saving, true));
        }
        let layout = f.provider.image;
        f.data.0[layout.authority + 1] ^= 1;
        assert!(!f.provider.qualified(saving, true));
        f.data.0[layout.authority + 1] ^= 1;
        f.pointer(CLIENT + 0x98, 0x1040);
        assert!(!f.provider.qualified(saving, true));
        f.pointer(CLIENT + 0x98, 0x1030);
        f.pointer(0x1848, layout.authority + 8);
        assert!(!f.provider.qualified(saving, true));
    }
}

#[test]
fn accepting_another_local_player_cannot_grant_or_revoke_server_authority() {
    for image in [DX11, VULKAN] {
        let mut f = Fixture::new(image);
        let running = f.provider.current().unwrap();
        f.pointer(SERVER + 0xa8, 0x1900);
        for count in [1, 1, 2, 1] {
            f.word(0x1030 + 0x56c, count);
            f.word(0x1900 + 0x69c, count);
            assert!(f.provider.qualified(running, false));
            for phase in [0, 1, 3, 4, 7, 11, 15] {
                f.word(SERVER_MACHINE + 16, phase);
                f.word(SERVER_STATE + 16, phase);
                assert!(!f.provider.qualified(running, false));
                assert!(f.provider.current().is_none());
            }
            f.word(SERVER_MACHINE + 16, SERVER_RUNNING);
            f.word(SERVER_STATE + 16, SERVER_RUNNING);
        }
    }
}

#[test]
fn only_qualified_renderer_digests_select_a_layout() {
    let images = gatekit_game::installation::stock_images();
    assert_eq!(layout(&images["bg3.exe"]).unwrap().client, VULKAN.client);
    assert_eq!(layout(&images["bg3_dx11.exe"]).unwrap().client, DX11.client);
    assert!(layout(&"0".repeat(64)).is_none());
}

#[test]
#[ignore = "requires GATEKIT_ORIGINAL_BIN with the exact Steam 27290467 game images"]
fn verified_state_tables_and_dispatch_slots() -> gatekit_tadpole::Result<()> {
    use gatekit_tadpole::{analysis::disassemble, file::PeFile};
    use std::{env, path::PathBuf};

    let bin = PathBuf::from(env::var_os("GATEKIT_ORIGINAL_BIN").expect("Set GATEKIT_ORIGINAL_BIN"));
    assert!(bin.is_absolute());
    let stock = gatekit_game::installation::stock_images();
    for (name, client, server) in [
        ("bg3_dx11.exe", 0x1ff6ab7, 0x2a3950f),
        ("bg3.exe", 0x1ff7cf7, 0x2a3941f),
    ] {
        let mut file = PeFile::open(&bin.join(name))?;
        let digest = file.sha256()?;
        assert_eq!(digest, stock[name]);
        let image = layout(&digest).unwrap();
        let base = file.info.image_base;
        let slot = file.read_rva(image.listener_slot.into(), 8)?;
        assert_eq!(slot, (base + image.listener as u64).to_le_bytes());
        assert_eq!(file.read_rva(image.listener as u64, 16)?, listener::CODE);
        let message = image.save_method as u64;
        assert_eq!(file.read_rva(message, 16)?, protocol::CODE);
        assert_eq!(
            file.read_rva(image.authority_table as u64 + 0x48, 8)?,
            (base + image.authority as u64).to_le_bytes()
        );
        assert_eq!(
            file.read_rva(image.authority as u64, 39)?,
            image.server_check()
        );
        for (ctor, target) in [(client, image.client_save), (server, image.server_save)] {
            let code = disassemble(&file.read_rva(ctor, 7)?, ctor);
            assert_eq!(code[0].memory_reference, Some(target as u64));
        }
        // A direct-call cross-reference search misses virtual dispatch.
        let section = file
            .info
            .sections
            .iter()
            .find(|s| s.name == ".rdata")
            .unwrap();
        let (rva, size) = (section.rva, section.raw_size);
        let table = file.read_rva(rva.into(), size as usize)?;
        let addresses = table
            .as_chunks::<8>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, bytes)| **bytes == (base + message).to_le_bytes())
            .map(|(offset, _)| rva as usize + offset * 8)
            .collect::<Vec<_>>();
        assert_eq!(addresses, [image.save_slot as usize]);
    }
    Ok(())
}

#[test]
fn requires_the_corresponding_client_and_server_in_the_same_sample() {
    for image in [DX11, VULKAN] {
        let mut f = Fixture::new(image);
        assert!(f.provider.current().unwrap().running());
        f.pointer(STATE, image.client_running + 8);
        assert!(f.provider.current().is_none());
        f.pointer(STATE, image.client_running);
        f.pointer(SERVER_STATE, image.server_running + 8);
        assert!(f.provider.current().is_none());
        f.pointer(SERVER_STATE, image.server_running);
        for (field, value) in [
            (MACHINE + 8, PAUSED),
            (STATE + 16, 22),
            (WORLD + 0x38, 932),
            (WORLD + 0x3c, 4097),
            (WORLD + 0x191, 0),
            (SERVER_MACHINE + 16, 11),
            (SERVER_WORLD + 0x191, 0),
        ] {
            let prev = word(&f.data.0, field);
            f.word(field, value);
            assert!(f.provider.current().is_none(), "field {field:x}");
            f.word(field, prev);
        }
        assert!(f.provider.current().is_some());
        f.pointer(STATE + 8, MACHINE + 8);
        assert!(f.provider.current().is_none());
        f.pointer(STATE + 8, MACHINE);
        f.data.0[8..16].fill(0);
        assert!(f.provider.current().is_none());
    }
}

#[test]
fn second_copy_must_confirm_identity_even_when_every_phase_matches() {
    let f = Fixture::local();
    let base = f.provider.base;
    let second = Cell::new(false);
    let result = f.provider.confirmed(|address, bytes| {
        if !local(address, bytes) {
            return false;
        }
        if address == base + WORLD + 0x30 && second.replace(true) {
            bytes[..8].copy_from_slice(&(base + 0xf68).to_le_bytes());
        }
        true
    });
    assert!(second.get() && result.is_none());
    assert!(
        f.provider
            .confirmed(|address, bytes| address != base + SERVER_STATE && local(address, bytes))
            .is_none()
    );
}

#[test]
fn a_new_running_state_can_reuse_both_world_addresses() {
    let mut f = Fixture::local();
    let first = f.provider.current().unwrap();
    f.server(false);
    assert!(!f.provider.current().unwrap().continues(first, Resume::None));
    assert!(
        !f.provider
            .current()
            .unwrap()
            .continues(first, Resume::Pause)
    );
    f.pointer(SERVER_MACHINE + 8, SERVER_STATE);
    f.data.0.copy_within(STATE..STATE + 20, STATE + 32);
    f.pointer(MACHINE, STATE + 32);
    let next = f.provider.current().unwrap();
    assert!(!next.continues(first, Resume::None));
    assert!(next.continues(first, Resume::Pause));
}

#[test]
fn saving_preserves_matching_worlds_even_when_the_server_resumes_later() {
    for image in [DX11, VULKAN] {
        let mut f = Fixture::new(image);
        let first = f.provider.current().unwrap();
        let early = f.phase(SAVE).unwrap();
        assert!(!early.running() && early.continues(first, Resume::None));
        f.server(true);
        let saving = f.provider.current().unwrap();
        assert!(!saving.running() && saving.continues(first, Resume::None));
        f.pointer(STATE + 32, image.client_running);
        assert!(f.provider.current().is_none());
        f.pointer(STATE + 32, image.client_save);
        f.pointer(SERVER_STATE + 32, image.server_running);
        assert!(f.provider.current().is_none());
        f.pointer(SERVER_STATE + 32, image.server_save);
        f.pointer(SERVER_STATE + 40, SERVER_MACHINE + 8);
        assert!(f.provider.current().is_none());
        f.pointer(SERVER_STATE + 40, SERVER_MACHINE);
        let late = f.phase(RUNNING).unwrap();
        assert!(!late.running());
        assert!(!late.continues(first, Resume::None));
        assert!(late.continues(saving, Resume::Save));
        assert!(late.continues(first, Resume::Save));
        f.server(false);
        // Both states have been replaced since the last SDL poll.
        f.data.0.copy_within(STATE..STATE + 20, STATE + 64);
        f.pointer(MACHINE, STATE + 64);
        let finished = f.provider.current().unwrap();
        assert!(finished.running() && finished.continues(first, Resume::Save));
        assert!(finished.continues(saving, Resume::Save));
        assert!(finished.continues(late, Resume::Pause));
        f.pointer(WORLD + 0x210, 0xf28);
        assert!(!f.provider.current().unwrap().continues(first, Resume::Save));
    }
}
