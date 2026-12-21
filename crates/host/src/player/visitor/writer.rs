//! Steam 27290467. Only the verified Globals write call supplies this
//! borrowed visitor. The load worker reads the exact committed LSV.
use super::super::world::local;
use std::ffi::CStr;

#[repr(C)]
struct StringView {
    data: *const u8,
    len: i32,
}
type Intern = unsafe extern "system" fn(usize, *mut u32, *const StringView);
type Release = unsafe extern "system" fn(usize, *const u32);
type Enter = unsafe extern "system" fn(usize, *const u32) -> u8;
type Exit = unsafe extern "system" fn(usize, *const u32);
type Write = unsafe extern "system" fn(usize, *const u32, *const u8, u64, u32) -> u8;

pub(super) struct Layout {
    pub call: u32,
    pub original: usize,
    owner: usize,
    pub(super) strings: usize,
    intern: usize,
    release: usize,
    table: usize,
    methods: [usize; 6],
}

pub(super) const DX: Layout = Layout {
    call: 0x2b2888b,
    original: 0x2a772c0,
    owner: 0x603d078,
    strings: 0x604c320,
    intern: 0x4195070,
    release: 0x4195470,
    table: 0x59112e8,
    methods: [
        0x57d9d0, 0x4163ca0, 0x4163ca0, 0x4163d00, 0x4163ec0, 0x41119e0,
    ],
};
pub(super) const VK: Layout = Layout {
    call: 0x2b2879b,
    original: 0x2a771d0,
    owner: 0x62c67a8,
    strings: 0x62d5ad0,
    intern: 0x41cb590,
    release: 0x41cb990,
    table: 0x5b92040,
    methods: [
        0x57e6a0, 0x419a1c0, 0x419a1c0, 0x419a220, 0x419a3e0, 0x4147e20,
    ],
};

fn pointer(address: usize) -> Option<usize> {
    let mut bytes = [0; 8];
    if !local(address, &mut bytes) {
        return None;
    }
    let p = usize::from_le_bytes(bytes);
    (p != 0 && p.is_multiple_of(8)).then_some(p)
}

impl Layout {
    /// Called synchronously on the serializer thread. No references to game
    /// objects or string handles survive the original call.
    pub(super) unsafe fn submit(
        &self,
        base: usize,
        owner: usize,
        visitor: usize,
        staged: &gatekit_packages::storage::Staged,
        sources: &super::modules::Sources,
    ) -> Result<Vec<u8>, &'static str> {
        if pointer(base + self.owner) != Some(owner) || visitor == 0 || !visitor.is_multiple_of(8) {
            return Err("Unexpected Globals owner or visitor");
        }
        let object = visitor
            .checked_add(0xc0)
            .and_then(pointer)
            .ok_or("Missing Globals writer")?;
        let table = pointer(object).ok_or("Missing Globals writer table")?;
        let mut mode = [0; 4];
        if table != base + self.table
            || !local(
                object.checked_add(8).ok_or("Invalid writer address")?,
                &mut mode,
            )
            || u32::from_le_bytes(mode) != 1
        {
            return Err("Unexpected Globals writer table or mode");
        }
        for (offset, rva) in [0x40, 0x60, 0x68, 0x78, 0xa8, 0x190]
            .into_iter()
            .zip(self.methods)
        {
            if pointer(table + offset) != Some(base + rva) {
                return Err("Unexpected Globals writer method");
            }
        }
        let modules = sources
            .declarations(visitor)
            .ok_or("Native module declarations unavailable")?;
        let data = staged
            .finish(Some(modules))
            .map_err(|_| "GKSV assembly failed")?;
        let pool = pointer(base + self.strings)
            .and_then(|p| p.checked_add(0xc600))
            .ok_or("Missing writer string pool")?;
        // The two FixedString references are temporary, including on a refused
        // region. Balance each successful Enter before forwarding to Osiris.
        unsafe {
            let intern = std::mem::transmute::<usize, Intern>(base + self.intern);
            let release = std::mem::transmute::<usize, Release>(base + self.release);
            let enter = std::mem::transmute::<usize, Enter>(base + self.methods[2]);
            let exit = std::mem::transmute::<usize, Exit>(base + self.methods[3]);
            let write = std::mem::transmute::<usize, Write>(base + self.methods[4]);
            let key = |s: &CStr| {
                let mut k = u32::MAX;
                intern(
                    pool,
                    &mut k,
                    &StringView {
                        data: s.as_ptr().cast(),
                        len: s.count_bytes() as i32,
                    },
                );
                k
            };
            let region = key(c"GateKit");
            if region == u32::MAX {
                return Err("Cannot intern GateKit region");
            }
            let field = key(c"Payload");
            let mut ok = false;
            if field != u32::MAX {
                if enter(object, &region) != 0 {
                    ok = write(object, &field, data.as_ptr(), data.len() as u64, 0x19) != 0;
                    exit(object, &region);
                }
                release(pool, &field);
            }
            release(pool, &region);
            ok.then_some(data)
                .ok_or("Engine refused GateKit region or payload")
        }
    }
}
