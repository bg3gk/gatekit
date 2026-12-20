//! Win64 GumEvent callback generated in Rust. SPSC rings per thread, shared bounded admission.
//! GumEvent layout is pinned to official Frida Gum 17.9.5 gumevent.h (x64 union size 32).
//! No per-event JS or unobservable Gum JS sink queue participates in this transport.
use crate::{Result, error};
use iced_x86::code_asm::*;
use serde::Serialize;
use std::sync::atomic::{AtomicU32, AtomicU64};
#[repr(C)]
pub struct Budget {
    pub admitted: AtomicU64,
    pub limit: u64,
    pub enabled: AtomicU32,
    pub reserved: u32,
}
#[repr(C)]
pub struct State {
    pub reserved: AtomicU32,
    pub active: AtomicU32,
    pub head: AtomicU64,
    pub tail: AtomicU64,
    pub eligible: AtomicU64,
    pub overflow: AtomicU64,
    pub ignored: AtomicU64,
    pub scope_start: u64,
    pub scope_end: u64,
    pub mask: u64,
    pub budget: u64,
    pub ring: u64,
    pub unexpected: AtomicU64,
    pub limit_discarded: AtomicU64,
    pub reentrant: AtomicU64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Record {
    pub kind: u32,
    pub depth: i32,
    pub location: u64,
    pub target: u64,
    pub sequence: u64,
}
#[derive(Serialize)]
pub struct MachineCode {
    pub bytes: Vec<u8>,
    pub stop_offset: usize,
    pub state_size: usize,
    pub budget_size: usize,
    pub record_size: usize,
}
impl Budget {
    pub fn new(limit: u64) -> Self {
        Self {
            admitted: AtomicU64::new(0),
            limit,
            enabled: AtomicU32::new(1),
            reserved: 0,
        }
    }
}
impl State {
    pub fn new(
        budget: *const Budget,
        ring: *mut Record,
        capacity: usize,
        scope_start: u64,
        scope_end: u64,
    ) -> Result<Self> {
        if !(256..=65536).contains(&capacity)
            || !capacity.is_power_of_two()
            || budget.is_null()
            || ring.is_null()
            || (scope_end != 0 && scope_end <= scope_start)
        {
            return Err(error(
                "native sink requires valid budget/ring, power-of-two capacity 256..65536 and valid optional scope",
            ));
        }
        Ok(Self {
            reserved: AtomicU32::new(0),
            active: AtomicU32::new(0),
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
            eligible: AtomicU64::new(0),
            overflow: AtomicU64::new(0),
            ignored: AtomicU64::new(0),
            scope_start,
            scope_end,
            mask: (capacity - 1) as u64,
            budget: budget as u64,
            ring: ring as u64,
            unexpected: AtomicU64::new(0),
            limit_discarded: AtomicU64::new(0),
            reentrant: AtomicU64::new(0),
        })
    }
}
/// Callback signature: void process(const GumEvent* RCX, GumCpuContext* RDX, State* R8).
/// Uses only Win64 volatile registers and no stack space/calls. State and ring must remain alive.
pub fn machine_code() -> Result<MachineCode> {
    assert_eq!(std::mem::size_of::<Record>(), 32);
    assert_eq!(std::mem::size_of::<Budget>(), 24);
    assert_eq!(std::mem::size_of::<State>(), 112);
    assert_eq!(std::mem::offset_of!(State, ring), 80);
    let mut a = CodeAssembler::new(64)?;
    let mut finish = a.create_label();
    let mut leave = a.create_label();
    let mut exec = a.create_label();
    let mut known = a.create_label();
    let mut eligible = a.create_label();
    let mut target_scope = a.create_label();
    let mut ignored = a.create_label();
    let mut overflow = a.create_label();
    let mut reserve = a.create_label();
    let mut limit = a.create_label();
    let mut write_depth = a.create_label();
    let mut publish = a.create_label();
    let mut reentrant = a.create_label();
    a.mov(rdx, qword_ptr(r8 + 72))?;
    a.cmp(dword_ptr(rdx + 16), 0)?;
    a.je(leave)?;
    a.lock().inc(dword_ptr(r8 + 4))?;
    a.cmp(dword_ptr(r8 + 4), 1)?;
    a.jne(reentrant)?;
    a.cmp(dword_ptr(rdx + 16), 0)?;
    a.je(finish)?;
    a.mov(eax, dword_ptr(rcx))?;
    a.mov(r9, qword_ptr(rcx + 8))?;
    a.cmp(eax, 4)?;
    a.je(exec)?;
    a.cmp(eax, 1)?;
    a.je(known)?;
    a.cmp(eax, 2)?;
    a.je(known)?;
    a.cmp(eax, 8)?;
    a.je(known)?;
    a.inc(qword_ptr(r8 + 88))?;
    a.jmp(finish)?;
    a.set_label(&mut exec)?;
    a.xor(r10, r10)?;
    a.jmp(target_scope)?;
    a.set_label(&mut known)?;
    a.mov(r10, qword_ptr(rcx + 16))?;
    a.set_label(&mut target_scope)?;
    a.mov(r11, qword_ptr(r8 + 56))?;
    a.test(r11, r11)?;
    a.je(eligible)?;
    let mut check_target = a.create_label();
    a.cmp(r9, qword_ptr(r8 + 48))?;
    a.jb(check_target)?;
    a.cmp(r9, r11)?;
    a.jb(eligible)?;
    a.set_label(&mut check_target)?;
    a.cmp(eax, 1)?;
    let mut target = a.create_label();
    a.je(target)?;
    a.cmp(eax, 2)?;
    a.jne(ignored)?;
    a.set_label(&mut target)?;
    a.cmp(r10, qword_ptr(r8 + 48))?;
    a.jb(ignored)?;
    a.cmp(r10, r11)?;
    a.jb(eligible)?;
    a.set_label(&mut ignored)?;
    a.inc(qword_ptr(r8 + 40))?;
    a.jmp(finish)?;
    a.set_label(&mut eligible)?;
    a.inc(qword_ptr(r8 + 24))?;
    a.mov(rax, qword_ptr(r8 + 8))?;
    a.sub(rax, qword_ptr(r8 + 16))?;
    a.cmp(rax, qword_ptr(r8 + 64))?;
    a.ja(overflow)?;
    a.mov(rax, qword_ptr(rdx))?;
    a.set_label(&mut reserve)?;
    a.cmp(rax, qword_ptr(rdx + 8))?;
    a.jae(limit)?;
    a.lea(r11, qword_ptr(rax + 1))?;
    a.lock().cmpxchg(qword_ptr(rdx), r11)?;
    a.jne(reserve)?;
    a.mov(rax, qword_ptr(r8 + 8))?;
    a.and(rax, qword_ptr(r8 + 64))?;
    a.shl(rax, 5)?;
    a.mov(r11, qword_ptr(r8 + 80))?;
    a.add(r11, rax)?;
    a.mov(eax, dword_ptr(rcx))?;
    a.mov(dword_ptr(r11), eax)?;
    a.mov(dword_ptr(r11 + 4), 0)?;
    a.mov(qword_ptr(r11 + 8), r9)?;
    a.mov(qword_ptr(r11 + 16), r10)?;
    a.cmp(eax, 1)?;
    a.je(write_depth)?;
    a.cmp(eax, 2)?;
    a.jne(publish)?;
    a.set_label(&mut write_depth)?;
    a.mov(eax, dword_ptr(rcx + 24))?;
    a.mov(dword_ptr(r11 + 4), eax)?;
    a.set_label(&mut publish)?;
    a.mov(rax, qword_ptr(r8 + 24))?;
    a.mov(qword_ptr(r11 + 24), rax)?;
    // Aligned x64 head store is release-ordered after all record stores (SPSC).
    a.inc(qword_ptr(r8 + 8))?;
    a.jmp(finish)?;
    a.set_label(&mut overflow)?;
    a.inc(qword_ptr(r8 + 32))?;
    a.jmp(finish)?;
    a.set_label(&mut limit)?;
    a.inc(qword_ptr(r8 + 96))?;
    a.mov(dword_ptr(rdx + 16), 0)?;
    a.jmp(finish)?;
    a.set_label(&mut reentrant)?;
    a.lock().inc(qword_ptr(r8 + 104))?;
    a.set_label(&mut finish)?;
    a.lock().dec(dword_ptr(r8 + 4))?;
    a.set_label(&mut leave)?;
    a.ret()?;
    let mut bytes = a.assemble(0)?;
    let stop_offset = bytes.len().next_multiple_of(16);
    bytes.resize(stop_offset, 0xcc);
    let mut stop = CodeAssembler::new(64)?;
    stop.xor(eax, eax)?;
    stop.xchg(dword_ptr(rcx + 16), eax)?;
    stop.ret()?;
    bytes.extend(stop.assemble(stop_offset as u64)?);
    Ok(MachineCode {
        bytes,
        stop_offset,
        state_size: 112,
        budget_size: 24,
        record_size: 32,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::Ordering};
    #[repr(C)]
    struct Event {
        kind: u32,
        padding: u32,
        location: u64,
        target: u64,
        depth: i32,
        reserved: u32,
    }
    struct Executable {
        pointer: usize,
        stop_offset: usize,
    }
    impl Executable {
        fn new() -> Self {
            unsafe {
                use windows_sys::Win32::System::{
                    Diagnostics::Debug::FlushInstructionCache, Memory::*,
                    Threading::GetCurrentProcess,
                };
                let code = machine_code().unwrap();
                let size = code.bytes.len().next_multiple_of(4096);
                let pointer = VirtualAlloc(
                    std::ptr::null(),
                    size,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                );
                assert!(!pointer.is_null());
                std::ptr::copy_nonoverlapping(
                    code.bytes.as_ptr(),
                    pointer as *mut u8,
                    code.bytes.len(),
                );
                let mut old = 0;
                assert_ne!(
                    VirtualProtect(pointer, size, PAGE_EXECUTE_READ, &mut old),
                    0
                );
                assert_ne!(
                    FlushInstructionCache(GetCurrentProcess(), pointer, code.bytes.len()),
                    0
                );
                Self {
                    pointer: pointer as usize,
                    stop_offset: code.stop_offset,
                }
            }
        }
        fn event(&self, state: &State, event: &Event) {
            unsafe {
                let call: unsafe extern "C" fn(
                    *const Event,
                    *const std::ffi::c_void,
                    *const State,
                ) = std::mem::transmute(self.pointer);
                call(event, std::ptr::null(), state);
            }
        }
        fn stop(&self, budget: &Budget) {
            unsafe {
                let call: unsafe extern "C" fn(*const Budget) -> u32 =
                    std::mem::transmute(self.pointer + self.stop_offset);
                call(budget);
            }
        }
    }
    impl Drop for Executable {
        fn drop(&mut self) {
            unsafe {
                windows_sys::Win32::System::Memory::VirtualFree(
                    self.pointer as *mut _,
                    0,
                    windows_sys::Win32::System::Memory::MEM_RELEASE,
                );
            }
        }
    }
    #[test]
    fn generated_sink_accounts_scope_overflow_wrap_and_stop() {
        let code = Executable::new();
        let budget = Budget::new(100000);
        let mut ring = vec![Record::default(); 256];
        let state = State::new(&budget, ring.as_mut_ptr(), 256, 0x1000, 0x2000).unwrap();
        code.event(
            &state,
            &Event {
                kind: 1,
                padding: 0,
                location: 0x3000,
                target: 0x1200,
                depth: -2,
                reserved: 0,
            },
        );
        code.event(
            &state,
            &Event {
                kind: 4,
                padding: 0,
                location: 0x1100,
                target: 0,
                depth: 0,
                reserved: 0,
            },
        );
        code.event(
            &state,
            &Event {
                kind: 4,
                padding: 0,
                location: 0x3000,
                target: 0,
                depth: 0,
                reserved: 0,
            },
        );
        assert_eq!(state.head.load(Ordering::Acquire), 2);
        assert_eq!(state.ignored.load(Ordering::Acquire), 1);
        assert_eq!(ring[0].depth, -2);
        assert_eq!(ring[0].target, 0x1200);
        assert_eq!(ring[1].sequence, 2);
        for _ in 0..261 {
            code.event(
                &state,
                &Event {
                    kind: 8,
                    padding: 0,
                    location: 0x1100,
                    target: 0x1200,
                    depth: 0,
                    reserved: 0,
                },
            );
        }
        assert_eq!(state.head.load(Ordering::Acquire), 256);
        assert_eq!(state.overflow.load(Ordering::Acquire), 7);
        assert_eq!(state.eligible.load(Ordering::Acquire), 263);
        assert_eq!(budget.admitted.load(Ordering::Acquire), 256);
        state.tail.store(256, Ordering::Release);
        code.event(
            &state,
            &Event {
                kind: 2,
                padding: 0,
                location: 0x1100,
                target: 0x4000,
                depth: 3,
                reserved: 0,
            },
        );
        assert_eq!(ring[0].kind, 2);
        assert_eq!(ring[0].sequence, 264);
        assert_eq!(state.head.load(Ordering::Acquire), 257);
        code.stop(&budget);
        code.event(
            &state,
            &Event {
                kind: 4,
                padding: 0,
                location: 0x1100,
                target: 0,
                depth: 0,
                reserved: 0,
            },
        );
        assert_eq!(state.head.load(Ordering::Acquire), 257);
        assert_eq!(state.active.load(Ordering::Acquire), 0);
    }
    #[test]
    fn generated_sink_enforces_shared_limit_across_producers() {
        let code = Arc::new(Executable::new());
        let budget = Arc::new(Budget::new(7777));
        let workers: Vec<_> = (0..8)
            .map(|id| {
                let code = code.clone();
                let budget = budget.clone();
                std::thread::spawn(move || {
                    let mut ring = vec![Record::default(); 2048];
                    let state =
                        State::new(Arc::as_ptr(&budget), ring.as_mut_ptr(), 2048, 0, 0).unwrap();
                    for i in 0..2000 {
                        code.event(
                            &state,
                            &Event {
                                kind: 4,
                                padding: 0,
                                location: 0x1000 + id * 0x100 + i,
                                target: 0,
                                depth: 0,
                                reserved: 0,
                            },
                        );
                    }
                    (state, ring)
                })
            })
            .collect();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        code.stop(&budget);
        assert_eq!(budget.admitted.load(Ordering::Acquire), 7777);
        assert_eq!(
            results
                .iter()
                .map(|(s, _)| s.head.load(Ordering::Acquire))
                .sum::<u64>(),
            7777
        );
        assert!(
            results
                .iter()
                .all(|(s, _)| s.active.load(Ordering::Acquire) == 0
                    && s.overflow.load(Ordering::Acquire) == 0
                    && s.reentrant.load(Ordering::Acquire) == 0)
        );
    }
}
