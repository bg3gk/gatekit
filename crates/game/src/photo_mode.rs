//! Read-only PhotoMode observations for the stock Windows Vulkan image.
//! The caller owns a verified client callback and all ECS addresses expire on return.
//! No addresses or entity handles are exported. None of this grants UI dispatch authority.
use serde_json::{Value, json};
use std::{collections::hash_map::RandomState, hash::BuildHasher};

pub const VULKAN_SHA256: &str = "0df32923e017924500ffb0cf7434075fb0dbc9bec8d17c24e08147674e5990d8";
pub const RESOURCE_MANAGER: usize = 0x62d20b0;
pub const PHOTO_DC: usize = 0x55dd7a0;
pub const PHOTO_NOTIFY: usize = 0x55dd768;
pub const SETTINGS: usize = 0x55b3808;
pub const CHARACTER: usize = 0x5597e50;
pub const HANDLE: usize = 0x56d0e68;
const UI_OFFSET: usize = 0x130;
const DC_LIST: usize = 0x1cc0 + 0x30;
const VM_PROVIDER: usize = 0x878;
const MAX: usize = 0x0000_7fff_ffff_ffff;
const HERO: &str = "eoc::ClientControlComponent";
const SESSION: &str = "eoc::photo_mode::SessionComponent";
// ActorSettings stores the client dummy, not the separate photo-session entity.
const CLIENT_DUMMY: &str = "ecl::dummy::DummyComponent";
const DUMMY: &str = "eoc::photo_mode::DummyComponent";
pub const UI_VTABLE: usize = 0x5574be0;
pub const UI_UPDATE: usize = 0x120f220;
pub const UI_UPDATE_LOCK: usize = 0x3010;
const PLAYERS: &str = "gui::registration::VMLocalPlayerDataSingletonComponent";
const ACTORS: &str = "gui::registration::VMCharacterDataSingletonComponent";
type Check<T> = Result<T, String>;

/// A tick-local read interface. unique() must reject ambiguous rows and expired handles.
/// component() must validate the generation of the full handle, not just the row index.
pub trait ClientView {
    fn read(&self, at: usize, buffer: &mut [u8]) -> Check<()>;
    fn world(&self) -> usize;
    /// Optionally collect these component types in a single scan. Called again on recheck.
    fn prepare(&self, _types: &[&'static str]) -> Check<()> {
        Ok(())
    }
    fn unique(&self, ty: &str) -> Check<(u64, usize, usize)>;
    fn component(&self, entity: u64, ty: &str) -> Check<(usize, usize)>;
    fn check(&self) -> Check<()>;
}

fn require(ok: bool, why: &str) -> Check<()> {
    if ok { Ok(()) } else { Err(why.into()) }
}
fn location(p: usize) -> Check<usize> {
    require(
        (0x10000..=MAX - 0x10000).contains(&p) && p.is_multiple_of(8),
        "invalid object",
    )?;
    Ok(p)
}

// Restrict the optional queue witness to UI byte reads. It cannot ask for ECS rows.
type Read<'a> = dyn Fn(usize, &mut [u8]) -> Check<()> + 'a;
trait Bytes {
    fn copy(&self, at: usize, buf: &mut [u8]) -> Check<()>;
}
impl Bytes for dyn ClientView + '_ {
    fn copy(&self, at: usize, buf: &mut [u8]) -> Check<()> {
        self.read(at, buf)
    }
}
impl Bytes for Read<'_> {
    fn copy(&self, at: usize, buf: &mut [u8]) -> Check<()> {
        self(at, buf)
    }
}

