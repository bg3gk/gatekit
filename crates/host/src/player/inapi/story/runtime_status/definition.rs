//! Steam 27290467 StatusData publication. The caller owns the server Story
//! boundary and authorizes one offline definition for the session.
use super::*;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

const HIDDEN: u64 = 0x380000;
static CLAIMED: AtomicBool = AtomicBool::new(false);

// Never retain a borrowed engine pointer between Story callbacks.
#[derive(Clone)]
pub(super) struct Definition {
    pub(super) key: u32,
    name: String,
    object: u32,
    slot: u32,
    fingerprint: [u8; 32],
}

#[repr(C)]
struct View {
    text: *const u8,
    len: i32,
    pad: u32,
}
impl View {
    fn of(text: &CStr) -> Self {
        Self {
            text: text.as_ptr().cast(),
            len: text.to_bytes().len() as i32,
            pad: 0,
        }
    }
}

fn ptr_at(at: usize) -> Checked<usize, Error> {
    Local
        .pointer(at, 0)
        .filter(|p| *p <= 0x7fff_ffff_ffff)
        .ok_or(Error::Unavailable)
}
fn word(at: usize) -> Checked<u32, Error> {
    Local.word(at, 0).ok_or(Error::Unavailable)
}
fn bytes<const N: usize>(at: usize) -> Checked<[u8; N], Error> {
    Local.read(at).ok_or(Error::Unavailable)
}
fn buffer(at: usize, size: usize) -> Checked<Vec<u8>, Error> {
    let mut contents = vec![0; size];
    Local
        .copy(at, &mut contents)
        .then_some(contents)
        .ok_or(Error::Unavailable)
}
fn array(at: usize, extra: u32, limit: u32) -> Checked<(usize, u32), Error> {
    let data = ptr_at(at)?;
    let capacity = word(at + 8)?;
    let n = word(at + 12)?;
    if n == 0 || n > capacity || capacity > limit {
        return Err(Error::Unavailable);
    }
    if capacity - n < extra {
        return Err(Error::Capacity);
    }
    Ok((data, n))
}

// Both map specializations rehash below floor(1.5 * new_count) buckets
// and grow their value backing to the key capacity. Avoid relocating any
// existing storage as readers may still borrow the original arrays.
fn map(at: usize, count: u32, extra: u32) -> Checked<(), Error> {
    ptr_at(at)?;
    let (_, links) = array(at + 0x10, extra, 131072)?;
    let (_, keys) = array(at + 0x20, extra, 131072)?;
    ptr_at(at + 0x30)?;
    if links != count || keys != count || word(at + 0x38)? < word(at + 0x28)? {
        return Err(Error::Changed);
    }
    if word(at + 8)? < (keys + extra) * 3 / 2 {
        return Err(Error::Capacity);
    }
    Ok(())
}

fn absent(address: usize, n: u32, key: u32) -> Checked<(), Error> {
    if buffer(address, n as usize * 4)?
        .as_chunks::<4>()
        .0
        .contains(&key.to_le_bytes())
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

struct Registry<'a> {
    s: &'a Session,
    dx: bool,
    stats: usize,
    statuses: usize,
}

impl<'a> Registry<'a> {
    fn open(s: &'a Session) -> Checked<Self, Error> {
        let dx = match s.image.name {
            "bg3_dx11.exe" => true,
            "bg3.exe" => false,
            _ => return Err(Error::Unavailable),
        };
        let stats = ptr_at(s.base + if dx { 0x5fff858 } else { 0x6289178 })?;
        let statuses = ptr_at(s.base + if dx { 0x5fff878 } else { 0x6289198 })?;
        let reg = Self {
            s,
            dx,
            stats,
            statuses,
        };
        let table = ptr_at(stats + 0xc0)?;
        if table != reg.at(0x5530a60, 0x551bed8)
            || ptr_at(table + 16)? != reg.at(0xee3590, 0xee2520)
            || ptr_at(table + 32)? != reg.at(0xee1e90, 0xee0e20)
            || ptr_at(reg.object_table())? != reg.at(0x1029c40, 0x1028bd0)
        {
            return Err(Error::Unavailable);
        }
        Ok(reg)
    }
    fn at(&self, vk: usize, dx: usize) -> usize {
        self.s.base + if self.dx { dx } else { vk }
    }
    fn object_table(&self) -> usize {
        self.at(0x5545258, 0x5530690)
    }

