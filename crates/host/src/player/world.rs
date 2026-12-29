//! Local gameplay observations on the SDL event thread. A managed client
//! event signals when to qualify the running game on both sides.
//! A client transition can precede a failed Enter, so a transition alone
//! cannot authorize a world, a campaign identity or a save transaction.
mod identity;
pub(super) use identity::Selection;
mod listener;
pub(super) use listener::Dispatch;
pub(super) mod protocol;
use super::{bindings, storage::Session};
use std::io;
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, LibraryLoader::GetModuleHandleW,
    Threading::GetCurrentProcess,
};

#[derive(Clone, Copy)]
struct Layout {
    party: super::inapi::Layout,
    client: usize,
    client_running: usize,
    client_save: usize,
    server: usize,
    server_running: usize,
    server_save: usize,
    listener_slot: u32,
    listener: usize,
    save_slot: u32,
    save_method: usize,
    message_table: usize,
    manager: usize,
    authority: usize,
    authority_table: usize,
    strings: usize,
}

// Steam 27290467. Keep the RVAs paired with the digest even when the
// approved renderer list changes. See the qualification in STORAGE.md.
const DX11: Layout = Layout {
    party: super::inapi::DX11,
    client: 0x5fdb270,
    client_running: 0x591a050,
    client_save: 0x591a240,
    server: 0x5ff13f0,
    server_running: 0x57e7878,
    server_save: 0x57e3820,
    listener_slot: 0x56141f8,
    listener: 0x1980c40,
    save_slot: 0x56a8408,
    save_method: 0x1ff6860,
    message_table: 0x5552d20,
    manager: 0x6008878,
    authority: 0x5cd2b0,
    authority_table: 0x54a4718,
    strings: 0x604c320,
};
const VULKAN: Layout = Layout {
    party: super::inapi::VULKAN,
    client: 0x6264c10,
    client_running: 0x5b9adc0,
    client_save: 0x5b9afb0,
    server: 0x627ad40,
    server_running: 0x57fc468,
    server_save: 0x57f8410,
    listener_slot: 0x5628ee0,
    listener: 0x1982070,
    save_slot: 0x56bd068,
    save_method: 0x1ff7aa0,
    message_table: 0x5567930,
    manager: 0x6292120,
    authority: 0x5ce220,
    authority_table: 0x54b9358,
    strings: 0x62d5ad0,
};

pub(super) fn party(image: [u8; 32]) -> Option<super::inapi::Layout> {
    layout(&image.iter().map(|b| format!("{b:02x}")).collect::<String>()).map(|l| l.party)
}

fn layout(digest: &str) -> Option<Layout> {
    match digest {
        "96c77045bd06acf4821a0e3c7a44938b51adba19b41d696289693878177c2791" => Some(DX11),
        "0df32923e017924500ffb0cf7434075fb0dbc9bec8d17c24e08147674e5990d8" => Some(VULKAN),
        _ => None,
    }
}

pub(super) struct Provider {
    base: usize,
    image: Layout,
}

// Compare opaque identities only. Never reuse a pointer from an earlier
// sample to read an object on the next poll.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Roots {
    client: usize,
    network: usize,
    links: usize,
    client_machine: usize,
    client_world: usize,
    systems: usize,
    storage: usize,
    server: usize,
    server_machine: usize,
    server_world: usize,
}

const PAUSED: u32 = 16;
const RUNNING: u32 = 18;
const SAVE: u32 = 21;
const SERVER_RUNNING: u32 = 13;
const SERVER_SAVE: u32 = 14;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Resume {
    #[default]
    None,
    Pause,
    Save,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Sample {
    roots: Roots,
    pub(super) session_key: u32,
    pub(super) campaign_key: u32,
    client_phase: u32,
    client_state: usize,
    client_table: usize,
    server_state: usize,
    server_phase: u32,
}

impl Sample {
    pub(super) fn running(self) -> bool {
        self.client_phase == RUNNING && self.server_phase == SERVER_RUNNING
    }

    pub(super) fn continues(self, previous: Self, resumed: Resume) -> bool {
        // A save replaces both state objects on independent worker threads.
        // A pause only qualifies a change to the client state. The sticky
        // load interruption takes precedence over either kind of resume.
        let save =
            self.client_phase == SAVE || previous.client_phase == SAVE || resumed == Resume::Save;
        self.roots == previous.roots
            && self.session_key == previous.session_key
            && self.campaign_key == previous.campaign_key
            && (self.server_phase != SERVER_SAVE || save)
            && (self.server_state == previous.server_state
                || save
                || previous.server_phase == SERVER_SAVE)
            && (self.client_state == previous.client_state
                || resumed != Resume::None
                || self.client_phase != RUNNING
                || previous.client_phase != RUNNING)
    }
}

fn pointer(bytes: &[u8], offset: usize) -> Option<usize> {
    let address = usize::from_le_bytes(bytes[offset..][..8].try_into().ok()?);
    (address >= 0x10000 && address.is_multiple_of(8)).then_some(address)
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..][..4].try_into().unwrap())
}