struct Scene<'a, T: ?Sized = dyn ClientView + 'a> {
    source: &'a T,
    base: usize,
}
impl<T: Bytes + ?Sized> Scene<'_, T> {
    fn bytes<const N: usize>(&self, p: usize) -> Check<[u8; N]> {
        let mut buf = [0; N];
        self.source.copy(p, &mut buf)?;
        Ok(buf)
    }
    fn value(&self, p: usize) -> Check<usize> {
        Ok(usize::from_le_bytes(self.bytes(p)?))
    }
    fn ptr(&self, p: usize) -> Check<usize> {
        location(self.value(p)?)
    }
    fn flag(&self, p: usize) -> Check<bool> {
        let [b] = self.bytes(p)?;
        require(b <= 1, "invalid boolean")?;
        Ok(b == 1)
    }
    fn u16(&self, p: usize) -> Check<u16> {
        Ok(u16::from_le_bytes(self.bytes(p)?))
    }
    fn words(&self, data: usize, n: usize, limit: usize) -> Check<Vec<u64>> {
        require(n <= limit, "collection too large")?;
        let mut buf = vec![0; n * 8];
        if n > 0 {
            self.source.copy(location(data)?, &mut buf)?;
        }
        Ok(buf
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(u64::from_le_bytes)
            .collect())
    }
    // Noesis BaseCollection::Count and GetItem use +0x10 and +8 of
    // the backing interface at collection +0x10 in this build.
    fn collection(&self, p: usize, limit: usize) -> Check<Vec<u64>> {
        let before = self.bytes::<12>(p + 0x18)?;
        let data = usize::from_le_bytes(before[..8].try_into().unwrap());
        let n = u32::from_le_bytes(before[8..].try_into().unwrap()) as usize;
        let rows = self.words(data, n, limit)?;
        require(self.bytes::<12>(p + 0x18)? == before, "collection changed")?;
        Ok(rows)
    }
    fn page(&self) -> Check<(usize, Option<usize>)> {
        let rm = self.ptr(self.base + RESOURCE_MANAGER)?;
        let ui = self.ptr(rm + UI_OFFSET)?;
        let list = self.ptr(ui + DC_LIST)?;
        let mut page = None;
        for ptr in self.collection(list, 256)? {
            if ptr == 0 {
                continue;
            }
            let p = location(ptr as usize)?;
            if self.value(p)? != self.base + PHOTO_DC {
                continue;
            }
            require(
                self.value(p + 0x10)? == self.base + PHOTO_NOTIFY
                    && self.value(p + 0x788)? == p
                    && self.value(p + 0x810)? == p
                    && self.value(p + 0x198)? == p,
                "DC self links",
            )?;
            if !self.flag(p + 0x1a0)? {
                continue;
            }
            require(page.replace(p).is_none(), "ambiguous DCPhotoMode")?;
        }
        require(
            self.ptr(self.base + RESOURCE_MANAGER)? == rm
                && self.ptr(rm + UI_OFFSET)? == ui
                && self.ptr(ui + DC_LIST)? == list,
            "UI changed",
        )?;
        Ok((ui, page))
    }
    fn lock_tid(&self, ui: usize) -> Check<Option<u32>> {
        let lock = ui + UI_UPDATE_LOCK;
        let a = self.bytes::<16>(lock + 8)?;
        require(a == self.bytes::<16>(lock + 8)?, "changing lock")?;
        let recursion = i32::from_le_bytes(a[4..8].try_into().unwrap());
        let owner = u64::from_le_bytes(a[8..].try_into().unwrap());
        if recursion == 0 && owner == 0 {
            return Ok(None);
        }
        require(
            recursion > 0 && (1..=u32::MAX as u64).contains(&owner),
            "indeterminate lock",
        )?;
        Ok(Some(owner as u32))
    }
}

