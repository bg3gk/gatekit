//! A single typed, read-only sample after the stock gameplay-start event.
//! Every address in Scope expires on return to the event's original caller.
use crate::{
    Probe,
    identity::Session,
    observations::{Local, Memory, Read, World, world},
    thread,
};
use serde_json::{Value, json};
use std::{
    ffi::{CStr, CString},
    ptr,
    sync::atomic::Ordering,
};
use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
#[cfg(all(feature = "actor-experiment", not(feature = "equipment")))]
pub(crate) mod actor;
#[cfg(feature = "dialogue")]
mod dialogue;
#[cfg(feature = "equipment")]
pub(crate) mod equipment;
#[cfg(any(feature = "equipment", feature = "paired-daggers"))]
mod gear;
#[cfg(feature = "guide-check")]
pub(crate) mod guide;
#[cfg(feature = "inventory")]
mod inventory;
#[cfg(feature = "staging")]
mod staging;
#[cfg(feature = "volo-check")]
pub(crate) mod volo;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Scope {
    world: World,
    owner: usize,
    data: usize,
    adapter: usize,
    registry: usize,
    allocator: usize,
    thread: u32,
}

fn scope(session: &Session, owner: usize) -> Result<Scope> {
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

pub struct Start {
    generation: u64,
    before: Result<Scope>,
    #[cfg(feature = "inventory")]
    inventory: bool,
}

impl Start {
    pub fn capture(
        session: &Session,
        owner: usize,
        generation: u64,
        #[cfg(feature = "inventory")] inventory: bool,
    ) -> Self {
        Self {
            generation,
            before: scope(session, owner),
            #[cfg(feature = "inventory")]
            inventory,
        }
    }

    pub fn finish(self, probe: &Probe, code: i32) {
        let mut report = json!({"event_result":code,"completed":false});
        let attempt = (|| {
            if code != 0 {
                return Err("event not accepted");
            }
            let before = self.before?;
            let current = || {
                if !probe.ready.load(Ordering::Acquire)
                    || probe.generation.load(Ordering::Acquire) != self.generation
                    || !probe.slots.owned()
                    || scope(&probe.session, before.owner)? != before
                {
                    return Err("changed story context");
                }
                Ok(())
            };
            current()?;
            let methods = Methods::resolve(&probe.session)?;
            let host = inspect(&methods, current, &mut report)?;
            #[cfg(feature = "inventory")]
            inventory::sample(
                self.inventory,
                self.generation,
                &methods,
                current,
                &host,
                &mut report,
            );
            #[cfg(feature = "dialogue")]
            if dialogue::eligible(self.generation, &report) {
                current()?;
                report["dialogue"] =
                    dialogue::sample(probe, before, self.generation, &methods, current);
                current()?;
                #[cfg(feature = "staging")]
                if report["dialogue"]["completed"] == true {
                    report["staging"] = staging::sample(
                        probe,
                        before,
                        self.generation,
                        &methods,
                        current,
                        &host,
                        &report,
                    );
                    current()?;
                }
            }
            #[cfg(all(feature = "equipment", not(feature = "scrolls")))]
            if self.generation == 1 && report["inventory"]["completed"] == true {
                current()?;
                report[equipment::selected().name] = probe.experiment.arm(probe, before, &report);
            }
            #[cfg(feature = "scrolls")]
            if self.generation <= 2 && report["inventory"]["completed"] == true {
                current()?;
                probe.experiment.sample(
                    probe,
                    before,
                    self.generation,
                    &methods,
                    &host,
                    &mut report,
                )?;
            }
            #[cfg(all(feature = "actor-experiment", not(feature = "equipment")))]
            if self.generation <= 2 {
                current()?;
                report["actor"] = probe.experiment.start(
                    probe,
                    before,
                    self.generation,
                    &methods,
                    &host,
                    &report,
                );
                current()?;
            }
            #[cfg(feature = "guide-check")]
            probe.guide.offer(probe, before, self.generation, &report);
            #[cfg(feature = "volo-check")]
            if self.generation <= 2 && report["inventory"]["completed"] == true {
                let mut out = json!({"completed":false,"generation":self.generation});
                let result =
                    volo::sample(probe, before, &methods, current, &host, &report, &mut out);
                match result {
                    Ok(eligible) => {
                        out["completed"] = json!(true);
                        out["eligible"] = json!(eligible);
                        #[cfg(feature = "volo-arrival")]
                        if eligible && self.generation == 1 {
                            current()?;
                            probe.arrival.offer(probe, before);
                        }
                    }
                    Err(reason) => out["error"] = json!(reason),
                }
                report["volo"] = out;
                current()?;
            }
            drop(host);
            Ok(())
        })();
        match attempt {
            Ok(()) => report["completed"] = json!(true),
            Err(e) => report["error"] = json!(e),
        }
        if let Ok(mut state) = probe.state.lock() {
            probe.enqueue(
                &mut state,
                crate::EVENT,
                self.generation,
                json!({"host":report}),
            );
        }
    }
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

enum Input<'a> {
    Text(&'a CStr),
    #[cfg(any(feature = "equipment", feature = "staging"))]
    Integer(u32),
    #[cfg(feature = "staging")]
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

    fn read(&mut self, op: Read, inputs: &[&CStr]) -> Result<&[Node]> {
        if self.initialized != 0 || inputs.len() != op.inputs() {
            return Err("invalid query shape");
        }
        let values: &[_] = match inputs {
            [] => &[],
            [one] => &[Input::Text(one)],
            [one, two] => &[Input::Text(one), Input::Text(two)],
            _ => return Err("invalid input count"),
        };
        self.invoke(self.methods.query, op.handle(), op.types(), values)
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
                    matches!(tag, 4..=7 | 21)
                        || cfg!(feature = "guide-check") && tag == 8
                        || cfg!(feature = "volo-check") && tag == 16
                        || cfg!(any(feature = "volo-interaction", feature = "camp-check"))
                            && tag == 11
                }
                #[cfg(any(feature = "equipment", feature = "staging"))]
                Input::Integer(_) => tag == 1,
                #[cfg(feature = "staging")]
                Input::Real(x) => tag == 3 && x.is_finite(),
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
                #[cfg(any(feature = "equipment", feature = "staging"))]
                Input::Integer(value) => node.value = u64::from(*value),
                #[cfg(feature = "staging")]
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

#[cfg(any(
    feature = "equipment",
    feature = "guide-entry",
    feature = "volo-arrival",
    feature = "paired-daggers"
))]
fn call(
    session: &Session,
    scope: Scope,
    signature: crate::observations::Signature,
) -> Result<Query> {
    let address = session.base + session.image.call;
    let bytes = Local
        .read::<30>(address)
        .ok_or("unreadable DIV command entry")?;
    if Local.pointer(session.osiris, 0x88c78) != Some(address)
        || bytes[..10] != [0x40, 0x53, 0x55, 0x48, 0x83, 0xec, 0x38, 0x48, 0x8b, 0x2d]
        || address
            .checked_add_signed(14 + i32::from_le_bytes(bytes[10..14].try_into().unwrap()) as isize)
            != Some(session.base + session.image.adapter)
        || bytes[14..]
            != [
                0x48, 0x8b, 0xda, 0x48, 0x85, 0xed, 0x0f, 0x84, 0xe6, 0, 0, 0, 0x48, 0x8b, 0x45, 8,
            ]
    {
        return Err("unexpected DIV command callback");
    }
    let ordinal = (signature.handle() >> 3) & 0x1ff_ffff;
    let count = Local
        .word(scope.registry, 0x2c)
        .ok_or("missing DIV registry count")?;
    if ordinal >= count || count > 20_000 {
        return Err("invalid DIV registry bounds");
    }
    let entry = Local
        .pointer(scope.registry, 0x20)
        .and_then(|rows| Local.pointer(rows, ordinal as usize * 8))
        .ok_or("unavailable DIV command")?;
    if Local.word(entry, 0x18) != Some(signature.types().len() as u32) {
        return Err("DIV command arity mismatch");
    }
    // The exact images, registered callback, ordinal and arity have all been
    // verified. Only fixed operations in explicit experiment builds use this callback.
    Ok(unsafe { std::mem::transmute::<usize, Query>(address) })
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

fn inspect(
    methods: &Methods,
    current: impl Fn() -> Result<()>,
    report: &mut Value,
) -> Result<CString> {
    let mut read = |op: Read, host: Option<&CStr>| {
        report["step"] = json!(op.name());
        current()?;
        let mut args = Arguments::new(methods);
        let result = args.read(op, host.as_slice())?;
        let answer = match op {
            Read::UserCount | Read::Player => Value::from(result.last().unwrap().value as i32),
            Read::Host => {
                let name = text(&result[0])?;
                report[op.name()] = json!(guid(&name)?);
                return Ok(Some(name));
            }
            Read::Region => {
                let name = text(&result[1])?;
                if name.is_empty() {
                    return Err("empty region");
                }
                json!(name.to_str().map_err(|_| "invalid region")?)
            }
            Read::Position => {
                let xyz: [f32; 3] =
                    std::array::from_fn(|i| f32::from_bits(result[i + 1].value as u32));
                if !xyz.iter().all(|n| n.is_finite()) {
                    return Err("invalid position");
                }
                json!(xyz)
            }
            _ => return Err("unexpected host query"),
        };
        let confirmed = answer == 1;
        report[op.name()] = answer;
        if matches!(op, Read::UserCount | Read::Player) && !confirmed {
            return Err("expected one user and a player character");
        }
        Ok(None)
    };
    read(Read::UserCount, None)?;
    let host = read(Read::Host, None)?.ok_or("missing host")?;
    read(Read::Player, Some(&host))?;
    read(Read::Region, Some(&host))?;
    read(Read::Position, Some(&host))?;
    current()?;
    Ok(host)
}

#[cfg(test)]
mod tests;

#[cfg(any(feature = "guide-check", feature = "volo-check"))]
// Report only module-relative locations for the verified executable.
// The observer never invokes the candidate DIV call.
fn target(probe: &Probe, scope: Scope, s: crate::observations::Signature) -> Result<Value> {
    let rows = Local
        .pointer(scope.registry, 0x20)
        .ok_or("missing DIV rows")?;
    let ordinal = ((s.handle() >> 3) & 0x1ff_ffff) as usize;
    if Local.word(scope.registry, 0x2c) != Some(1303) || ordinal >= 1303 {
        return Err("wrong DIV bounds");
    }
    let row = Local
        .pointer(rows, ordinal * 8)
        .ok_or("missing DIV operation")?;
    let table = Local.pointer(row, 0).ok_or("missing DIV operation table")?;
    let method = Local.pointer(table, 8).ok_or("missing DIV method")?;
    let base = probe.session.base;
    if Local.word(row, 0x18) != Some(s.types().len() as u32)
        || Local.word(row, 0x28) != Some(s.handle())
        || table < base
        || method < base
        || !crate::bindings::image_method(base, table, method)
    {
        return Err("wrong DIV operation identity");
    }
    #[cfg(any(feature = "guide-entry", feature = "volo-arrival"))]
    if (table - base, method - base) != probe.session.image.div_method {
        return Err("unexpected DIV method or table");
    }
    Ok(
        json!({"ordinal":ordinal,"handle":format!("{:08x}",s.handle()),"arity":s.types().len(),"vtable_rva":format!("{:x}",table-base),"method_rva":format!("{:x}",method-base)}),
    )
}