// The server can replace an object independently. ReadProcessMemory copies
// into owned bytes without creating Rust references to concurrent game data.
pub(super) fn local(address: usize, output: &mut [u8]) -> bool {
    let mut count = 0;
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as _,
            output.as_mut_ptr().cast(),
            output.len(),
            &mut count,
        ) != 0
            && count == output.len()
    }
}

fn copy<const N: usize>(
    read: &impl Fn(usize, &mut [u8]) -> bool,
    base: usize,
    offset: usize,
) -> Option<[u8; N]> {
    let start = base.checked_add(offset)?;
    start.checked_add(N)?;
    let mut bytes = [0; N];
    read(start, &mut bytes).then_some(bytes)
}

impl Provider {
    pub(super) fn register(hub: &bindings::Hub) -> io::Result<Option<Self>> {
        let digest: String = hub.image.iter().map(|b| format!("{b:02x}")).collect();
        let Some(image) = layout(&digest) else {
            return Ok(None);
        };
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        if base == 0 {
            return Err(io::Error::other("Missing process image"));
        }
        listener::install(hub, base, image)?;
        Ok(Some(Self { base, image }))
    }

    fn sample(&self, read: &impl Fn(usize, &mut [u8]) -> bool) -> Option<Sample> {
        let image = self.image;
        let client = pointer(&copy::<8>(read, self.base, image.client)?, 0)?;
        let network = pointer(&copy::<8>(read, client, 0x88)?, 0)?;
        let table = pointer(&copy::<8>(read, network, 0)?, 0)?;
        if table != self.base + image.authority_table
            || pointer(&copy::<8>(read, table, 0x48)?, 0)? != self.base + image.authority
            || copy::<39>(read, self.base, image.authority)? != image.server_check()
        {
            return None;
        }
        let fields = copy::<0x120>(read, client, 0x90)?;
        let links = pointer(&fields, 8)?;
        let session_key = word(&fields, 0xd0 - 0x90);
        let campaign_key = word(&fields, 0xd4 - 0x90);
        let client_machine = pointer(&fields, 0)?;
        let client_world = pointer(&fields, 0x1a8 - 0x90)?;
        let machine = copy::<12>(read, client_machine, 0)?;
        let client_phase = word(&machine, 8);
        if !matches!(client_phase, RUNNING | PAUSED | SAVE) {
            return None;
        }
        let client_state = pointer(&machine, 0)?;
        let state = copy::<20>(read, client_state, 0)?;
        let client_table = pointer(&state, 0)?.checked_sub(self.base)?;
        if word(&state, 16) != client_phase
            || pointer(&state, 8)? != client_machine
            || (client_phase == RUNNING && client_table != image.client_running)
            || (client_phase == SAVE && client_table != image.client_save)
        {
            return None;
        }
        let world = copy::<0x1e8>(read, client_world, 0x30)?;
        let systems = pointer(&world, 0)?;
        let storage = pointer(&world, 0x210 - 0x30)?;
        let count = word(&world, 12);
        if world[0x191 - 0x30] != 1 || !(1..=4096).contains(&count) || count > word(&world, 8) {
            return None;
        }

        let server = pointer(&copy::<8>(read, self.base, image.server)?, 0)?;
        let fields = copy::<0x218>(read, server, 0xa0)?;
        let server_machine = pointer(&fields, 0)?;
        let server_world = pointer(&fields, 0x2b0 - 0xa0)?;
        let machine = copy::<12>(read, server_machine, 8)?;
        let server_state = pointer(&machine, 0)?;
        let server_phase = word(&machine, 8);
        // The game's server check rejects Unknown, Uninitialized and Exit.
        // Require a positive local gameplay phase and its own state object.
        // Connection and player counts cannot establish save ownership.
        let table = match server_phase {
            SERVER_RUNNING => image.server_running,
            SERVER_SAVE if matches!(client_phase, SAVE | RUNNING) => image.server_save,
            _ => return None,
        };
        let state = copy::<20>(read, server_state, 0)?;
        if pointer(&state, 0)?.checked_sub(self.base)? != table
            || pointer(&state, 8)? != server_machine
            || word(&state, 16) != server_phase
            || copy::<1>(read, server_world, 0x191)?[0] != 1
        {
            return None;
        }
        Some(Sample {
            session_key,
            campaign_key,
            roots: Roots {
                client,
                network,
                links,
                client_machine,
                client_world,
                systems,
                storage,
                server,
                server_machine,
                server_world,
            },
            client_phase,
            client_state,
            client_table,
            server_state,
            server_phase,
        })
    }