impl Scene<'_> {
    // The key/value arrays are the same 64-byte ECS hash-map shape as
    // the client's other registries. Index only a unique, current key.
    fn registry(&self, name: &str, key: Option<u64>) -> Check<(u64, usize)> {
        let (_, p, size) = self.source.unique(name)?;
        require(size == 64, "VM registry size")?;
        let p = location(p)?;
        let header = self.bytes::<28>(p + 32)?;
        let u32at = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap()) as usize;
        let n = u32at(12);
        require(
            n > 0 && n <= u32at(8) && n <= u32at(24),
            "VM registry bounds",
        )?;
        let keys = self.words(
            usize::from_le_bytes(header[..8].try_into().unwrap()),
            n,
            if key.is_some() { 8192 } else { 1 },
        )?;
        let mut it = keys
            .iter()
            .enumerate()
            .filter(|(_, h)| key.is_none_or(|x| x == **h));
        let (i, &h) = it.next().ok_or("VM key absent")?;
        require(it.next().is_none(), "duplicate VM key")?;
        let v = location(usize::from_le_bytes(header[16..24].try_into().unwrap()))?;
        let object = self.ptr(v + 8 * i)?;
        require(self.bytes::<28>(p + 32)? == header, "VM registry changed")?;
        Ok((h, object))
    }
    // The Windows critical section is shared. This optional read is a witness of
    // lock ownership only. It cannot license a callback or identify the UI phase.
    fn update_lock(&self, ui: usize) -> Check<Value> {
        require(
            self.value(ui)? == self.base + UI_VTABLE
                && self.value(self.base + UI_VTABLE + 0x68)? == self.base + UI_UPDATE,
            "unverified GameUI table",
        )?;
        Ok(match self.lock_tid(ui)? {
            None => json!("idle"),
            Some(owner) => json!({"holder_tid":owner}),
        })
    }
    fn context(&self, ui: usize, dc: usize, out: &mut Value) -> Check<[u64; 10]> {
        let selector = self.u16(dc + 0x1c8)?;
        let provider = self.ptr(dc + 0x240)?;
        out["player"] = json!(selector);
        out["embedded_provider"] = json!(provider == ui + VM_PROVIDER);
        let settings = self.ptr(dc + 0x818)?;
        require(
            self.value(settings)? == self.base + SETTINGS
                && self.value(settings + 0x40)? == settings
                && self.value(settings + 0x60)? == settings,
            "actor settings type",
        )?;
        out["visible"] = json!(self.flag(settings + 0x170)?);
        out["preview"] = json!(self.flag(dc + 0x790)?);
        let selected = self.ptr(settings + 0x48)?;
        require(
            self.value(selected)? == self.base + CHARACTER,
            "selected actor type",
        )?;
        let reference = self.ptr(settings + 0x68)?;
        require(
            self.value(reference)? == self.base + HANDLE,
            "dummy handle type",
        )?;
        let dummy = self.value(reference + 0x10)? as u64;
        self.source
            .prepare(&[HERO, SESSION, PLAYERS, ACTORS, DUMMY])?;
        let (controlled, _, _) = self.source.unique(HERO)?;
        let world = self.value(reference + 0x18)?;
        out["dummy_world"] = json!(world == self.source.world());
        out["actor_entity"] = json!(self.value(selected + 0xa8)? as u64 == controlled);
        out["handle_is_hero"] = json!(dummy == controlled);
        let (session, session_ptr, size) = self.source.unique(SESSION)?;
        out["session_size"] = json!(size);
        require(size == 1, "photo session size")?;
        out["session_state"] = json!(self.bytes::<1>(session_ptr)?[0]);
        let (local, player) = self.registry(PLAYERS, None)?;
        let player_id = self.u16(player + 0x128)?;
        out["local_id"] = json!(player_id);
        let player_selected = self.ptr(player + 0x6b8)?;
        let (_, hero) = self.registry(ACTORS, Some(controlled))?;
        out["selected_hero"] = json!(selected == hero);
        out["local_hero"] = json!(player_selected == hero);
        let data = self.ptr(player + 0x2d8)?;
        out["camera_enabled"] = json!(self.flag(data + 0x728)?);
        out["camera_toggle"] = json!(self.flag(data + 0x740)?);
        // Independently reproduce the two collection reads of CurrentPlayer.
        // Never invoke its dynamic cast, resolver, command or a virtual method.
        let (record, photo, size) = self.source.unique(DUMMY)?;
        out["photo_record_size"] = json!(size);
        require(size == 16, "photo record size")?;
        let owner = self.value(location(photo)?)? as u64;
        out["photo_owner"] = json!(owner == controlled);
        out["handle_is_photo_record"] = json!(dummy == record);
        let (row, size) = self.source.component(dummy, CLIENT_DUMMY)?;
        out["dummy_size"] = json!(size);
        require(size == 8, "client dummy size")?;
        let visual_owner = self.value(location(row)?)? as u64;
        out["dummy_owner"] = json!(visual_owner == controlled);
        out["owners_agree"] = json!(visual_owner == owner);
        require(
            dummy != controlled
                && record != controlled
                && owner == controlled
                && visual_owner == controlled,
            "client dummy or photo record belongs to another actor",
        )?;
        require(
            world == self.source.world() && world != 0,
            "foreign dummy world",
        )?;
        require(provider == ui + VM_PROVIDER, "provider identity")?;
        let global = self.ptr(provider + 8)?;
        let players = self.collection(self.ptr(global + 0xc8 + 0x18)?, 4)?;
        out["provider_player"] = json!(players.as_slice() == [player as u64]);
        require(
            players.as_slice() == [player as u64] && player_id == selector,
            "player selector or collection",
        )?;
        require(
            selected == hero && player_selected == hero && out["actor_entity"] == true,
            "selected actor mismatch",
        )?;
        Ok([
            dc as u64,
            settings as u64,
            selected as u64,
            controlled,
            dummy,
            record,
            local,
            player as u64,
            session,
            data as u64,
        ])
    }
}

