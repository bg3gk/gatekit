//! Server-side Story source. Event arguments are owned by Osiris and expire
//! on return. Only copied identifiers and values leave this module.
pub(super) mod combat;
pub(super) mod cower;
pub(super) mod flag;
pub(super) mod image;
pub(super) mod memory;
pub(super) mod party;
pub(super) mod runtime_status;
pub(super) mod status_change;
pub(super) mod zone;
use self::{
    image::Session,
    memory::{Local, Memory, World, world},
};
use gatekit_sdk::inapi::{Error, OpenRequest};
use std::{
    ffi::{CStr, CString},
    ptr,
};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn thread() -> u32 {
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Scope {
    world: World,
    owner: usize,
    data: usize,
    adapter: usize,
    registry: usize,
    allocator: usize,
    thread: u32,
}

impl Scope {
    pub(super) fn resumes(self, prior: Self) -> bool {
        self.world.resumes(prior.world)
            && Self {
                world: prior.world,
                ..self
            } == prior
    }
}

pub(super) fn scope(session: &Session, owner: usize) -> Result<Scope> {
    let image = session.image;
    let base = session.base;
    let dll = session.osiris;
    let world = world(&Local, base, image.server)
        .filter(|w| w.loaded(image.running_table))
        .ok_or("server outside loaded sample")?;
    if Local.pointer(dll, 0x903b0) != Some(owner) {
        return Err("different Osiris owner");
    }
    let data = Local.pointer(owner, 8).ok_or("missing story data")?;
    let scheduler = Local
        .pointer(dll, 0x90390)
        .ok_or("missing story scheduler")?;
    // Mirror COsiris::NoStoryLoaded on this DLL. Neither field alone is a
    // reliable positive signal across story transitions.
    if Local
        .word(scheduler, 0x3ff0)
        .ok_or("unreadable scheduler")?
        == 0
        && Local.pointer(data, 0x10).is_none()
    {
        return Err("story unavailable");
    }
    let allocator = Local.pointer(dll, 0x903b8).ok_or("missing allocator")?;
    let adapter = Local
        .pointer(base, image.adapter)
        .ok_or("missing DIV adapter")?;
    let registry = Local.pointer(adapter, 8).ok_or("missing DIV registry")?;
    let query = base + image.query;
    let entry = Local.read::<23>(query).ok_or("unreadable query")?;
    if Local.pointer(dll, 0x88c80) != Some(query)
        || entry[..3] != [0x48, 0x83, 0x3d]
        || query
            .checked_add_signed(8 + i32::from_le_bytes(entry[3..7].try_into().unwrap()) as isize)
            != Some(base + image.adapter)
        || entry[7..]
            != [
                0, 0x74, 0x0a, 0x4c, 0x8b, 0xc2, 0x8b, 0xd1, 0xe9, 0xdc, 0xf7, 0xff, 0xff, 0x32,
                0xc0, 0xc3,
            ]
    {
        return Err("query callback differs from image");
    }
    Ok(Scope {
        world,
        owner,
        data,
        allocator,
        adapter,
        registry,
        thread: thread(),
    })
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Node {
    next: *mut Node,
    value: u64,
    tag: u16,
    external: u8,
    padding: [u8; 5],
}
const _: () = assert!(size_of::<Node>() == 24 && align_of::<Node>() == 8);

type Construct = unsafe extern "system" fn(*mut Node) -> *mut Node;
type Destroy = unsafe extern "system" fn(*mut Node);
type SetType = unsafe extern "system" fn(*mut Node, u16);
type SetString = unsafe extern "system" fn(*mut Node, *const u8);
type Query = unsafe extern "system" fn(u32, *mut Node) -> u8;

struct Methods {
    construct: Construct,
    destroy: Destroy,
    set_type: SetType,
    set_string: SetString,
    query: Query,
}

impl Methods {
    fn resolve(session: &Session) -> Result<Self> {
        let export = |name: &CStr, offset: usize| {
            let loaded = unsafe { GetProcAddress(session.osiris as _, name.as_ptr().cast()) };
            loaded
                .map(|f| f as usize)
                .filter(|addr| *addr == session.osiris + offset)
                .ok_or("Osiris export mismatch")
        };
        // Checked exports in the pinned DLL and the exact callback address
        // in the pinned executable. No data supplied by a caller selects code.
        unsafe {
            Ok(Self {
                construct: std::mem::transmute::<usize, Construct>(export(
                    c"??0COsiArgumentDesc@@QEAA@XZ",
                    0x50c40,
                )?),
                destroy: std::mem::transmute::<usize, Destroy>(export(
                    c"??1COsiArgumentDesc@@QEAA@XZ",
                    0x50c60,
                )?),
                set_type: std::mem::transmute::<usize, SetType>(export(
                    c"?SetType@COsiArgumentDesc@@QEAAXW4TOsiValueType@@@Z",
                    0x50c20,
                )?),
                set_string: std::mem::transmute::<usize, SetString>(export(
                    c"?SetAnyString@COsiArgumentDesc@@QEAAXPEBD@Z",
                    0x50ad0,
                )?),
                query: std::mem::transmute::<usize, Query>(session.base + session.image.query),
            })
        }
    }
}

#[derive(Clone, Copy)]
enum Input<'a> {
    Text(&'a CStr),
    Integer(u32),
    Real(f32),
}
const MAX_ARGS: usize = 10;
const DECLINED: &str = "DIV callback declined";

struct Arguments<'a> {
    methods: &'a Methods,
    nodes: [Node; MAX_ARGS],
    owned: Option<[Node; MAX_ARGS]>,
    initialized: usize,
}

impl Drop for Arguments<'_> {
    fn drop(&mut self) {
        // DIV query output strings are borrowed even when external == 0.
        // Restore our original nodes, including any SetAnyString allocation,
        // before destroying them. This also handles partial or invalid output.
        if let Some(original) = self.owned.take() {
            self.nodes = original;
        }
        for node in &mut self.nodes[..self.initialized] {
            // The stock destructor recursively deletes successors. These
            // inline arguments belong to Rust and are destroyed separately.
            node.next = ptr::null_mut();
            unsafe { (self.methods.destroy)(node) };
        }
    }
}