    fn counts(&self, extra: u32) -> Checked<(u32, u32), Error> {
        let (r, p) = (self.stats, self.statuses);
        if !world(&Local, self.s.base, self.s.image.server)
            .is_some_and(|v| v.loaded(self.s.image.running_table))
            || ptr_at(self.at(0x6289178, 0x5fff858))? != r
            || ptr_at(self.at(0x6289198, 0x5fff878))? != p
            || bytes::<1>(p + 0x58)? != [1]
        {
            return Err(Error::Stale);
        }
        let (_, objects) = array(r + 0xc8, extra, 131072)?;
        let (_, statuses) = array(p + 0x48, extra, 131072)?;
        if word(r + 0x118)? != objects {
            return Err(Error::Changed);
        }
        map(r + 0xd8, objects, extra)?;
        map(p + 8, statuses, extra)?;
        Ok((objects, statuses))
    }

    fn vacant(&self, key: u32, counts: (u32, u32)) -> Checked<(), Error> {
        if self.counts(1)? != counts {
            return Err(Error::Changed);
        }
        absent(ptr_at(self.stats + 0xf8)?, counts.0, key)?;
        absent(ptr_at(self.statuses + 0x28)?, counts.1, key)?;
        absent(ptr_at(self.statuses + 0x48)?, counts.1, key)
    }

    fn string(&self, index: u32) -> Checked<Vec<u8>, Error> {
        let source = api::Local {
            reads: std::cell::Cell::new(8),
            bytes: std::cell::Cell::new(4096),
        };
        api::stats::text(&source, self.s.base as u64, self.dx, index)
            .map_err(|_| Error::Unavailable)
    }

    // Resolve the fields reached by both the object and its cached prototype.
    // Check the winning schema before trusting the ordinal or pool type.
    fn properties(&self, obj: usize, name: &str, hash: &mut Sha256) -> Checked<u8, Error> {
        let (types, count) = array(self.stats + 0x68, 0, 2048)?;
        let schema = word(obj + 0xe4)?;
        if schema >= count || ptr_at(obj)? != self.object_table() {
            return Err(Error::Stale);
        }
        let list = ptr_at(types + 8 * schema as usize)?;
        if self.string(word(list + 0x60)?)? != b"StatusData" {
            return Err(Error::Changed);
        }
        let (attrs, n) = array(list + 8, 0, 1024)?;
        let props = ptr_at(obj + 8)?;
        if n != 123 || usize::from_le_bytes(bytes(obj + 16)?) != props + 4 * n as usize {
            return Err(Error::Changed);
        }
        let fields = bytes::<492>(props)?;
        let field = |index: usize, label: &str| -> Checked<u32, Error> {
            let attr = ptr_at(attrs + 8 * index)?;
            if self.string(word(attr + 12)?)? != label.as_bytes() {
                return Err(Error::Changed);
            }
            Ok(u32::from_le_bytes(
                fields[index * 4..index * 4 + 4].try_into().unwrap(),
            ))
        };
        let (strings, len) = array(self.stats + 0x340, 0, 1000000)?;
        let pooled = |index: u32| {
            if index >= len {
                return Err(Error::Changed);
            }
            self.string(word(strings + index as usize * 4)?)
        };
        let (flags, flag_count) = array(self.stats + 0x350, 0, 1000000)?;
        let flag = field(107, "StatusPropertyFlags")?;
        if flag >= flag_count
            || u64::from_le_bytes(bytes(ptr_at(flags + flag as usize * 8)?)?) != HIDDEN
            || field(100, "StackType")? != 1
            || pooled(field(0, "StatusType")?)? != b"BOOST"
            || pooled(field(98, "StackId")?)? != name.as_bytes()
        {
            return Err(Error::Changed);
        }
        hash.update(fields);
        let expression = pooled(field(14, "Boosts")?)?;
        hash.update(&expression);
        intelligence(&expression).ok_or(Error::Changed)
    }