#[path = "photo_queue.rs"]
pub mod queue;

#[derive(Default)]
pub struct Observer {
    // Salted UI binding only, never native addresses or ECS references.
    binding: Option<u64>,
    salt: RandomState,
    last: Option<u64>,
    generation: u64,
    tick: Option<u64>,
}
impl Observer {
    /// Partial diagnostics only. These never promote an unverified page to a match.
    /// In particular a sole ECS dummy is not evidence of its selection by the UI.
    pub fn corroborate(source: &dyn ClientView, sha: &str) -> Value {
        if sha != VULKAN_SHA256 || source.check().is_err() {
            return json!({"error":"client identity lost"});
        }
        let scene = Scene { source, base: 0 };
        let mut report = json!({});
        let Ok((hero, _, _)) = source.unique(HERO) else {
            return json!({"error":"ambiguous controlled entity"});
        };
        match source.unique(SESSION) {
            Ok((_, p, size)) => {
                report["session_size"] = json!(size);
                if size == 1
                    && let Ok([state]) = scene.bytes::<1>(p)
                {
                    report["session_state"] = json!(state);
                }
            }
            Err(e) => report["session_error"] = json!(e),
        }
        match source.unique(DUMMY) {
            Ok((h, p, size)) => {
                report["singleton_dummy_size"] = json!(size);
                if matches!(size, 12 | 16)
                    && h != hero
                    && location(p).is_ok()
                    && let Ok(owner) = scene.value(p)
                {
                    report["singleton_dummy_owner"] = json!(owner as u64 == hero);
                }
            }
            Err(e) => report["dummy_error"] = json!(e),
        }
        match (
            scene.registry(PLAYERS, None),
            scene.registry(ACTORS, Some(hero)),
        ) {
            (Ok((_, local)), Ok((_, actor))) => {
                report["local_id"] = json!(scene.u16(local + 0x128).ok());
                report["local_hero"] = json!(scene.ptr(local + 0x6b8).ok().map(|p| p == actor));
            }
            (p, a) => {
                report["players_error"] = json!(p.err());
                report["actors_error"] = json!(a.err());
            }
        }
        if source.check().is_err() || source.unique(HERO).ok().map(|x| x.0) != Some(hero) {
            return json!({"error":"client changed"});
        }
        report
    }
    pub fn invalidate(&mut self) {
        self.binding = None;
        self.last = None;
        self.tick = None
    }
    /// Call once per configured interval, on a single authenticated client thread.
    /// Generation counts observed lifetimes. Address reuse between samples remains possible.
    pub fn sample(
        &mut self,
        source: &dyn ClientView,
        base: usize,
        sha: &str,
        tick: u64,
        interval: u64,
    ) -> Value {
        let mut out = json!({"schema":"gatekit.photo-mode","status":"unknown"});
        let mut read = || -> Check<Option<u64>> {
            require(
                sha == VULKAN_SHA256 && interval > 0 && base <= MAX - 0x6840000,
                "unexpected image or cadence",
            )?;
            let scene = Scene {
                source,
                base: location(base)?,
            };
            source.check()?;
            let (ui, page) = scene.page()?;
            let Some(dc) = page else {
                require(scene.page()? == (ui, None), "changing context")?;
                source.check()?;
                return Ok(None);
            };
            out["initialized"] = json!(true);
            let before = scene.context(ui, dc, &mut out)?;
            require(scene.page()? == (ui, Some(dc)), "page changed")?;
            let mut after =
                json!({"schema":"gatekit.photo-mode","status":"unknown","initialized":true});
            require(
                scene.context(ui, dc, &mut after)? == before && after == out,
                "binding changed",
            )?;
            source.check()?;
            out["update_lock"] = scene
                .update_lock(ui)
                .unwrap_or_else(|e| json!({"unavailable":e}));
            self.binding = Some(self.salt.hash_one([
                base as u64,
                ui as u64,
                before[0],
                before[1],
                before[2],
                before[3],
                before[4],
                source.world() as u64,
            ]));
            Ok(Some(self.salt.hash_one(before)))
        };
        match read() {
            Ok(Some(token)) => {
                if self.last != Some(token)
                    || self.tick.and_then(|t| t.checked_add(interval)) != Some(tick)
                {
                    self.generation += 1;
                }
                out["status"] = json!("matched");
                out["generation"] = json!(self.generation);
                self.last = Some(token);
                self.tick = Some(tick);
            }
            Ok(None) => {
                self.invalidate();
                out["status"] = json!("no_initialized_page");
            }
            Err(e) => {
                self.invalidate();
                out["reason"] = json!(e);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    const BASE: usize = 0x100000;
    const RM: usize = 0x200000;
    const UI: usize = 0x300000;
    const DC: usize = 0x400000;
    const SET: usize = 0x500000;
    const VM: usize = 0x600000;
    const LOCAL: usize = 0x700000;
    const DATA: usize = 0x800000;
    const PAGE_LIST: usize = 0x900000;
    const DUMMY_ROW: usize = 0xa00000;
    #[derive(Default)]
    struct Fixture {
        bytes: BTreeMap<usize, u8>,
    }
    impl ClientView for Fixture {
        fn read(&self, addr: usize, out: &mut [u8]) -> Check<()> {
            for (i, b) in out.iter_mut().enumerate() {
                *b = *self.bytes.get(&(addr + i)).ok_or("no fixture field")?;
            }
            Ok(())
        }
        fn world(&self) -> usize {
            0x1000000
        }
        fn unique(&self, ty: &str) -> Check<(u64, usize, usize)> {
            Ok(match ty {
                HERO => (77, 0, 0),
                DUMMY => (56, DUMMY_ROW + 64, 16),
                SESSION => (11, 0xb00001, 1),
                PLAYERS => (12, 0xc00000, 64),
                ACTORS => (13, 0xd00000, 64),
                _ => return Err("unknown type".into()),
            })
        }
        fn component(&self, entity: u64, ty: &str) -> Check<(usize, usize)> {
            require(entity == 55 && ty == CLIENT_DUMMY, "unexpected ECS handle")?;
            Ok((DUMMY_ROW, 8))
        }
        fn check(&self) -> Check<()> {
            Ok(())
        }
    }
    impl Fixture {
        fn set(&mut self, p: usize, value: usize) {
            for (i, b) in value.to_le_bytes().into_iter().enumerate() {
                self.bytes.insert(p + i, b);
            }
        }
        fn new() -> Self {
            let mut f = Self::default();
            for (a, v) in [
                (BASE + RESOURCE_MANAGER, RM),
                (RM + UI_OFFSET, UI),
                (UI + DC_LIST, PAGE_LIST),
                (DC, BASE + PHOTO_DC),
                (DC + 0x10, BASE + PHOTO_NOTIFY),
                (DC + 0x198, DC),
                (DC + 0x788, DC),
                (DC + 0x810, DC),
                (DC + 0x1a0, 1),
                (DC + 0x1c8, 2),
                (DC + 0x240, UI + VM_PROVIDER),
                (DC + 0x818, SET),
                (DC + 0x790, 0),
                (SET, BASE + SETTINGS),
                (SET + 0x40, SET),
                (SET + 0x60, SET),
                (SET + 0x170, 1),
                (SET + 0x48, VM),
                (VM, BASE + CHARACTER),
                (SET + 0x68, 0xe00000),
                (0xe00000, BASE + HANDLE),
                (0xe00010, 55),
                (0xb00001, 1),
                (DUMMY_ROW, 77),
                (DUMMY_ROW + 64, 77),
                (0xe00018, 0x1000000),
                (VM + 0xa8, 77),
                (UI, BASE + UI_VTABLE),
                (BASE + UI_VTABLE + 0x68, BASE + UI_UPDATE),
                (UI + UI_UPDATE_LOCK + 8, 1 << 32),
                (UI + UI_UPDATE_LOCK + 16, 42),
                (LOCAL + 0x128, 2),
                (LOCAL + 0x6b8, VM),
                (LOCAL + 0x2d8, DATA),
                (DATA + 0x728, 1),
                (DATA + 0x740, 1),
                (UI + VM_PROVIDER + 8, 0xf00000),
                (0xf000e0, 0xf10000),
            ] {
                f.set(a, v);
            }
            for (a, v) in [(PAGE_LIST, DC), (0xf10000, LOCAL)] {
                f.set(a + 0x18, a + 0x1000);
                f.set(a + 0x20, 1);
                f.set(a + 0x1000, v);
            }
            for (a, k, v) in [(0xc00000, 3, LOCAL), (0xd00000, 77, VM)] {
                for (addr, value) in [
                    (a + 32, a + 0x1000),
                    (a + 40, 1 + (1 << 32)),
                    (a + 48, a + 0x2000),
                    (a + 56, 1),
                    (a + 0x1000, k),
                    (a + 0x2000, v),
                ] {
                    f.set(addr, value);
                }
            }
            f
        }
    }
    fn sample(f: &Fixture, o: &mut Observer, t: u64) -> Value {
        o.sample(f, BASE, VULKAN_SHA256, t, 9)
    }
    #[test]
    fn transitions_and_lifetimes() {
        let (mut f, mut o) = (Fixture::new(), Observer::default());
        let details = Observer::corroborate(&f, VULKAN_SHA256);
        assert_eq!(details["local_hero"], true);
        assert_eq!(details["session_state"], 1);
        assert_eq!(details["singleton_dummy_owner"], true);
        assert!(details["generation"].is_null());
        let r = sample(&f, &mut o, 9);
        assert_eq!(r["status"], "matched", "{r}");
        assert_eq!(r["dummy_size"], 8);
        assert_eq!(r["photo_record_size"], 16);
        assert_eq!(r["update_lock"]["holder_tid"], 42);
        assert_eq!(r["handle_is_photo_record"], false);
        f.set(UI + UI_UPDATE_LOCK + 8, 0);
        f.set(UI + UI_UPDATE_LOCK + 16, 0);
        f.set(SET + 0x170, 0);
        f.set(DC + 0x790, 1);
        f.set(DATA + 0x740, 0);
        let r = sample(&f, &mut o, 18);
        assert_eq!(r["generation"], 1);
        assert_eq!(r["visible"], false);
        assert_eq!(r["update_lock"], "idle");
        assert_eq!(r["preview"], true);
        f.set(DC + 0x1a0, 0);
        assert_eq!(sample(&f, &mut o, 27)["status"], "no_initialized_page");
        f.set(DC + 0x1a0, 1);
        assert_eq!(sample(&f, &mut o, 36)["generation"], 2);
        assert_eq!(sample(&f, &mut o, 54)["generation"], 3);
    }
    #[test]
    fn denies_wrong_identity_or_missing_field() {
        for (p, v) in [
            (DUMMY_ROW, 78),
            (DUMMY_ROW + 64, 78),
            (VM + 0xa8, 23),
            (0xe00018, 0x2000000),
            (DC + 0x1c8, 9),
            (LOCAL + 0x6b8, 0xe00000),
            (DC + 0x788, 0),
            (0xc00000 + 40, 2 + (2 << 32)),
            (PAGE_LIST + 0x20, 713),
            (0xe00010, 56),
            (DATA + 0x740, 3),
            (DC + 0x240, UI),
        ] {
            let (mut f, mut o) = (Fixture::new(), Observer::default());
            f.set(p, v);
            let v = sample(&f, &mut o, 9);
            assert_eq!(v["status"], "unknown", "unexpected match {p:x}");
            assert!(v["generation"].is_null());
        }
        assert_eq!(
            Observer::default().sample(&Fixture::new(), BASE, "wrong", 9, 9)["status"],
            "unknown"
        );
    }

    const CMD: usize = 0x2900000;
    const SLOT: usize = 0x2a00000;
    const JOB: usize = 0x2b00000;
    fn queue_fixture() -> (Fixture, Observer) {
        let (mut f, mut o) = (Fixture::new(), Observer::default());
        for p in (DC + 0xc0..=DC + 0x100).step_by(8) {
            f.set(p, 0);
        }
        for (p, v) in [
            (DC + 0xe80, CMD),
            (CMD, BASE + queue::COMMAND),
            (CMD + 0x10, BASE + queue::INTERFACE),
            (CMD + 0x38, DC + 0x40),
            (CMD + 0x60, BASE + queue::DELEGATE),
            (CMD + 0x68, DC),
            (CMD + 0x70, BASE + queue::UPDATE),
            (CMD + 0x78, 0),
            (DC + queue::SESSION_MODE, 0),
            (VM + queue::CHARACTER_MODE, 1),
            (SET + 0x160, BASE + queue::PROPERTY),
            (SET + 0x168, SET),
            (CMD + 0x80, BASE + 0x55dac30),
            (DC + 0x40, 0x101),
            (BASE + queue::PROPERTY_QUEUE, 0x3600000),
            (0x3600000 + 0x98, 0),
            (0x3600000 + 0x48, 0x3700000),
            (0x3700000, SET + 0x160),
            (0x3700000 + 8, SET),
            (0x3700000 + 0x10, 0x3800000),
            (0x3800000, BASE + queue::BOXED_BOOL),
            (0x3800000 + 0x10, 0),
            (DC + 0x80, 4),
            (DC + 0x88, SLOT),
            (DC + 0xc0, 8),
            (DC + 0x100, 8),
            (SLOT, 5),
            (SLOT + 8, SLOT + 16),
            (SLOT + 16, BASE + queue::JOB[0]),
            (SLOT + 24, BASE + queue::JOB[1]),
            (SLOT + 32, BASE + queue::JOB[2]),
            (SLOT + 40, JOB),
            (JOB + 0x48, CMD),
            (BASE + queue::CLIENT, 0x3100000),
            (0x3100000 + 0x1a8, 0x1000000),
            (0x1000000 + 0x30, 0x3200000),
            (0x1000000 + 0x38, (1 << 32) + 1),
            (BASE + queue::SYSTEM_INDEX, 0),
            (0x3200000, 0x3300000),
            (0x3300000, BASE + queue::SYSTEM_VTABLE),
            (0x3300000 + 8, 0x1000000),
            (0x3300000 + 0x38, 0x3400000),
            (0x3300000 + 0x40, (1 << 32) + 1),
            (0x3300000 + 0x48, 0x3500000),
            (0x3300000 + 0x50, 1),
            (0x3400000, 55),
            (0x3500000, 0),
        ] {
            f.set(p, v);
        }
        assert_eq!(sample(&f, &mut o, 9)["status"], "matched");
        (f, o)
    }

    #[test]
    fn queue_requires_fresh_matching_owner_and_empty_ring() {
        let (mut f, o) = queue_fixture();
        let arm = |f: &Fixture, t| {
            o.watch_visibility(&|a, b| f.read(a, b), BASE, t, 9, queue::Visibility::Hide)
        };
        assert!(arm(&f, 9).is_ok());
        assert!(arm(&f, 18).is_err());
        for (p, v) in [
            (CMD + 0x38, DC),
            (SET + 0x168, LOCAL),
            (CMD + 0x68, LOCAL),
            (CMD + 0x70, BASE),
            (VM + 0xa8, 78),
            (DC + 0x80, 0),
            (DC + 0xc0, 9),
            (DC + 0x790, 1),
        ] {
            let old = usize::from_le_bytes(std::array::from_fn(|i| f.bytes[&(p + i)]));
            f.set(p, v);
            assert!(arm(&f, 9).is_err(), "{p:x}");
            f.set(p, old);
        }
        let w = arm(&f, 9).unwrap();
        assert!(w.observe(&|_, _| panic!("expired"), || false)["error"].is_string());
    }

    #[test]
    fn queue_matches_only_exact_pending_job_and_stable_holder() {
        use std::cell::{Cell, RefCell};
        for scenario in [
            "matched",
            "other",
            "missed",
            "changed",
            "multiple",
            "lost",
            "stale",
            "foreign",
            "false_tick",
            "late_edge",
            "idle",
        ] {
            let (mut f, o) = queue_fixture();
            let w = o
                .watch_visibility(&|a, b| f.read(a, b), BASE, 12, 9, queue::Visibility::Hide)
                .unwrap();
            if scenario == "other" {
                f.set(JOB + 0x48, CMD + 0x80);
            }
            f.set(DC + 0xc0, if scenario == "multiple" { 10 } else { 9 });
            let f = RefCell::new(f);
            let count = Cell::new(0);
            if scenario == "idle" {
                f.borrow_mut().set(UI + UI_UPDATE_LOCK + 8, 0);
                f.borrow_mut().set(UI + UI_UPDATE_LOCK + 16, 0);
            }
            let start = std::time::Instant::now();
            let report = w.observe_with_clock(
                &|a, b| {
                    let mut f = f.borrow_mut();
                    if a == UI + UI_UPDATE_LOCK + 8 {
                        count.set(count.get() + 1);
                        if (count.get() == 5 && scenario != "idle")
                            || scenario == "missed"
                            || (scenario == "idle" && count.get() == 7)
                        {
                            f.set(DC + 0x100, 9);
                            f.set(SLOT, 6);
                            f.set(SLOT + 8, 0);
                            f.set(SLOT + 40, 0);
                            f.set(SET + 0x170, 0);
                            f.set(0x3500000, 1);
                            if scenario == "stale" {
                                f.set(0x3300000 + 8, 0x900000);
                            }
                            if scenario == "foreign" {
                                f.set(0x3400000, 78);
                            }
                            if scenario == "changed" {
                                f.set(UI + UI_UPDATE_LOCK + 16, 125);
                            }
                            if scenario == "lost" {
                                f.set(VM + 0xa8, 78);
                            }
                        }
                    }
                    f.read(a, b)
                },
                || true,
                || {
                    Some(if scenario == "false_tick" && count.get() >= 5 {
                        15
                    } else {
                        14
                    })
                },
                || {
                    let elapsed = if count.get() < 5 {
                        0
                    } else if scenario == "late_edge" {
                        501
                    } else {
                        500
                    };
                    start + std::time::Duration::from_micros(elapsed)
                },
            );
            assert_eq!(report["dispatch"], false);
            match scenario {
                "matched" => {
                    assert!(report["error"].is_null(), "{report}");
                    assert_eq!(report["edge_tid"], 42);
                    assert_eq!(report["edge_us"], 500);
                    assert_eq!(report["endpoint"]["binding_ready"], true);
                    assert_eq!(report["setter_value"], false);
                    assert!(report["setter_us"].is_u64());
                    assert_eq!(report["edge_client_tick"], 14);
                    assert_eq!(report["invisibility_before"], false);
                    assert_eq!(report["invisibility_after"], true);
                    assert_eq!(report["request_tid"], 42);
                    assert_eq!(report["request_client_tick"], 14);
                }
                "false_tick" => assert!(report["edge_client_tick"].is_null()),
                "stale" => assert!(report["invisibility_after"]["unavailable"].is_string()),
                "foreign" => assert_eq!(report["invisibility_after"], "absent"),
                "missed" | "changed" | "idle" | "late_edge" => {
                    assert!(report["error"].is_null(), "{report}");
                    assert!(report["edge_tid"].is_null());
                }
                _ => assert!(report["error"].is_string(), "{report}"),
            }
        }
    }
}
