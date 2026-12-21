//! GateKit's Windows x64 client for a pinned DynamoRIO runtime.
//! Built directly with rustc as a cdylib. The runtime owns all callback contexts.

#[allow(dead_code)]
mod trace_encoding;

use std::{
    ffi::{CStr, c_char, c_void},
    mem::{size_of, zeroed},
    ptr::{self, null_mut},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
};

use trace_encoding::{BLOCK_BYTES, BLOCK_RECORDS, Record, encode_block};

type Opaque = *mut c_void;
type File = Opaque;
const INVALID: File = usize::MAX as File;
const OPSZ_8: u8 = 6;
const BUF_LEN: usize = BLOCK_RECORDS;
const DEFAULT_RECORDS: u64 = 16 * 1024 * 1024;

static ENABLED: AtomicUsize = AtomicUsize::new(0);
static SWITCHING: AtomicBool = AtomicBool::new(false);
static WINDOW: AtomicU64 = AtomicU64::new(0);
static WRITERS: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicU64 = AtomicU64::new(0);
static RECORD_BUDGET: AtomicU64 = AtomicU64::new(DEFAULT_RECORDS);
static BYTE_BUDGET: AtomicU64 = AtomicU64::new(u64::MAX);
static RESERVED_BYTES: AtomicU64 = AtomicU64::new(0);
static SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
static SAVED: AtomicU64 = AtomicU64::new(0);
static LOSS: AtomicU64 = AtomicU64::new(0);
static LOSS_REASONS: AtomicU64 = AtomicU64::new(0);
static CAPPED: AtomicUsize = AtomicUsize::new(0);
static LOCK: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static HEAD: AtomicPtr<Thread> = AtomicPtr::new(null_mut());
static OUT: AtomicPtr<c_char> = AtomicPtr::new(null_mut());
static PACKED: AtomicBool = AtomicBool::new(false);
static TARGETS: OnceLock<Vec<TraceTarget>> = OnceLock::new();

#[repr(u64)]
enum Loss {
    ThreadCoverage = 1 << 0,
    InstructionDecode = 1 << 1,
    AddressSemantics = 1 << 2,
    ApplicationException = 1 << 3,
    WriteFailure = 1 << 4,
    RecordBudget = 1 << 5,
    CacheFlush = 1 << 6,
    TargetChanged = 1 << 7,
    DiskBudget = 1 << 8,
}

fn report_loss(reason: Loss, count: u64) {
    LOSS_REASONS.fetch_or(reason as u64, SeqCst);
    LOSS.fetch_add(count, SeqCst);
}

struct TraceTarget {
    name: Vec<u8>,
    offset: usize,
    length: Option<usize>,
    start: AtomicUsize,
    end: AtomicUsize,
}

impl TraceTarget {
    fn parse(value: &str) -> Option<Self> {
        let (name, offset, length) = match value.split_once('+') {
            Some((name, range)) => {
                let (offset, length) = range.split_once(':')?;
                let hex =
                    |value: &str| usize::from_str_radix(value.trim_start_matches("0x"), 16).ok();
                let offset = hex(offset)?;
                let length = hex(length)?;
                if length == 0 || offset.checked_add(length).is_none() {
                    return None;
                }
                (name, offset, Some(length))
            }
            None => (value, 0, None),
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return None;
        }
        Some(Self {
            name: name.as_bytes().to_vec(),
            offset,
            length,
            start: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
        })
    }
}

struct Thread {
    next: *mut Thread,
    tid: u32,
    window: u64,
    file: File,
    decoded: Opaque,
    used: usize,
    records: [Record; BUF_LEN],
    packed: [u8; BLOCK_BYTES],
}

#[repr(C)]
struct Context {
    size: usize,
    flags: u32,
    alignment: u32,
    gpr_flags_and_pc: [u64; 18],
    simd_alignment: [u8; 48],
    simd: [u64; 48],
    opmask: [u64; 8],
}

#[repr(C)]
struct ExceptionInfo {
    context: Opaque,
    record: *const ExceptionRecord,
}

#[repr(C)]
struct ExceptionRecord {
    code: u32,
    flags: u32,
    nested: Opaque,
    address: Opaque,
}

#[repr(C)]
struct Module {
    start: usize,
    end: usize,
}

