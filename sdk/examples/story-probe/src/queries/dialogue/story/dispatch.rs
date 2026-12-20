//! Private two-speaker experiment. The caller owns the one-shot gate and
//! verifies the campaign, actors, inventory and scene before requesting it.
//! The story result is independent of subsequent dialog and camera events.
use super::*;
use crate::{
    actors::VOLO,
    dialogs::{ORDINARY, SURGERY},
    queries::{Arguments, DECLINED, Input, Local, Methods, Node, Probe, Result, guid, inventory},
};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};

type Dispatch = unsafe extern "system" fn(usize, *mut Node) -> u8;
const ENTRY: usize = 0x543b0;
const COUNTER: usize = 0x91408;

fn code(m: &impl Memory, base: usize) -> Option<()> {
    // PE runtime function extents in the pinned Osiris image. Check the
    // loaded bodies as well as the file pin and both live dispatch slots.
    let entry = m.read::<541>(base.checked_add(ENTRY)?)?;
    let apply = m.read::<403>(base.checked_add(0x58140)?)?;
    (format!("{:x}", Sha256::digest(entry))
        == "a1734c38d151990e86934ea9a9d082167c12ed4a72cd9d8a22e9b9a362d59c73"
        && format!("{:x}", Sha256::digest(apply))
            == "ecb23a11327301f2ccd703f0390dd85d8402bb3aae61375e9f87fe2934fbcf41"
        && size(m, base, 0x789b8 + 0x18)? == base.checked_add(0xbfe0)?)
    .then_some(())
}

#[derive(Debug, Eq, PartialEq)]
struct Pair {
    target: Route,
    definition: Route,
    counter: u32,
}

fn resolve(m: &impl Memory, base: usize) -> Option<Pair> {
    let (target, true) = query(m, base, NAME, &mut Value::Null)? else {
        return None;
    };
    let (definition, true) = query(m, base, DEFINITION, &mut Value::Null)? else {
        return None;
    };
    if target.database != definition.database
        || target.nodes != definition.nodes
        || target.id == definition.id
        || target.node == definition.node
        || target.function == definition.function
    {
        return None;
    }
    Some(Pair {
        target,
        definition,
        counter: m.word(base, COUNTER)?,
    })
}

fn dispatch(
    m: &impl Memory,
    base: usize,
    before: &Pair,
    current: impl Fn() -> Result<()>,
    invoke: impl FnOnce(usize) -> u8,
) -> Result<u8> {
    let verify = || {
        current()?;
        if resolve(m, base).as_ref() != Some(before) {
            return Err("story query route or counter changed");
        }
        Ok(())
    };
    verify()?;
    let accepted = invoke(before.target.node);
    // The method restores its own success counter. Failure to observe the
    // original pair and counter after a call makes the outcome uncertain.
    verify()?;
    Ok(accepted)
}