    fn confirmed(&self, read: impl Fn(usize, &mut [u8]) -> bool) -> Option<Sample> {
        let first = self.sample(&read)?;
        (self.sample(&read)? == first).then_some(first)
    }

    fn current(&self) -> Option<Sample> {
        self.confirmed(local)
    }

    pub(super) fn research_ready(&self, observed: Option<Sample>) -> bool {
        observed.is_some_and(|sample| self.qualified(sample, false)) && !protocol::pending()
    }

    pub(super) fn inspection(&self, sample: Sample) -> Option<Inspection> {
        self.research_ready(Some(sample)).then_some(Inspection {
            party: self.image.party,
            base: self.base as u64,
            client: self.image.client as u64,
            running: self.image.client_running as u64,
            sample,
        })
    }

    pub(super) fn take(&self) -> Option<Change> {
        let signal = listener::take()?;
        let sample = if matches!(signal.next, RUNNING | PAUSED | SAVE) {
            self.current()
                .filter(|s| s.client_phase == signal.next && !listener::pending())
        } else {
            None
        };
        Some(Change {
            sample,
            interrupted: signal.interrupted,
            resumed: signal.resumed,
        })
    }
}

impl Layout {
    /// The check used by Save Enter and by the successful local save index
    /// update. Verify its code including the renderer-specific server global.
    /// Never invoke a native game method to sample a concurrent worker.
    fn server_check(self) -> [u8; 39] {
        let mut bytes = [
            0x48, 0x8b, 0x05, 0, 0, 0, 0, 0x48, 0x8b, 0x88, 0xa0, 0, 0, 0, 0x8b, 0x51, 0x10, 0x83,
            0xfa, 0x04, 0x0f, 0x95, 0xc1, 0x83, 0xfa, 0x01, 0x0f, 0x95, 0xc0, 0x22, 0xc8, 0x33,
            0xc0, 0x85, 0xd2, 0x0f, 0x45, 0xc1, 0xc3,
        ];
        let displacement = (self.server as i32) - (self.authority as i32 + 7);
        bytes[3..7].copy_from_slice(&displacement.to_le_bytes());
        bytes
    }
}

/// Private in-process read witness. No pointers cross the inspector channel.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Inspection {
    pub party: super::inapi::Layout,
    pub base: u64,
    pub client: u64,
    pub running: u64,
    sample: Sample,
}

impl Inspection {
    pub fn directory(self) -> u64 {
        self.sample.roots.storage as u64
    }
    pub fn server(self) -> [u64; 4] {
        let r = self.sample.roots;
        [
            r.server,
            r.server_machine,
            self.sample.server_state,
            r.server_world,
        ]
        .map(|v| v as u64)
    }

    pub fn matches(self, anchor: [u64; 6]) -> bool {
        let roots = self.sample.roots;
        anchor[..5]
            == [
                roots.client,
                roots.client_machine,
                self.sample.client_state,
                roots.client_world,
                roots.storage,
            ]
            .map(|v| v as u64)
    }
}

pub(super) struct Change {
    pub(super) sample: Option<Sample>,
    pub(super) interrupted: bool,
    pub(super) resumed: Resume,
}

pub(super) fn refresh() {
    if let Some(session) = Session::current() {
        session.refresh_world(listener::pending() || protocol::pending());
    }
}

#[cfg(test)]
pub(super) mod tests;