#[repr(C)]
struct Opnd {
    opaque32: u32,
    opaque64: u64,
}

const _: () = {
    assert!(size_of::<Context>() == 656);
    assert!(size_of::<Record>() == 32);
};

#[link(name = "dynamorio")]
unsafe extern "C" {
    fn dr_register_nudge_event(cb: unsafe extern "C" fn(Opaque, u64), id: u32);
    fn dr_register_exit_event(cb: unsafe extern "C" fn());
    fn dr_register_exception_event(cb: unsafe extern "C" fn(Opaque, *const ExceptionInfo) -> bool);
    fn dr_register_module_load_event(cb: unsafe extern "C" fn(Opaque, *const Module, bool));
    fn dr_register_module_unload_event(cb: unsafe extern "C" fn(Opaque, *const Module));
    fn dr_module_preferred_name(module: *const Module) -> *const c_char;
    fn dr_register_bb_event(cb: unsafe extern "C" fn(Opaque, Opaque, Opaque, bool, bool) -> u32);
    fn dr_register_thread_exit_event(cb: unsafe extern "C" fn(Opaque));
    fn dr_get_tls_field(dc: Opaque) -> Opaque;
    fn dr_set_tls_field(dc: Opaque, value: Opaque);
    fn dr_flush_region_ex(
        start: Opaque,
        size: usize,
        done: Option<unsafe extern "C" fn(Opaque)>,
        arg: Opaque,
    ) -> bool;
    fn dr_suspend_all_other_threads_ex(
        contexts: *mut *mut Opaque,
        suspended: *mut u32,
        unsuspended: *mut u32,
        flags: u32,
    ) -> bool;
    fn dr_resume_all_other_threads(contexts: *mut Opaque, suspended: u32) -> bool;
    fn dr_is_thread_native(context: Opaque) -> bool;
    fn dr_retakeover_suspended_native_thread(context: Opaque) -> bool;
    fn dr_get_current_drcontext() -> Opaque;
    fn dr_get_thread_id(dc: Opaque) -> u32;
    fn dr_get_mcontext(dc: Opaque, mc: *mut Context) -> bool;
    fn dr_get_microseconds() -> u64;
    fn dr_global_alloc(size: usize) -> Opaque;
    fn dr_global_free(p: Opaque, size: usize);
    fn dr_open_file(path: *const c_char, flags: u32) -> File;
    fn dr_close_file(file: File);
    fn dr_write_file(file: File, buf: *const c_void, bytes: usize) -> isize;
    fn dr_get_stderr_file() -> File;
    fn dr_fprintf(file: File, format: *const c_char, ...);
    fn dr_snprintf(buffer: *mut c_char, size: usize, format: *const c_char, ...) -> i32;
    fn dr_mutex_create() -> Opaque;
    fn dr_mutex_lock(lock: Opaque);
    fn dr_mutex_unlock(lock: Opaque);
    fn dr_thread_yield();
    fn dr_safe_read(src: *const c_void, size: usize, dest: Opaque, read: *mut usize) -> bool;
    fn dr_insert_clean_call_ex(
        dc: Opaque,
        list: Opaque,
        where_: Opaque,
        cb: Opaque,
        flags: u32,
        n: u32,
        ...
    );
    fn instr_create(dc: Opaque) -> Opaque;
    fn instr_reset(dc: Opaque, instr: Opaque);
    fn instr_destroy(dc: Opaque, instr: Opaque);
    fn instr_is_app(instr: Opaque) -> bool;
    fn instrlist_first_app(list: Opaque) -> Opaque;
    fn instr_get_next_app(instr: Opaque) -> Opaque;
    fn instr_get_app_pc(instr: Opaque) -> Opaque;
    fn instr_length(dc: Opaque, instr: Opaque) -> u32;
    fn instr_reads_memory(instr: Opaque) -> bool;
    fn instr_writes_memory(instr: Opaque) -> bool;
    fn instr_is_rep_string_op(instr: Opaque) -> bool;
    fn instr_is_gather(instr: Opaque) -> bool;
    fn instr_is_scatter(instr: Opaque) -> bool;
    fn instr_compute_address_ex_pos(
        instr: Opaque,
        mc: *mut Context,
        index: u32,
        addr: *mut usize,
        write: *mut bool,
        pos: *mut u32,
    ) -> bool;
    fn instr_get_src(instr: Opaque, pos: u32) -> Opnd;
    fn instr_get_dst(instr: Opaque, pos: u32) -> Opnd;
    fn opnd_get_size(opnd: Opnd) -> u8;
    fn opnd_size_in_bytes(size: u8) -> u32;
    fn opnd_create_immed_int(value: isize, size: u8) -> Opnd;
    fn decode_from_copy(dc: Opaque, copy: *mut u8, pc: Opaque, instr: Opaque) -> Opaque;
}

