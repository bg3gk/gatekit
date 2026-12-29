use super::*;
static EXPECT: AtomicUsize = AtomicUsize::new(0);
static FORWARDED: AtomicU64 = AtomicU64::new(0);
unsafe extern "system" fn forward(_: usize) -> u8 {
    FORWARDED.fetch_add(1, Relaxed);
    1
}
#[inline(never)]
unsafe extern "system" fn trace(_: usize) -> u8 {
    let mut frames = [null_mut(); 2];
    let n = unsafe { RtlCaptureStackBackTrace(0, 2, frames.as_mut_ptr(), null_mut()) };
    if n == 2 {
        EXPECT.store(frames[1] as usize, Release);
    }
    1
}
#[inline(never)]
fn visit(f: Original, object: usize) -> u8 {
    std::hint::black_box(unsafe { std::hint::black_box(f)(object) })
}
#[test]
fn exact_site_only() {
    const OWNER: u64 = 0x1c0000100000086;
    const ENTITY: u64 = 0x1c0000100002fa5;
    const STATUS: u64 = 0xe400002000000b0;
    const ID: u32 = 0x1e3001b0;
    assert!(unsafe { install(0, false) }.is_err());
    let table = Box::leak(Box::new([const { AtomicUsize::new(0) }; 27]));
    let address = table.as_ptr() as usize;
    let mut row = [0u8; 0x98];
    row[..8].copy_from_slice(&address.to_le_bytes());
    row[0x50..0x54].copy_from_slice(&ID.to_le_bytes());
    row[0x80..0x88].copy_from_slice(&STATUS.to_le_bytes());
    row[0x88..0x90].copy_from_slice(&ENTITY.to_le_bytes());
    row[0x90..].copy_from_slice(&OWNER.to_le_bytes());
    let ptr = row.as_ptr() as usize;
    visit(trace, ptr);
    let site = EXPECT.load(Acquire);
    assert_ne!(site, 0);
    HOOK.set(Hook {
        table: address,
        original: forward,
        return_pc: site,
        callback_range: callback_range().unwrap(),
    })
    .ok()
    .unwrap();
    let slot = HOOK.get().unwrap().slot();
    slot.store(predicate as *const () as usize, Release);
    ACTIVE.store(true, Release);
    assert!(prepare(ID, 0).is_err());
    assert!(prepare(ID, OWNER).is_ok());
    assert_eq!(visit(predicate, ptr), 1);
    assert_eq!(uncovered(), 1);
    assert!(arm(ID, OWNER, 0).is_err());
    assert!(arm(ID + 1, OWNER, ENTITY).is_err());
    assert!(arm(ID, OWNER + 1, ENTITY).is_err());
    assert!(arm(ID, OWNER, STATUS).is_ok());
    assert_eq!(visit(predicate, ptr), 1);
    assert_eq!(uncovered(), 2);
    disarm();
    arm(ID, OWNER, ENTITY).unwrap();
    assert!(arm(ID, OWNER, ENTITY + 1).is_err());
    assert_eq!(unsafe { predicate(ptr) }, 1);
    assert_eq!(counts(), (3, 1, 0));
    assert_eq!(visit(predicate, ptr), 0);
    assert_eq!(counts(), (4, 2, 1));
    for off in [0, 0x50, 0x88, 0x90] {
        row[off] ^= 1;
        std::hint::black_box(&row);
        assert_eq!(visit(predicate, ptr), 1);
        row[off] ^= 1;
        std::hint::black_box(&row);
    }
    assert_eq!(uncovered(), 3);
    assert_eq!(unknown(), 0);
    assert_eq!(visit(predicate, 0), 1);
    assert_eq!(unknown(), 1);
    disarm();
    assert_eq!(visit(predicate, ptr), 1);
    assert_eq!(uncovered(), 4);
    uninstall().unwrap();
    assert_eq!(slot.load(Acquire), forward as *const () as usize);
    assert_eq!(visit(predicate, ptr), 1);
    assert!(arm(ID, OWNER, ENTITY).is_err());
    slot.store(7, Release);
    assert!(uninstall().is_err());
    assert_eq!(slot.load(Acquire), 7);
    assert_eq!(counts(), (11, 2, 1));
    assert_eq!(FORWARDED.load(Acquire), 11);
}