impl<'a> Arguments<'a> {
    fn new(methods: &'a Methods) -> Self {
        Self {
            methods,
            nodes: [Node::default(); MAX_ARGS],
            owned: None,
            initialized: 0,
        }
    }

    fn invoke(
        &mut self,
        callback: Query,
        handle: u32,
        types: &[u8],
        inputs: &[Input<'_>],
    ) -> Result<&[Node]> {
        self.dispatch(types, inputs, |first| {
            Ok(unsafe { callback(handle, first) })
        })
    }

    fn dispatch(
        &mut self,
        types: &[u8],
        inputs: &[Input<'_>],
        callback: impl FnOnce(*mut Node) -> Result<u8>,
    ) -> Result<&[Node]> {
        let n = inputs.len();
        if self.initialized != 0
            || types.len() > self.nodes.len()
            || n > types.len()
            || !inputs.iter().zip(types).all(|(input, &tag)| match input {
                Input::Text(_) => {
                    matches!(tag, 4..=8 | 16 | 21)
                }
                Input::Integer(_) => tag == 1,
                Input::Real(value) => tag == 3 && value.is_finite(),
            })
        {
            return Err("invalid descriptor layout");
        }
        for (&ty, node) in types.iter().zip(&mut self.nodes) {
            let address = ptr::from_mut(node);
            if unsafe { (self.methods.construct)(address) } != address {
                return Err("argument construction failed");
            }
            self.initialized += 1;
            unsafe { (self.methods.set_type)(node, u16::from(ty)) };
            if node.tag != u16::from(ty)
                || node.value != 0
                || node.external != 0
                || !node.next.is_null()
            {
                return Err("unexpected argument representation");
            }
        }
        for (node, input) in self.nodes.iter_mut().zip(inputs) {
            match input {
                Input::Text(text) => {
                    unsafe { (self.methods.set_string)(node, text.as_ptr().cast()) };
                    if node.value == 0 || node.external != 0 {
                        return Err("argument copy failed");
                    }
                }
                Input::Integer(value) => node.value = u64::from(*value),
                Input::Real(value) => node.value = u64::from(value.to_bits()),
            }
        }
        self.owned = Some(self.nodes);
        let first = self.nodes.as_mut_ptr();
        for i in 1..types.len() {
            unsafe { (*first.add(i - 1)).next = first.add(i) };
        }
        let ok = callback(first)?;
        if self.nodes[..n]
            .iter()
            .zip(self.owned.as_ref().unwrap())
            .any(|(node, owned)| node.value != owned.value)
        {
            return Err("DIV callback replaced its input");
        }
        for (i, &ty) in types.iter().enumerate() {
            let expected = if i + 1 < types.len() {
                first.wrapping_add(i + 1)
            } else {
                ptr::null_mut()
            };
            let node = &self.nodes[i];
            if node.tag != u16::from(ty) || node.next != expected || node.external != 0 {
                return Err("unexpected result representation");
            }
        }
        match ok {
            0 => Err(DECLINED),
            1 => Ok(&self.nodes[..types.len()]),
            _ => Err("unexpected DIV return code"),
        }
    }
}
fn text(node: &Node) -> Result<CString> {
    let at = node.value as usize;
    let mut bytes = Vec::with_capacity(128);
    for i in 0..128 {
        let b = Local
            .read::<1>(at.checked_add(i).ok_or("invalid string")?)
            .ok_or("unreadable string")?[0];
        if b == 0 {
            return CString::new(bytes).map_err(|_| "invalid string");
        }
        if !b.is_ascii_graphic() {
            return Err("invalid identifier");
        }
        bytes.push(b);
    }
    Err("unterminated string")
}

fn guid(host: &CStr) -> Result<&str> {
    let value = host.to_str().map_err(|_| "invalid host")?;
    let start = value.len().checked_sub(36).ok_or("short host id")?;
    let id = value.get(start..).ok_or("invalid host id")?;
    if id == "00000000-0000-0000-0000-000000000000"
        || !id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("invalid host id");
    }
    Ok(id)
}

// Only these signatures can cross the engine boundary. Declared aliases
// matter even when two values have the same underlying representation.
type Signature = (u32, u32, &'static str, &'static [u8]);
const COMMON: &[Signature] = &[
    (90, 2, "GetReservedUserID", &[6, 1]),
    (91, 2, "GetCurrentCharacter", &[1, 6]),
    (92, 2, "IsControlled", &[6, 1]),
    (695, 2, "IsInCombat", &[5, 1]),
    (728, 2, "GetUserCount", &[1]),
    (1053, 3, "LevelGameplayStarted", &[4, 1]),
    (1062, 3, "LevelUnloading", &[4]),
    (1091, 3, "SavegameLoadStarted", &[]),
];
const OPEN: &[Signature] = &[
    (29, 2, "IsDead", &[6, 1]),
    (170, 2, "IsInteractionDisabled", &[6, 1]),
    (242, 3, "UseStarted", &[6, 7]),
    (357, 2, "IsOpened", &[7, 1]),
    (359, 2, "IsClosed", &[7, 1]),
    (361, 2, "IsLocked", &[7, 1]),
    (363, 2, "IsContainer", &[7, 1]),
    (387, 2, "GetCanInteract", &[7, 1]),
    (437, 3, "Opened", &[7]),
    (443, 3, "Closed", &[7]),
    (534, 2, "IsInInventory", &[5, 1]),
    (554, 2, "IsItem", &[5, 1]),
    (555, 2, "IsOnStage", &[5, 1]),
];
const COMBAT: &[Signature] = &[
    (262, 3, "MissedBy", &[6, 6, 6, 1]),
    (263, 3, "CriticalHitBy", &[6, 6, 6, 1]),
    (1103, 3, "AttackedBy", &[5, 5, 5, 4, 1, 4, 1]),
    (1117, 3, "CombatRoundStarted", &[5, 1]),
    (1118, 3, "CombatEnded", &[5]),
    (1125, 3, "TurnEnded", &[5]),
    (1188, 3, "UsingSpellOnTarget", &[5, 5, 4, 4, 4, 1]),
    (1202, 3, "ReactionInterruptUsed", &[5, 4, 1]),
    (1203, 3, "ReactionInterruptActionNeeded", &[5]),
];

pub(super) fn attack_event(ord: u32) -> bool {
    matches!(ord, 262 | 263 | 1103 | 1188)
}

fn handle(ord: u32, kind: u32) -> u32 {
    0x8000_0000 | (ord << 3) | kind
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Sources {
    pub open: bool,
    pub combat: bool,
    pub cower: bool,
    pub party: bool,
    pub zone: bool,
    pub flag: bool,
    pub attack: bool,
    pub status_change: bool,
    pub status_request: bool,
}

pub(super) fn mappings(rows: usize, count: usize) -> Option<Sources> {
    use memory::{name, pointer};
    let base = Local.pointer(rows, 0)?;
    if Local.word(count, 0)? != 1303 {
        return None;
    }
    let mut bytes = vec![0; 1303 * 24];
    if !Local.copy(base, &mut bytes) {
        return None;
    }
    let mut seen = [false; 1303];
    let mut sources = Sources {
        open: true,
        combat: true,
        cower: true,
        party: true,
        zone: true,
        flag: true,
        attack: true,
        status_change: true,
        status_request: true,
    };
    for row in bytes.as_chunks::<24>().0 {
        let id = u32::from_le_bytes(row[8..12].try_into().ok()?);
        let ord = (id & 0x7fff_ffff) >> 3;
        if std::mem::replace(seen.get_mut(ord as usize)?, true) {
            return None;
        }
        let valid = |&(_, kind, label, tags): &Signature| -> Option<()> {
            let raw = name(&Local, pointer(row))?;
            let mut types = [0; MAX_ARGS];
            if id != handle(ord, kind)
                || raw.split(|&b| b == 0).next()? != label.as_bytes()
                || u32::from_le_bytes(row[12..16].try_into().ok()?) as usize != tags.len()
                || (!tags.is_empty() && !Local.copy(pointer(&row[16..]), &mut types[..tags.len()]))
                || &types[..tags.len()] != tags
            {
                return None;
            }
            Some(())
        };
        if let Some(signature) = COMMON.iter().find(|s| s.0 == ord) {
            valid(signature)?;
        } else if let Some(signature) = OPEN.iter().find(|s| s.0 == ord) {
            sources.open &= valid(signature).is_some();
        } else if let Some(signature) = COMBAT.iter().find(|s| s.0 == ord) {
            let available = valid(signature).is_some();
            if attack_event(ord) {
                sources.attack &= available;
            }
            if ord != 263 {
                sources.combat &= available;
            }
        }
        if let Some(signature) = cower::ROWS.iter().find(|s| s.0 == ord) {
            sources.cower &= valid(signature).is_some();
        }
        if let Some(signature) = status_change::ROWS.iter().find(|s| s.0 == ord) {
            let available = valid(signature).is_some();
            sources.cower &= available;
            sources.status_change &= available;
        }
        if let Some(signature) = runtime_status::ROWS.iter().find(|s| s.0 == ord) {
            sources.status_request &= valid(signature).is_some();
        }
        if let Some(signature) = party::ROWS.iter().find(|s| s.0 == ord) {
            sources.party &= valid(signature).is_some();
        }
        if let Some(signature) = zone::ROWS.iter().find(|s| s.0 == ord) {
            sources.zone &= valid(signature).is_some();
        }
        if let Some(signature) = flag::SHARED.iter().find(|s| s.0 == ord) {
            let available = valid(signature).is_some();
            sources.cower &= available;
            sources.flag &= available;
        }
        if let Some(signature) = combat::SHARED.iter().find(|s| s.0 == ord) {
            sources.attack &= valid(signature).is_some();
        }
        if ord == flag::NAME.0 {
            sources.flag &= valid(&flag::NAME).is_some();
        }
    }
    Some(sources)
}

fn query<T>(
    m: &Methods,
    ord: u32,
    inputs: &[Input],
    read: impl FnOnce(&Node) -> Result<T>,
) -> Result<T> {
    let &(_, _, _, tags) = COMMON
        .iter()
        .chain(OPEN)
        .chain(combat::SHARED)
        .chain(flag::SHARED)
        .chain([&flag::NAME])
        .chain(cower::ROWS)
        .chain(runtime_status::ROWS)
        .chain(party::ROWS)
        .chain(zone::ROWS)
        .find(|s| s.0 == ord && s.1 == 2)
        .ok_or("unknown query")?;
    if inputs.len() + 1 != tags.len() {
        return Err("wrong query arity");
    }
    let mut args = Arguments::new(m);
    let nodes = args.invoke(m.query, handle(ord, 2), tags, inputs)?;
    read(nodes.last().ok_or("no output")?)
}

pub(super) fn opened(session: &Session, request: OpenRequest) -> Option<bool> {
    let m = Methods::resolve(session).ok()?;
    let c = CString::new(request.container.uuid()).ok()?;
    let flag = |ord| query(&m, ord, &[Input::Text(&c)], |node| Ok(node.value as u32)).ok();
    match (flag(357)?, flag(359)?) {
        (1, 0) => Some(true),
        (0, 1) => Some(false),
        _ => None,
    }
}

pub(super) fn reaction_control(
    session: &Session,
    actor: [u8; 16],
) -> std::result::Result<(), Error> {
    let m = Methods::resolve(session).map_err(|_| Error::Unavailable)?;
    let id = gatekit_sdk::inapi::format_uuid(actor);
    let a = CString::new(id.as_str()).map_err(|_| Error::Invalid)?;
    control(&m, &a, &id)?;
    if query(&m, 695, &[Input::Text(&a)], |n| Ok(n.value as u32)) != Ok(1) {
        return Err(Error::Stale);
    }
    Ok(())
}

fn control(m: &Methods, a: &CStr, uuid: &str) -> std::result::Result<(), Error> {
    use Input::*;
    let failed = |_: &'static str| Error::Unavailable;
    let actor = Text(a);
    let integer =
        |ord, inputs: &[Input]| query(m, ord, inputs, |node| Ok(node.value as u32)).map_err(failed);
    if integer(728, &[])? != 1 {
        return Err(Error::Ambiguous);
    }
    // The server's reserved user and local player are different namespaces.
    // Join them on the controlled actor instead of copying either number.
    let user = integer(90, &[actor])?;
    let current = query(m, 91, &[Integer(user)], text).map_err(failed)?;
    if user == 0xffff0000
        || !guid(&current).map_err(failed)?.eq_ignore_ascii_case(uuid)
        || integer(92, &[actor])? != 1
    {
        return Err(Error::NotControlled);
    }
    Ok(())
}

pub(super) fn preflight(session: &Session, request: OpenRequest) -> std::result::Result<(), Error> {
    use Input::*;
    let failed = |_: &'static str| Error::Unavailable;
    let m = Methods::resolve(session).map_err(failed)?;
    let a = CString::new(request.actor.uuid()).map_err(|_| Error::Invalid)?;
    let c = CString::new(request.container.uuid()).map_err(|_| Error::Invalid)?;
    let actor = Text(&a);
    let item = Text(&c);
    let integer = |ord, inputs: &[Input]| {
        query(&m, ord, inputs, |node| Ok(node.value as u32)).map_err(failed)
    };
    control(&m, &a, &request.actor.uuid())?;
    if integer(29, &[actor])? != 0
        || integer(170, &[actor])? != 0
        || integer(695, &[actor])? != 0
        || integer(554, &[item])? != 1
        || integer(555, &[item])? != 1
        || integer(534, &[item])? != 0
        || integer(363, &[item])? != 1
    {
        return Err(Error::Unavailable);
    }
    if opened(session, request).ok_or(Error::Unavailable)? {
        return Err(Error::AlreadyOpen);
    }
    match integer(361, &[item])? {
        0 => {}
        1 => return Err(Error::Locked),
        _ => return Err(Error::Unavailable),
    }
    if integer(387, &[item])? != 1 {
        return Err(Error::Unavailable);
    }
    Ok(())
}

// Event arguments belong to Osiris and expire at the end of the call.
pub(super) fn matches(id: u32, mut at: usize, request: OpenRequest) -> Option<u32> {
    use memory::pointer;
    let &(ord, _, _, tags) = OPEN.iter().find(|s| s.1 == 3 && handle(s.0, 3) == id)?;
    for tag in tags {
        let bytes = Local.read::<24>(at)?;
        if bytes[16..18] != [*tag, 0] || bytes[18] > 1 {
            return None;
        }
        let value = pointer(&bytes[8..]);
        match *tag {
            6 | 7 => {
                let expected = if *tag == 6 {
                    request.actor
                } else {
                    request.container
                };
                let s = text(&Node {
                    value: value as u64,
                    ..Default::default()
                })
                .ok()?;
                if !guid(&s).ok()?.eq_ignore_ascii_case(&expected.uuid()) {
                    return None;
                }
            }
            1 if value as u32 <= 1 => {}
            _ => return None,
        }
        at = pointer(&bytes);
    }
    (at == 0).then_some(ord)
}

type Id = [u8; 16];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Name([u8; 128]);

impl Name {
    pub(super) fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() >= 128 || !bytes.iter().all(u8::is_ascii_graphic) {
            return None;
        }
        let mut name = [0; 128];
        name[..bytes.len()].copy_from_slice(bytes);
        Some(Self(name))
    }
    pub(super) fn as_bytes(&self) -> &[u8] {
        self.0.split(|b| *b == 0).next().unwrap()
    }
    pub(super) fn into_array(self) -> [u8; 128] {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Event {
    Ask(Id),
    Use(Id, Name, i32),
    Attack(Id, Id, Name, i32),
    Miss(Id, Id, i32),
    Critical(Id, Id, i32),
    Result(Id, Id, i32, i32),
    Round(Id),
    End(Id),
    TurnEnd(Id),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Route {
    Start,
    Leave,
    Reaction(u32),
    Open,
}

// A late reader reconstructs the active question from the server list.
pub(super) fn route(id: u32, combat: bool, open: bool) -> Option<Route> {
    if id & 0x8000_0007 != 0x8000_0003 {
        return None;
    }
    let ord = (id & 0x7fff_ffff) >> 3;
    match ord {
        1053 => Some(Route::Start),
        1062 | 1091 => Some(Route::Leave),
        _ if combat && COMBAT.iter().any(|s| s.0 == ord) => Some(Route::Reaction(ord)),
        _ if open && OPEN.iter().any(|s| s.0 == ord && s.1 == 3) => Some(Route::Open),
        _ => None,
    }
}

fn event_values(tags: &[u8], mut at: usize) -> Option<[u64; MAX_ARGS]> {
    use memory::pointer;
    let mut values = [0; MAX_ARGS];
    for (value, tag) in values.iter_mut().zip(tags) {
        let row = Local.read::<24>(at)?;
        if row[16..18] != [*tag, 0] || row[18] > 1 {
            return None;
        }
        *value = pointer(&row[8..]) as u64;
        at = pointer(&row);
    }
    (at == 0).then_some(values)
}

fn event_text(value: u64) -> Option<CString> {
    text(&Node {
        value,
        ..Default::default()
    })
    .ok()
}

fn event_uuid(raw: &CStr) -> Option<Id> {
    let s = guid(raw).ok()?;
    let mut out = [0; 16];
    for (i, n) in s.bytes().filter(|b| *b != b'-').enumerate() {
        out[i / 2] = out[i / 2] * 16 + (n as char).to_digit(16)? as u8;
    }
    Some(out)
}

// The weapon Watch only follows the direct Attack cause. Preserve other
// impacts for listeners that already handle their own attribution.
pub(super) fn combat_event(ord: u32, at: usize) -> Option<(Event, bool)> {
    let tags = COMBAT.iter().find(|s| s.0 == ord)?.3;
    let values = event_values(tags, at)?;
    let string = |i: usize| event_text(values[i]);
    let id = |i| event_uuid(&string(i)?);
    // The direct-attack consumer cannot attribute a proxy's damage to its
    // owner. Both callbacks provide the owner and the actual attacker.
    let direct_attacker = || {
        let owner = id(1)?;
        (owner == id(2)?).then_some(owner)
    };
    let event = match ord {
        1203 => Event::Ask(id(0)?),
        1202 => Event::Use(id(0)?, Name::new(string(1)?.as_bytes())?, values[2] as i32),
        1188 => Event::Attack(
            id(0)?,
            id(1)?,
            Name::new(string(2)?.as_bytes())?,
            values[5] as i32,
        ),
        262 => Event::Miss(id(0)?, direct_attacker()?, values[3] as i32),
        263 => Event::Critical(id(0)?, direct_attacker()?, values[3] as i32),
        1103 => Event::Result(
            id(0)?,
            direct_attacker()?,
            values[6] as i32,
            values[4] as i32,
        ),
        1117 => Event::Round(id(0)?),
        1118 => Event::End(id(0)?),
        1125 => Event::TurnEnd(id(0)?),
        _ => return None,
    };
    let direct = ord != 1103 || string(5).is_some_and(|cause| cause.as_bytes() == b"Attack");
    Some((event, direct))
}

pub(super) fn retail(args: usize) -> bool {
    let Some(a) = Local.read::<24>(args) else {
        return false;
    };
    let Some(b) = Local.read::<24>(memory::pointer(&a)) else {
        return false;
    };
    a[16..19] == [4, 0, 1]
        && b[16..19] == [1, 0, 0]
        && memory::pointer(&b) == 0
        && b[8..12] == [0; 4]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatekit_sdk::inapi::Target;

    #[test]
    fn a_mismatched_story_binding_only_disables_its_dependents() {
        // Model the retail mapping callback, including unrelated ordinals.
        let mut rows: Vec<_> = (0..1303)
            .map(|ord| [0, u64::from(handle(ord, 3)), 0])
            .collect();
        let mut labels = Vec::new();
        for &(ord, kind, label, tags) in COMMON
            .iter()
            .chain(OPEN)
            .chain(COMBAT)
            .chain(cower::ROWS)
            .chain(status_change::ROWS)
            .chain(runtime_status::ROWS)
            .chain(party::ROWS)
            .chain(zone::ROWS)
            .chain(combat::SHARED)
            .chain(flag::SHARED)
            .chain([&flag::NAME])
        {
            labels.push(CString::new(label).unwrap());
            rows[ord as usize] = [
                labels.last().unwrap().as_ptr() as u64,
                u64::from(handle(ord, kind)) | ((tags.len() as u64) << 32),
                tags.as_ptr() as u64,
            ];
        }
        let base = rows.as_ptr() as usize;
        let count = rows.len() as u32;
        let check = || {
            mappings(
                ptr::from_ref(&base) as usize,
                ptr::from_ref(&count) as usize,
            )
        };
        assert_eq!(
            check(),
            Some(Sources {
                open: true,
                combat: true,
                cower: true,
                party: true,
                zone: true,
                flag: true,
                attack: true,
                status_change: true,
                status_request: true,
            })
        );
        rows[1188][0] = rows[1202][0];
        assert_eq!(
            check(),
            Some(Sources {
                open: true,
                combat: false,
                cower: true,
                party: true,
                zone: true,
                flag: true,
                attack: false,
                status_change: true,
                status_request: true,
            })
        );
        rows[1188][0] = c"UsingSpellOnTarget".as_ptr() as u64;
        rows[263][0] = rows[262][0];
        let found = check().unwrap();
        assert!(found.combat && !found.attack);
        rows[263][0] = c"CriticalHitBy".as_ptr() as u64;
        rows[1202][0] = rows[1203][0];
        let found = check().unwrap();
        assert!(!found.combat && found.attack);
        rows[1202][0] = c"ReactionInterruptUsed".as_ptr() as u64;
        rows[437][2] = 0;
        assert_eq!(
            check(),
            Some(Sources {
                open: false,
                combat: true,
                cower: true,
                party: true,
                zone: true,
                flag: true,
                attack: true,
                status_change: true,
                status_request: true,
            })
        );
        rows[487][2] = 0;
        assert!(!check().unwrap().flag && check().unwrap().cower);
        rows[487][2] = flag::NAME.3.as_ptr() as u64;
        rows[1009][2] = 0;
        assert!(check().unwrap().flag && !check().unwrap().cower);
        assert!(check().unwrap().status_change);
        rows[1009][2] = cower::ROWS.iter().find(|s| s.0 == 1009).unwrap().3.as_ptr() as u64;
        rows[1089][2] = 0;
        let found = check().unwrap();
        assert!(!found.cower && !found.status_change && found.flag);
        rows[1089][2] = status_change::ROWS[1].3.as_ptr() as u64;
        rows[769][2] = 0;
        let found = check().unwrap();
        assert!(!found.status_request && found.status_change && found.cower);
        rows[482][2] = 0;
        assert!(!check().unwrap().flag);
        assert!(!check().unwrap().cower);
        rows[92][1] ^= 1;
        assert_eq!(check(), None);
    }

    #[test]
    fn event_identifiers_are_never_truncated_or_normalized() {
        assert!(Name::new(b"").is_none());
        assert!(Name::new(b"Spell\0Suffix").is_none());
        assert!(Name::new(&[b'A'; 128]).is_none());
        assert_eq!(Name::new(&[b'A'; 127]).unwrap().as_bytes(), &[b'A'; 127]);
        assert_ne!(Name::new(b"Other"), Name::new(b"other"));
    }

    #[test]
    fn story_routes_preserve_idle_wakes_and_do_not_cross_sources() {
        for &(ord, kind, _, _) in COMMON.iter().chain(OPEN).chain(COMBAT) {
            let id = handle(ord, kind);
            let expected = match ord {
                1053 => Some(Route::Start),
                1062 | 1091 => Some(Route::Leave),
                242 | 437 | 443 => Some(Route::Open),
                262 | 263 | 1103 | 1117 | 1118 | 1125 | 1188 | 1202 | 1203 => {
                    Some(Route::Reaction(ord))
                }
                _ => None,
            };
            assert_eq!(route(id, true, true), expected);
            assert_eq!(route(id & 0x7fff_ffff, true, true), None);
            assert_eq!(route(handle(ord, 2), true, true), None);
            match expected {
                Some(Route::Open) => assert_eq!(route(id, true, false), None),
                Some(Route::Reaction(_)) => assert_eq!(route(id, false, true), None),
                _ => assert_eq!(route(id, false, false), expected),
            }
        }
        assert_eq!(route(handle(1204, 3), true, true), None);
    }

    #[test]
    fn reaction_callbacks_preserve_roles_manual_flag_attack_id_and_zero_damage() {
        // The DX11 miss reported the mover first on impact and the hero
        // first on launch. Character aliases differ across these callbacks.
        let hero = c"S_Player_Astarion_c7c13742-bacd-460a-8f65-f864fe41f255".as_ptr() as u64;
        let mover = c"Goblins_Female_Caster_452b3097-c8b3-10a3-bce6-496d9c04030e".as_ptr() as u64;
        let combat = c"a3c722c6-725e-1098-3d3b-d6200b5098ad".as_ptr() as u64;
        let actor = 0xc7c13742_bacd_460a_8f65_f864fe41f255u128.to_be_bytes();
        let target = 0x452b3097_c8b3_10a3_bce6_496d9c04030eu128.to_be_bytes();
        let encounter = 0xa3c722c6_725e_1098_3d3b_d6200b5098adu128.to_be_bytes();
        let interrupt = c"Interrupt_AttackOfOpportunity".as_ptr() as u64;
        let spell = c"Target_MainHandAttack".as_ptr() as u64;
        let empty = c"".as_ptr() as u64;
        let signal = |ord, args: &[(u16, u64)]| {
            let mut nodes = [Node::default(); MAX_ARGS];
            let mut next = std::ptr::null_mut();
            for (node, &(tag, value)) in nodes.iter_mut().zip(args).rev() {
                *node = Node {
                    next,
                    tag,
                    value,
                    external: u8::from(tag != 1),
                    ..Node::default()
                };
                next = node;
            }
            combat_event(ord, next as usize)
        };
        let decode = |ord, args: &[(u16, u64)]| signal(ord, args).map(|(event, _)| event);
        assert!(matches!(decode(1203, &[(5, hero)]), Some(Event::Ask(a)) if a == actor));
        for flag in [0, 1] {
            assert!(matches!(
                decode(1202, &[(5, hero), (4, interrupt), (1, flag)]),
                Some(Event::Use(a, name, auto)) if a == actor && name.as_bytes() == b"Interrupt_AttackOfOpportunity" && auto == flag as i32
            ));
        }
        let mut launch = [
            (5, hero),
            (5, mover),
            (4, spell),
            (4, c"target".as_ptr() as u64),
            (4, empty),
            (1, 1),
        ];
        assert!(matches!(
            decode(1188, &launch),
            Some(Event::Attack(a, t, name, 1)) if (a, t) == (actor, target) && name.as_bytes() == b"Target_MainHandAttack"
        ));
        let replacement = c"Target_MainHandAttack_OpportunityAttack";
        launch[2].1 = replacement.as_ptr() as u64;
        let Some(Event::Attack(a, t, name, 1)) = decode(1188, &launch) else {
            panic!()
        };
        assert_eq!((a, t), (actor, target));
        assert_eq!(name.as_bytes(), replacement.to_bytes());
        assert!(
            name.into_array()[replacement.to_bytes().len()..]
                .iter()
                .all(|b| *b == 0)
        );
        launch[2].1 = empty;
        assert!(decode(1188, &launch).is_none());
        assert!(matches!(
            decode(262, &[(6, mover), (6, hero), (6, hero), (1, 1)]),
            Some(Event::Miss(t, a, 1)) if (a, t) == (actor, target)
        ));
        assert!(decode(262, &[(6, mover), (6, hero), (6, mover), (1, 1)]).is_none());
        assert!(matches!(
            decode(263, &[(6, mover), (6, hero), (6, hero), (1, 3)]),
            Some(Event::Critical(t, a, 3)) if (a, t) == (actor, target)
        ));
        assert!(decode(263, &[(6, mover), (6, hero), (6, mover), (1, 3)]).is_none());
        let mut impact = [
            (5, mover),
            (5, hero),
            (5, hero),
            (4, empty),
            (1, 0),
            (4, c"Attack".as_ptr() as u64),
            (1, 1),
        ];
        assert!(matches!(
            decode(1103, &impact),
            Some(Event::Result(t, a, 1, 0)) if (a, t) == (actor, target)
        ));
        assert!(matches!(
            decode(1117, &[(5, combat), (1, 2)]),
            Some(Event::Round(c)) if c == encounter
        ));
        assert!(matches!(decode(1125, &[(5, mover)]), Some(Event::TurnEnd(t)) if t == target));
        assert!(signal(1103, &impact).unwrap().1);
        impact[5].1 = c"Status".as_ptr() as u64;
        assert!(!signal(1103, &impact).unwrap().1);
        assert!(decode(1103, &impact[..6]).is_none());
        impact[2].1 = mover;
        assert!(decode(1103, &impact).is_none());
        assert!(decode(1203, &[(5, hero), (1, 0)]).is_none());
        assert!(decode(1203, &[(6, hero)]).is_none());
        assert!(decode(1203, &[(5, empty)]).is_none());
    }

    #[test]
    fn event_arguments_must_name_the_expected_participants() {
        let target = |v| Target {
            world: 12,
            instance: 0x180000100000010 + u64::from(v),
            uuid: [v; 16],
        };
        let request = OpenRequest {
            actor: target(1),
            container: target(2),
            player: 1,
        };
        let actor = CString::new(format!("Hero_{}", request.actor.uuid())).unwrap();
        let container = CString::new(request.container.uuid()).unwrap();
        let other = CString::new(target(3).uuid()).unwrap();
        let mut item = Node {
            tag: 7,
            value: container.as_ptr() as u64,
            ..Node::default()
        };
        let mut hero = Node {
            tag: 6,
            value: actor.as_ptr() as u64,
            next: &raw mut item,
            ..Node::default()
        };
        let event =
            |ord, arg: &Node| matches(handle(ord, 3), std::ptr::from_ref(arg) as usize, request);
        assert_eq!(event(242, &hero), Some(242));
        assert_eq!(event(243, &hero), None);
        assert_eq!(event(437, &item), Some(437));
        assert_eq!(event(443, &item), Some(443));
        hero.value = other.as_ptr() as u64;
        assert_eq!(event(242, &hero), None);
        hero.value = actor.as_ptr() as u64;
        item.value = other.as_ptr() as u64;
        assert_eq!(event(242, &hero), None);
        assert_eq!(event(437, &item), None);
        item.value = container.as_ptr() as u64;
        item.tag = 6;
        assert_eq!(event(437, &item), None);
        item.tag = 7;
        item.next = &raw mut hero;
        assert_eq!(event(437, &item), None);
        assert_eq!(matches(handle(437, 3), 0, request), None);
    }
}