#[unsafe(no_mangle)]
pub static _USES_DR_VERSION_: i32 = if cfg!(gatekit_dr_1192) { 1192 } else { 1103 };

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dr_client_main(id: u32, argc: i32, argv: *const *const c_char) {
    unsafe {
        if argc < 3 || argc % 2 == 0 || CStr::from_ptr(*argv.add(1)) != c"-outdir" {
            return;
        }
        let mut targets = Vec::new();
        let mut record_limit = None;
        for index in (3..argc as usize).step_by(2) {
            let name = CStr::from_ptr(*argv.add(index));
            let Ok(value) = CStr::from_ptr(*argv.add(index + 1)).to_str() else {
                return;
            };
            match name.to_bytes() {
                b"-max-records" => {
                    let Some(budget) = value.parse::<u64>().ok().filter(|&budget| {
                        (1..=u64::MAX / size_of::<Record>() as u64).contains(&budget)
                    }) else {
                        return;
                    };
                    record_limit = Some(budget);
                }
                b"-max-bytes" => {
                    let Some(budget) = value.parse::<u64>().ok().filter(|&bytes| bytes >= 32)
                    else {
                        return;
                    };
                    BYTE_BUDGET.store(budget, SeqCst);
                }
                b"-encoding" if value == "delta" => PACKED.store(true, SeqCst),
                b"-target" => {
                    let Some(target) = TraceTarget::parse(value) else {
                        return;
                    };
                    targets.push(target);
                }
                _ => return,
            }
        }
        RECORD_BUDGET.store(
            record_limit.unwrap_or_else(|| {
                if BYTE_BUDGET.load(SeqCst) == u64::MAX {
                    DEFAULT_RECORDS
                } else {
                    u64::MAX
                }
            }),
            SeqCst,
        );
        let path = CStr::from_ptr(*argv.add(2)).to_bytes_with_nul();
        if path.len() > 380 {
            return;
        }
        let dest = dr_global_alloc(path.len()).cast::<c_char>();
        ptr::copy_nonoverlapping(path.as_ptr().cast(), dest, path.len());
        OUT.store(dest, SeqCst);
        let scope = if targets.is_empty() {
            c"full"
        } else {
            c"targeted"
        };
        let _ = TARGETS.set(targets);
        LOCK.store(dr_mutex_create(), SeqCst);
        dr_register_thread_exit_event(thread_exit);
        dr_register_bb_event(instrument_block);
        dr_register_nudge_event(nudge, id);
        dr_register_exit_event(process_exit);
        dr_register_exception_event(application_exception);
        dr_register_module_load_event(module_loaded);
        dr_register_module_unload_event(module_unloaded);
        dr_fprintf(
            dr_get_stderr_file(),
            c"gatekit_trace=ready schema=%s scope=%s pid=%u\n".as_ptr(),
            if PACKED.load(SeqCst) {
                c"gatekit-instruction-delta"
            } else {
                c"gatekit-instruction"
            }
            .as_ptr(),
            scope.as_ptr(),
            std::process::id(),
        );
    }
}

unsafe extern "C" fn application_exception(_: Opaque, exception: *const ExceptionInfo) -> bool {
    unsafe {
        let record = &*(*exception).record;
        if matches!(record.code, 0xc0000005 | 0xc0000006 | 0xc000001d) {
            if ENABLED.load(SeqCst) != 0 {
                report_loss(Loss::ApplicationException, 1);
            }
            dr_fprintf(
                dr_get_stderr_file(),
                c"gatekit_exception code=%x pc=%p\n".as_ptr(),
                record.code,
                record.address,
            );
        }
    }
    true
}