    fn snapshot(
        &self,
        name: &str,
        key: u32,
        object: u32,
        slot: u32,
    ) -> Checked<(u8, [u8; 32]), Error> {
        let counts = self.counts(0)?;
        if object >= counts.0 || slot >= counts.1 || self.string(key)? != name.as_bytes() {
            return Err(Error::Stale);
        }
        let (r, p) = (self.stats, self.statuses);
        let o = object as usize;
        let i = slot as usize;
        let obj = ptr_at(ptr_at(r + 0xc8)? + o * 8)?;
        let proto = ptr_at(ptr_at(p + 0x38)? + i * 8)?;
        if word(ptr_at(r + 0xf8)? + o * 4)? != key
            || word(ptr_at(r + 0x108)? + o * 4)? != object
            || word(ptr_at(p + 0x28)? + i * 4)? != key
            || word(ptr_at(p + 0x48)? + i * 4)? != key
            || word(obj + 32)? != key
            || word(proto)? != object
            || word(proto + 8)? != key
        {
            return Err(Error::Stale);
        }
        let (guids, n) = array(proto + 0xd8, 0, 64)?;
        let guid = bytes::<16>(guids)?;
        if n != 1
            || guid == [0; 16]
            || word(proto + 4)? != 5
            || word(proto + 0xc0)? != 1
            || u64::from_le_bytes(bytes(proto + 16)?) != HIDDEN
        {
            return Err(Error::Changed);
        }
        let mut hash = Sha256::new();
        for address in [r, p, obj, proto] {
            hash.update(address.to_le_bytes())
        }
        hash.update(guid);
        hash.update(bytes::<0xf0>(obj)?);
        hash.update(bytes::<0x128>(proto)?);
        let bonus = self.properties(obj, name, &mut hash)?;
        if self.counts(0)? != counts
            || ptr_at(ptr_at(r + 0xc8)? + o * 8)? != obj
            || ptr_at(ptr_at(p + 0x38)? + i * 8)? != proto
        {
            return Err(Error::Changed);
        }
        Ok((bonus, hash.finalize().into()))
    }
}

fn intelligence(text: &[u8]) -> Option<u8> {
    let [value @ b'1'..=b'4', b')'] = text.strip_prefix(b"Ability(Intelligence,")? else {
        return None;
    };
    Some(*value - b'0')
}

pub(super) fn read(session: &Session, definition: &Definition) -> Checked<u8, Error> {
    let reg = Registry::open(session)?;
    let (amount, hash) = reg.snapshot(
        &definition.name,
        definition.key,
        definition.object,
        definition.slot,
    )?;
    if hash != definition.fingerprint {
        return Err(Error::Changed);
    }
    Ok(amount)
}

fn valid(name: &str, amount: u8) -> bool {
    super::StatusRequest::new(1, name, amount, 0).is_ok()
}