pub(in crate::queries) fn request(
    probe: &Probe,
    methods: &Methods,
    hero: &CStr,
    operation: bool,
    current: impl Fn() -> Result<()>,
) -> Result<bool> {
    current()?;
    let config: Value = serde_json::from_slice(inventory::EXPERIMENT)
        .map_err(|_| "invalid inventory experiment")?;
    if config["host"] != guid(hero)? {
        return Err("unexpected story player");
    }
    let base = probe.session.osiris;
    let pair = resolve(&Local, base).ok_or("unverified story query")?;
    let scene = CString::new(if operation { SURGERY } else { ORDINARY })
        .map_err(|_| "invalid story resource")?;
    let speaker = CString::new(VOLO).map_err(|_| "invalid story speaker")?;
    let inputs = [
        Input::Text(&scene),
        Input::Text(&speaker),
        Input::Text(hero),
    ];
    let mut args = Arguments::new(methods);
    let result = args.dispatch(&[11, 5, 5], &inputs, |head| {
        code(&Local, base).ok_or("unexpected story method")?;
        dispatch(&Local, base, &pair, current, |node| {
            // Osiris+54975 passes the query node in RCX and the input list
            // in RDX. The method consumes the arguments synchronously and
            // returns its Boolean in AL. Neither argument crosses a thread.
            let call: Dispatch = unsafe { std::mem::transmute(base + ENTRY) };
            unsafe { call(node, head) }
        })
    });
    match result {
        Ok(_) => Ok(true),
        Err(DECLINED) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{BASE, with_definition};
    use super::*;
    use std::cell::Cell;

    #[test]
    fn request_uses_the_query_node_and_reports_the_effect_separately() {
        let memory = with_definition();
        let pair = resolve(&memory, BASE).unwrap();
        let checks = Cell::new(0);
        let current = || {
            checks.set(checks.get() + 1);
            Ok(())
        };
        for result in [0, 1] {
            let call = dispatch(&memory, BASE, &pair, current, |node| {
                assert_eq!(node, 0x4a00);
                assert_ne!(node, pair.definition.node);
                result
            });
            assert_eq!(call, Ok(result));
        }
        assert_eq!(checks.get(), 4);
        assert!(code(&memory, BASE).is_none());
    }

    #[test]
    fn replaced_even_if_the_new_node_has_identical_metadata() {
        let mut memory = with_definition();
        let first = resolve(&memory, BASE).unwrap();
        memory.ptr(0x5b00, BASE + 0x789b8);
        memory.ptr(0x5b08, 2);
        memory.ptr(0x5b10, 0x5400);
        memory.ptr(0x4928, 0x5b00);
        assert_ne!(resolve(&memory, BASE).unwrap(), first);
        let rejected = |_: usize| panic!("called a stale route");
        assert!(dispatch(&memory, BASE, &first, || Ok(()), rejected).is_err());
        memory.ptr(0x4928, 0x5a00);
        memory.ptr(BASE + COUNTER, 17);
        assert!(dispatch(&memory, BASE, &first, || Ok(()), rejected).is_err());
        memory.ptr(BASE + COUNTER, 0);
        assert!(dispatch(&memory, BASE, &first, || Err("expired"), rejected).is_err());
    }

    #[test]
    fn expired_session_after_invocation_does_not_confirm_success() {
        let memory = with_definition();
        let pair = resolve(&memory, BASE).unwrap();
        let called = Cell::new(false);
        let outcome = dispatch(
            &memory,
            BASE,
            &pair,
            || if called.get() { Err("expired") } else { Ok(()) },
            |_| {
                called.set(true);
                1
            },
        );
        assert!(called.get());
        assert_eq!(outcome, Err("expired"));
    }

    #[test]
    #[ignore = "requires the matching Osiris.dll in BG3_BIN"]
    fn pinned_story_image_matches_both_query_methods() {
        const PREFERRED: usize = 0x180000000;
        struct Disk(Vec<u8>);
        impl Memory for Disk {
            fn copy(&self, address: usize, out: &mut [u8]) -> bool {
                // Only the two immutable sections of this exact image.
                let rva = address - PREFERRED;
                let raw = match rva {
                    0x1000..0x69200 => rva - 0x1000 + 0x400,
                    0x6a000..0x87200 => rva - 0x6a000 + 0x68600,
                    _ => return false,
                };
                out.copy_from_slice(&self.0[raw..raw + out.len()]);
                true
            }
        }
        let folder = std::env::var_os("BG3_BIN").unwrap();
        let path = std::path::PathBuf::from(folder).join("Osiris.dll");
        let mut disk = Disk(std::fs::read(path).unwrap());
        assert_eq!(
            format!("{:x}", Sha256::digest(&disk.0)),
            crate::identity::OSIRIS
        );
        assert_eq!(
            disk.pointer(PREFERRED, 0x78470 + 0xb8),
            Some(PREFERRED + ENTRY)
        );
        assert_eq!(
            disk.pointer(PREFERRED, 0x789b8 + 0x50),
            Some(PREFERRED + 0x58140)
        );
        assert_eq!(code(&disk, PREFERRED), Some(()));
        for rva in [ENTRY, 0x54543, 0x54550, 0x58140] {
            let raw = rva - 0xc00;
            disk.0[raw] ^= 1;
            assert_eq!(code(&disk, PREFERRED), None);
            disk.0[raw] ^= 1;
        }
    }
}