unsafe extern "C" fn module_loaded(_: Opaque, module: *const Module, _: bool) {
    unsafe {
        let name = dr_module_preferred_name(module);
        if !name.is_null() {
            let bytes = CStr::from_ptr(name).to_bytes();
            for target in targets()
                .iter()
                .filter(|target| target.name.eq_ignore_ascii_case(bytes))
            {
                let base = (*module).start;
                let limit = (*module).end;
                if let Some(start) = base.checked_add(target.offset) {
                    let end = match target.length {
                        Some(length) => start.checked_add(length).unwrap_or_default(),
                        None => limit,
                    };
                    if start < end && end <= limit {
                        target.start.store(start, SeqCst);
                        target.end.store(end, SeqCst);
                        dr_fprintf(
                            dr_get_stderr_file(),
                            c"gatekit_trace=target name=%s start=%p end=%p\n".as_ptr(),
                            name,
                            start as Opaque,
                            end as Opaque,
                        );
                    }
                }
            }
            dr_fprintf(
                dr_get_stderr_file(),
                c"gatekit_module start=%p end=%p name=%s\n".as_ptr(),
                (*module).start as Opaque,
                (*module).end as Opaque,
                name,
            );
        }
    }
}

unsafe extern "C" fn module_unloaded(_: Opaque, module: *const Module) {
    let name = unsafe { dr_module_preferred_name(module) };
    if name.is_null() {
        return;
    }
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    let base = unsafe { (*module).start };
    for target in targets()
        .iter()
        .filter(|target| target.name.eq_ignore_ascii_case(bytes))
    {
        if base.checked_add(target.offset) == Some(target.start.load(SeqCst)) {
            target.end.store(0, SeqCst);
            if ENABLED.load(SeqCst) != 0 {
                report_loss(Loss::TargetChanged, 1);
            }
        }
    }
}

fn targets() -> &'static [TraceTarget] {
    TARGETS.get().map_or(&[], Vec::as_slice)
}

fn contains_pc(pc: usize) -> bool {
    let targets = targets();
    targets.is_empty()
        || targets
            .iter()
            .any(|target| (target.start.load(SeqCst)..target.end.load(SeqCst)).contains(&pc))
}

unsafe extern "C" fn instrument_block(
    dc: Opaque,
    _: Opaque,
    list: Opaque,
    _: bool,
    _: bool,
) -> u32 {
    if ENABLED.load(SeqCst) == 0 {
        return if cfg!(gatekit_go_native) { 8 } else { 0 };
    }
    unsafe {
        let mut instr = instrlist_first_app(list);
        while !instr.is_null() {
            let next = instr_get_next_app(instr);
            instrument(dc, list, instr);
            instr = next;
        }
    }
    // Retain translations across the complete window, including exceptions.
    1
}

unsafe fn instrument(dc: Opaque, list: Opaque, instr: Opaque) {
    unsafe {
        if !instr_is_app(instr) {
            return;
        }
        let pc = instr_get_app_pc(instr);
        if pc.is_null() || !contains_pc(pc as usize) {
            return;
        }
        let memory = instr_reads_memory(instr) || instr_writes_memory(instr);
        let width = instr_length(dc, instr);
        let describe = (width as isize) | (isize::from(memory) << 8);
        dr_insert_clean_call_ex(
            dc,
            list,
            instr,
            capture as Opaque,
            0x100,
            2,
            opnd_create_immed_int(pc as isize, OPSZ_8),
            opnd_create_immed_int(describe, OPSZ_8),
        );
    }
}

unsafe extern "C" fn thread_init(dc: Opaque) {
    unsafe {
        let state = dr_global_alloc(size_of::<Thread>()).cast::<Thread>();
        if state.is_null() {
            report_loss(Loss::ThreadCoverage, 1);
            return;
        }
        // Zero is valid for the record array and all pointers are set before use.
        ptr::write_bytes(state.cast::<u8>(), 0, size_of::<Thread>());
        (*state).tid = dr_get_thread_id(dc);
        (*state).file = INVALID;
        (*state).decoded = instr_create(dc);
        dr_set_tls_field(dc, state.cast());
        let lock = LOCK.load(SeqCst);
        dr_mutex_lock(lock);
        (*state).next = HEAD.load(SeqCst);
        HEAD.store(state, SeqCst);
        dr_mutex_unlock(lock);
    }
}

