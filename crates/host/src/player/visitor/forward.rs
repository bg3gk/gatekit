//! A compiler-generated tail transfer keeps the engine return address intact.
#![no_std]

#[repr(C, packed)]
struct Slot(unsafe extern "system" fn(usize, usize) -> u8);

unsafe extern "system" {
    static VISIT: Slot;
}

/// # Safety
/// The slot holds the process-lifetime save callback with this exact ABI.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn visit(owner: usize, visitor: usize) -> u8 {
    unsafe { (VISIT.0)(owner, visitor) }
}