pub(super) fn create(session: &Session, name: &str, amount: u8) -> Checked<Definition, Error> {
    if !valid(name, amount) {
        return Err(Error::Invalid);
    }
    let reg = Registry::open(session)?;
    let (r, p) = (reg.stats, reg.statuses);
    let counts = reg.counts(1)?;
    let (pool, strings) = array(r + 0x340, 3, 1000000)?;
    array(r + 0x350, 1, 1000000)?;
    let dx = reg.dx;
    let at = |v, d| reg.at(v, d);
    macro_rules! bind {
        ($v:expr,$d:expr,$expected:expr, $ty:ty) => {{
            let address = at($v, $d);
            let expected: u64 = $expected;
            if Local.read::<8>(address) != Some(expected.to_le_bytes()) {
                return Err(Error::Unavailable);
            }
            unsafe { std::mem::transmute::<usize, $ty>(address) }
        }};
    }
    let parse = bind!(
        0xedcb90,
        0xedbb20,
        0x57565520245c8948,
        unsafe extern "system" fn(usize, *mut [u64; 5], &View) -> u8
    );
    let dispose = bind!(
        0x1029c40,
        0x1028bd0,
        0x83485708245c8948,
        unsafe extern "system" fn(usize, u32) -> usize
    );
    let lookup = bind!(
        0xee1e90,
        0xee0e20,
        0x74894808245c8948,
        unsafe extern "system" fn(usize, usize) -> i32
    );
    let insert = bind!(
        0xee3590,
        0xee2520,
        0x5741544157565340,
        unsafe extern "system" fn(usize, usize) -> u32
    );
    let allocator = bind!(
        0x4120b10,
        0x40ea530,
        if dx {
            0xf5058b4828ec8348u64
        } else {
            0xc5058b4828ec8348u64
        },
        unsafe extern "system" fn() -> usize
    );
    let alloc = bind!(
        0x41a6a00,
        0x41704e0,
        0x8b4830ec83485740,
        unsafe extern "system" fn(usize, usize, i32, i32, u64) -> usize
    );
    let ctor = bind!(
        0x10547d0,
        0x1053760,
        0x74894818245c8948,
        unsafe extern "system" fn(usize) -> usize
    );
    let init = bind!(
        0x10548b0,
        0x1053840,
        0x57565518245c8948,
        unsafe extern "system" fn(usize, usize, u8)
    );
    let slot = bind!(
        0xef7cd0,
        0xef6c60,
        0x894840ec83485640,
        unsafe extern "system" fn(usize, usize) -> usize
    );
    let append = bind!(
        0x78c920,
        0x78b880,
        0x74894808245c8948,
        unsafe extern "system" fn(usize, usize) -> usize
    );
    let boosts = bind!(
        0x1013c40,
        0x1012bd0,
        0x57205b8949dc8b4c,
        unsafe extern "system" fn(&View, usize, *mut [u64; 16]) -> u8
    );
    let boost = format!("Ability(Intelligence,{amount})");
    let value = CString::new(boost.as_str()).map_err(|_| Error::Invalid)?;
    let lines = [
        format!("new entry \"{name}\""),
        "type \"StatusData\"".to_owned(),
        "data \"StatusType\" \"BOOST\"".into(),
        format!("data \"StackId\" \"{name}\""),
        "data \"StackType\" \"Ignore\"".into(),
        format!("data \"Boosts\" \"{boost}\""),
        "data \"StatusPropertyFlags\" \"DisableOverhead;DisableCombatlog;DisablePortraitIndicator\"".into(),
    ]
    .into_iter()
    .map(CString::new)
    .collect::<Checked<Vec<_>,_>>()
    .map_err(|_|Error::Invalid)?;
    if CLAIMED.swap(true, Ordering::AcqRel) {
        return Err(Error::Conflict);
    }
    // The line dispatcher takes the caller's small string, optional
    // inherited buffer and owned object. No inheritance is accepted.
    let mut state = [0u64; 5];
    state[2] = 15u64 << 32;
    let mut transferred = false;
    let mut touched = false;
    let result = (|| {
        let mut obj = 0;
        for (i, line) in lines.iter().enumerate() {
            // The first line creates only a private object. Later fields can
            // append to shared pools, even before publishing the object.
            touched = i != 0;
            let ok = unsafe { parse(r, &mut state, &View::of(line)) };
            if i == 0 {
                obj = state[4] as usize
            }
            if ok != 1
                || obj == 0
                || state[4] != obj as u64
                || ptr_at(obj)? != reg.object_table()
                || state[3] != 0
            {
                return Err(Error::OutcomeUnknown);
            }
            if i == 0 {
                let key = word(obj + 32)?;
                if reg.string(key)? != name.as_bytes() {
                    return Err(Error::Changed);
                }
                reg.vacant(key, counts)?;
                // StackId also names a group. Refuse a pre-existing reference
                // even when the other status has a different definition name.
                absent(pool, strings, key)?;
                if unsafe { lookup(r + 0xc0, obj + 32) } != -1 {
                    return Err(Error::Conflict);
                }
            }
        }
        let key = word(obj + 32)?;
        if reg.string(key)? != name.as_bytes()
            || reg.properties(obj, name, &mut Sha256::new())? != amount
        {
            return Err(Error::Changed);
        }
        let alloc_owner = unsafe { allocator() };
        if alloc_owner == 0 {
            return Err(Error::Unavailable);
        }
        let mem = unsafe { alloc(alloc_owner, 0x128, 2, 0, 16) };
        if mem == 0 || !mem.is_multiple_of(16) {
            return Err(Error::Unavailable);
        }
        let proto = unsafe { ctor(mem) };
        if proto != mem
            || word(proto)? != u32::MAX
            || word(proto + 8)? != u32::MAX
            || word(proto + 0xe4)? != 0
        {
            return Err(Error::Changed);
        }
        // StatusData's constructor leaves the type to the caller. This
        // prototype is private until its map slot is populated.
        unsafe { ((proto + 4) as *mut u32).write(5) };
        reg.vacant(key, counts)?;
        if unsafe { lookup(r + 0xc0, obj + 32) } != -1 {
            return Err(Error::Conflict);
        }
        // Insert consumes ownership and replaces any duplicate in the engine.
        transferred = true;
        let object = unsafe { insert(r + 0xc0, obj) };
        if object != counts.0
            || unsafe { lookup(r + 0xc0, obj + 32) } != object as i32
            || ptr_at(ptr_at(r + 0xc8)? + 8 * object as usize)? != obj
        {
            return Err(Error::Changed);
        }
        unsafe { init(proto, obj + 32, 0) };
        if word(proto)? != object
            || word(proto + 8)? != key
            || word(proto + 4)? != 5
            || word(proto + 0xc0)? != 1
            || u64::from_le_bytes(bytes(proto + 16)?) != HIDDEN
        {
            return Err(Error::Changed);
        }
        let mut temp = [0u64; 16];
        if unsafe { boosts(&View::of(&value), proto + 0xd8, &mut temp) } != 1 || temp[0] != 0 {
            return Err(Error::Unavailable);
        }
        let (guids, n) = array(proto + 0xd8, 0, 64)?;
        if n != 1 || bytes::<16>(guids)? == [0; 16] || reg.counts(0)? != (object + 1, counts.1) {
            return Err(Error::Changed);
        }
        map(p + 8, counts.1, 1)?;
        let (names, statuses) = array(p + 0x48, 1, 131072)?;
        if statuses != counts.1 {
            return Err(Error::Changed);
        }
        absent(ptr_at(p + 0x28)?, statuses, key)?;
        absent(names, statuses, key)?;
        let storage = ptr_at(p + 0x38)? + statuses as usize * 8;
        let name_slot = names + statuses as usize * 4;
        let dst = unsafe { slot(p + 8, obj + 32) };
        if dst != storage || bytes::<8>(dst)? != [0; 8] {
            return Err(Error::Changed);
        }
        unsafe { (dst as *mut usize).write(proto) };
        if unsafe { append(p + 0x48, obj + 32) } != name_slot
            || ptr_at(storage)? != proto
            || reg.counts(0)? != (object + 1, statuses + 1)
        {
            return Err(Error::Changed);
        }
        let (actual, fingerprint) = reg.snapshot(name, key, object, statuses)?;
        if actual != amount {
            return Err(Error::Changed);
        }
        Ok(Definition {
            key,
            name: name.to_owned(),
            object,
            slot: statuses,
            fingerprint,
        })
    })();
    // Only a private object can be deleted. A dispatch that might have
    // modified shared state permanently consumes this process's claim.
    let pending = state[4] as usize;
    if !transferred && pending != 0 && Local.pointer(pending, 0) == Some(reg.object_table()) {
        unsafe { dispose(pending, 1) };
    }
    match result {
        Err(_) if touched => Err(Error::OutcomeUnknown),
        Err(Error::OutcomeUnknown) => Err(Error::OutcomeUnknown),
        Err(e) => {
            CLAIMED.store(false, Ordering::Release);
            Err(e)
        }
        Ok(definition) => Ok(definition),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_status_identifier() {
        assert!(valid("GK_TEMP_1", 1));
        assert!(valid(&format!("GK_TEMP_{}", "A".repeat(55)), 4));
        for name in [
            "GK_TEMP_",
            "GK_TEMP_A\n",
            "GK_TEMP_a",
            "GK_TEMP_\"A",
            "BLESS",
            "GK_TEMP_A\0",
        ] {
            assert!(!valid(name, 2));
        }
        assert!(!valid(&format!("GK_TEMP_{}", "A".repeat(56)), 1));
        for amount in [0, 5, 255] {
            assert!(!valid("GK_TEMP_OK", amount))
        }
    }
    #[test]
    fn exact_intelligence_boost() {
        for value in 1..=4 {
            assert_eq!(
                intelligence(format!("Ability(Intelligence,{value})").as_bytes()),
                Some(value)
            )
        }
        for text in [
            "Ability(Intelligence,0)",
            "Ability(Intelligence,5)",
            "Ability(Intelligence,02)",
            "Ability(Intelligence,2);",
            "Ability(Strength,2)",
        ] {
            assert_eq!(intelligence(text.as_bytes()), None);
        }
    }
}