unsafe extern "C" fn thread_exit(dc: Opaque) {
    unsafe {
        let state = dr_get_tls_field(dc).cast::<Thread>();
        if state.is_null() {
            return;
        }
        let lock = LOCK.load(SeqCst);
        dr_mutex_lock(lock);
        let mut prior: *mut Thread = null_mut();
        let mut node = HEAD.load(SeqCst);
        while !node.is_null() && node != state {
            prior = node;
            node = (*node).next;
        }
        if prior.is_null() {
            HEAD.store((*state).next, SeqCst);
        } else {
            (*prior).next = (*state).next;
        }
        finish(&mut *state);
        dr_mutex_unlock(lock);
        instr_destroy(dc, (*state).decoded);
        dr_global_free(state.cast(), size_of::<Thread>());
    }
}

unsafe extern "C" fn capture(pc: usize, description: usize) {
    WRITERS.fetch_add(1, SeqCst);
    if ENABLED.load(SeqCst) != 0 && CAPPED.load(SeqCst) == 0 && contains_pc(pc) {
        unsafe { record_instruction(pc, description) };
    }
    WRITERS.fetch_sub(1, SeqCst);
}

unsafe fn record_instruction(pc: usize, description: usize) {
    unsafe {
        let dc = dr_get_current_drcontext();
        let mut state = dr_get_tls_field(dc).cast::<Thread>();
        if state.is_null() {
            thread_init(dc);
            state = dr_get_tls_field(dc).cast::<Thread>();
        }
        if state.is_null() {
            report_loss(Loss::ThreadCoverage, 1);
            return;
        }
        let state = &mut *state;
        state.window = WINDOW.load(SeqCst);
        let width = (description & 255) as u32;
        let time = dr_get_microseconds();
        append(
            state,
            Record {
                pc: pc as u64,
                address: pc as u64,
                utc_us_since_1601: time,
                width,
                kind: 0,
            },
        );
        if description & 256 == 0 {
            return;
        }
        let mut bytes = [0u8; 16];
        if width == 0
            || width > 15
            || !dr_safe_read(
                pc as _,
                width as usize,
                bytes.as_mut_ptr().cast(),
                null_mut(),
            )
        {
            report_loss(Loss::InstructionDecode, 1);
            return;
        }
        instr_reset(dc, state.decoded);
        let instr = state.decoded;
        if decode_from_copy(dc, bytes.as_mut_ptr(), pc as _, instr).is_null() {
            report_loss(Loss::InstructionDecode, 1);
            return;
        }
        if instr_is_gather(instr) || instr_is_scatter(instr) {
            report_loss(Loss::AddressSemantics, 1);
            return;
        }
        let mut mc: Context = zeroed();
        mc.size = size_of::<Context>();
        mc.flags = 3;
        if !dr_get_mcontext(dc, &mut mc) {
            report_loss(Loss::AddressSemantics, 1);
            return;
        }
        let repeat = if instr_is_rep_string_op(instr) {
            // MOVS, STOS, LODS and the I/O string operations repeat for RCX
            // iterations. CMPS and SCAS can end early and require additional
            // instrumentation to determine which iterations actually ran.
            let (prefixes, opcode) = bytes[..width as usize]
                .split_last()
                .map(|(last, rest)| (rest, *last))
                .unwrap();
            if !matches!(opcode, 0xa4 | 0xa5 | 0xaa | 0xab | 0xac | 0xad)
                || prefixes
                    .iter()
                    .any(|byte| matches!(byte, 0x64 | 0x65 | 0x67))
            {
                report_loss(Loss::AddressSemantics, 1);
                return;
            }
            mc.gpr_flags_and_pc[6]
        } else {
            1
        };
        let direction_backward = (mc.gpr_flags_and_pc[16] & (1 << 10)) != 0;
        for index in 0.. {
            let (mut address, mut write, mut pos) = (0, false, 0);
            if !instr_compute_address_ex_pos(
                instr,
                &mut mc,
                index,
                &mut address,
                &mut write,
                &mut pos,
            ) {
                break;
            }
            let operand = if write {
                instr_get_dst(instr, pos)
            } else {
                instr_get_src(instr, pos)
            };
            let width = opnd_size_in_bytes(opnd_get_size(operand));
            if width == 0 {
                report_loss(Loss::AddressSemantics, 1);
            }
            for _ in 0..repeat {
                if CAPPED.load(SeqCst) != 0 {
                    break;
                }
                append(
                    state,
                    Record {
                        pc: pc as u64,
                        address: address as u64,
                        utc_us_since_1601: time,
                        width,
                        kind: 1 + u32::from(write),
                    },
                );
                address = if direction_backward {
                    address.wrapping_sub(width as usize)
                } else {
                    address.wrapping_add(width as usize)
                };
            }
        }
    }
}

fn append(state: &mut Thread, record: Record) {
    state.records[state.used] = record;
    state.used += 1;
    if state.used == BUF_LEN {
        unsafe { flush(state) };
    }
}

unsafe fn flush(state: &mut Thread) {
    unsafe {
        if state.used == 0 {
            return;
        }
        let reservation = COUNT.fetch_add(state.used as u64, SeqCst);
        let available = RECORD_BUDGET.load(SeqCst).saturating_sub(reservation);
        let permitted = (state.used as u64).min(available) as usize;
        if permitted < state.used {
            CAPPED.store(1, SeqCst);
            report_loss(Loss::RecordBudget, (state.used - permitted) as u64);
        }
        let packed = PACKED.load(SeqCst);
        let (allowed, bytes) = reserve_bytes(state, permitted, packed);
        if allowed < permitted {
            CAPPED.store(1, SeqCst);
            report_loss(Loss::DiskBudget, (permitted - allowed) as u64);
        }
        if allowed == 0 {
            state.used = 0;
            return;
        }
        if state.file == INVALID {
            let mut name = [0 as c_char; 512];
            let format = if packed {
                c"%s/window-%llu-thread-%u.gkt"
            } else {
                c"%s/window-%llu-thread-%u.bin"
            };
            dr_snprintf(
                name.as_mut_ptr(),
                name.len(),
                format.as_ptr(),
                OUT.load(SeqCst),
                state.window,
                state.tid,
            );
            state.file = dr_open_file(name.as_ptr(), 2);
        }
        let buffer = if packed {
            state.packed.as_ptr().cast()
        } else {
            state.records.as_ptr().cast()
        };
        let written = if state.file == INVALID {
            0
        } else {
            dr_write_file(state.file, buffer, bytes).max(0) as usize
        };
        let saved = if written == bytes {
            allowed as u64
        } else if packed {
            0
        } else {
            (written / size_of::<Record>()) as u64
        };
        SAVED.fetch_add(saved, SeqCst);
        SAVED_BYTES.fetch_add(written as u64, SeqCst);
        if written != bytes {
            CAPPED.store(1, SeqCst);
            report_loss(Loss::WriteFailure, allowed as u64 - saved);
        }
        state.used = 0;
    }
}

fn reserve_bytes(state: &mut Thread, permitted: usize, packed: bool) -> (usize, usize) {
    if permitted == 0 {
        return (0, 0);
    }
    let limit = BYTE_BUDGET.load(SeqCst);
    let mut reserved = RESERVED_BYTES.load(SeqCst);
    let size = |state: &mut Thread, count| {
        if packed {
            encode_block(&state.records[..count], &mut state.packed).len()
        } else {
            count * size_of::<Record>()
        }
    };
    let mut count = permitted;
    let mut bytes = size(state, count);
    loop {
        let available = limit - reserved;
        if bytes as u64 > available {
            let mut first = 0;
            let mut last = count;
            while first + 1 < last {
                let next = first + (last - first) / 2;
                if size(state, next) as u64 <= available {
                    first = next;
                } else {
                    last = next;
                }
            }
            if first == 0 {
                return (0, 0);
            }
            count = first;
            bytes = size(state, count);
        }
        match RESERVED_BYTES.compare_exchange(reserved, reserved + bytes as u64, SeqCst, SeqCst) {
            Ok(_) => return (count, bytes),
            Err(current) => reserved = current,
        }
    }
}

unsafe fn finish(state: &mut Thread) {
    unsafe {
        flush(state);
        if state.file != INVALID {
            dr_close_file(state.file);
            state.file = INVALID;
        }
    }
}

unsafe extern "C" fn nudge(_: Opaque, action: u64) {
    if SWITCHING.swap(true, SeqCst) {
        return;
    }
    unsafe {
        let window = WINDOW.load(SeqCst);
        if action == 1 && ENABLED.load(SeqCst) == 0 {
            if targets().iter().any(|target| target.end.load(SeqCst) == 0) {
                dr_fprintf(
                    dr_get_stderr_file(),
                    c"gatekit_trace=failed operation=unresolved-target\n".as_ptr(),
                );
                SWITCHING.store(false, SeqCst);
                return;
            }
            COUNT.store(0, SeqCst);
            SAVED.store(0, SeqCst);
            RESERVED_BYTES.store(0, SeqCst);
            SAVED_BYTES.store(0, SeqCst);
            LOSS.store(0, SeqCst);
            LOSS_REASONS.store(0, SeqCst);
            CAPPED.store(0, SeqCst);
            // A nudge callback may flush the universal region with no locks held.
            // The completion callback runs before suspended threads are resumed.
            if cfg!(gatekit_go_native) {
                start_from_native();
            } else if !dr_flush_region_ex(null_mut(), usize::MAX, Some(start_committed), null_mut())
            {
                dr_fprintf(
                    dr_get_stderr_file(),
                    c"gatekit_trace=failed operation=flush-start\n".as_ptr(),
                );
            }
        } else if action == 2 && ENABLED.swap(0, SeqCst) != 0 {
            let stamp = dr_get_microseconds();
            if !dr_flush_region_ex(null_mut(), usize::MAX, None, null_mut()) {
                report_loss(Loss::CacheFlush, 1);
            }
            while WRITERS.load(SeqCst) != 0 {
                dr_thread_yield();
            }
            let lock = LOCK.load(SeqCst);
            dr_mutex_lock(lock);
            let mut state = HEAD.load(SeqCst);
            while !state.is_null() {
                finish(&mut *state);
                state = (*state).next;
            }
            WINDOW.store(window + 1, SeqCst);
            dr_fprintf(dr_get_stderr_file(), c"gatekit_trace=stopped window=%llu timestamp=%llu records=%llu bytes=%llu loss=%llu reasons=%llx capped=%u\n".as_ptr(),
                window, stamp, SAVED.load(SeqCst), SAVED_BYTES.load(SeqCst), LOSS.load(SeqCst), LOSS_REASONS.load(SeqCst), CAPPED.load(SeqCst) as u32);
            dr_mutex_unlock(lock);
        }
    }
    SWITCHING.store(false, SeqCst);
}

unsafe fn start_from_native() {
    unsafe {
        let mut contexts = null_mut();
        let mut suspended = 0;
        let mut unsuspended = 0;
        let all =
            dr_suspend_all_other_threads_ex(&mut contexts, &mut suspended, &mut unsuspended, 1);
        if !all {
            report_loss(Loss::ThreadCoverage, u64::from(unsuspended.max(1)));
        }
        for index in 0..suspended {
            let context = *contexts.add(index as usize);
            if dr_is_thread_native(context) && !dr_retakeover_suspended_native_thread(context) {
                report_loss(Loss::ThreadCoverage, 1);
            }
        }
        start_committed(null_mut());
        if !dr_resume_all_other_threads(contexts, suspended) {
            report_loss(Loss::ThreadCoverage, 1);
        }
    }
}

unsafe extern "C" fn start_committed(_: Opaque) {
    unsafe {
        let stamp = dr_get_microseconds();
        ENABLED.store(1, SeqCst);
        dr_fprintf(
            dr_get_stderr_file(),
            c"gatekit_trace=started window=%llu timestamp=%llu\n".as_ptr(),
            WINDOW.load(SeqCst),
            stamp,
        );
    }
}

unsafe extern "C" fn process_exit() {
    if ENABLED.swap(0, SeqCst) != 0 {
        unsafe {
            dr_fprintf(
                dr_get_stderr_file(),
                c"gatekit_trace=aborted window=%llu\n".as_ptr(),
                WINDOW.load(SeqCst),
            )
        };
    }
}
