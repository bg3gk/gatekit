use super::*;
use std::collections::HashMap;

#[test]
#[ignore = "requires GATEKIT_ORIGINAL_BIN with the exact Steam 27290467 game images"]
fn verified_health_dispatch_slots() -> gatekit_tadpole::Result<()> {
    use gatekit_tadpole::file::PeFile;
    use std::{env, path::PathBuf};

    let bin = PathBuf::from(env::var_os("GATEKIT_ORIGINAL_BIN").expect("Set GATEKIT_ORIGINAL_BIN"));
    assert!(bin.is_absolute());
    let stock = gatekit_game::installation::stock_images();
    for (name, layout) in [("bg3.exe", VULKAN), ("bg3_dx11.exe", DX11)] {
        let mut file = PeFile::open(&bin.join(name))?;
        let digest = file.sha256()?;
        assert_eq!(digest, stock[name]);
        let image = fields(layout).unwrap();
        let base = file.info.image_base;
        for tracker in image.trackers {
            for (offset, target, code) in [
                (0x10, image.fire, FIRE_CODE),
                (0x18, image.remove, REMOVE_CODE),
            ] {
                let slot = file.read_rva((tracker + offset) as u64, 8)?;
                assert_eq!(slot, (base + target as u64).to_le_bytes());
                assert_eq!(file.read_rva(target as u64, code.len())?, code);
            }
        }
    }
    Ok(())
}

struct Memory(HashMap<u64, Vec<u8>>);
impl Source for Memory {
    fn read(&self, at: u64, len: usize) -> client::Result<Vec<u8>> {
        let data = self.0.get(&at).ok_or("missing address")?;
        assert_eq!(len, data.len());
        Ok(data.clone())
    }
}

#[test]
fn admission_requires_the_same_world_and_both_live_trackers() {
    for image in [VULKAN, DX11] {
        let f = fields(image).unwrap();
        let base = 0x140000000u64;
        let ptr = |p: u64| p.to_le_bytes().to_vec();
        let mut m = Memory(HashMap::from([
            (0x10098, ptr(0x20000)),
            (0x20480, ptr(0x30000)),
            (0x20490, ptr(0x20000)),
            (base + f.index as u64, 91u32.to_le_bytes().to_vec()),
            (base + f.current_offset as u64, vec![0; 4]),
            (0x20518, ptr(0x40000)),
            (0x4000b, vec![8]),
            (0x20528, [ptr(0x50000), ptr((582 << 32) | 582)].concat()),
            (0x50000 + 91 * 8, ptr(0x60000)),
            (0x60000, ptr(base + f.deserializer as u64)),
            (0x60008, vec![0x2f]),
            (0x60018, ptr(0x70000)),
            (0x70000, ptr(0x80000)),
            (0x70008, ptr(0x90000)),
            (0x80000, ptr(base + f.trackers[0] as u64)),
            (0x90000, ptr(base + f.trackers[1] as u64)),
        ]));
        assert!(validate(&m, base, 0x10000, 0x30000, f).is_ok());
        assert!(validate(&m, base, 0x10000, 0x30008, f).is_err());
        m.0.insert(0x90000, ptr(base + f.trackers[0] as u64));
        assert!(validate(&m, base, 0x10000, 0x30000, f).is_err());
        m.0.insert(0x90000, ptr(base + f.trackers[1] as u64));
        m.0.insert(0x60008, vec![1]);
        assert!(validate(&m, base, 0x10000, 0x30000, f).is_err());
    }
}

#[test]
fn capture_preserves_full_keys_and_reports_gaps() {
    let mut delivered = Vec::new();
    let mut run = |count: u32, readable: usize| {
        capture(
            0x10000,
            |at, dst| {
                if at == 0x10040 {
                    dst[..8].copy_from_slice(&0x20000u64.to_le_bytes());
                    dst[8..12].copy_from_slice(&count.to_le_bytes());
                    dst[12..].copy_from_slice(&count.to_le_bytes());
                    return true;
                }
                let first = (at - 0x20000) / 8;
                if first + dst.len() / 8 > readable {
                    return false;
                }
                for (i, entry) in dst.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    *entry = (0x0200_0001_0000_0000 + (first + i) as u64).to_le_bytes();
                }
                true
            },
            |h| delivered.push(h),
        )
    };
    assert_eq!(run(0, 0), Some(0));
    assert_eq!(run(4097, 4097), None);
    assert_eq!(run(65, 65), Some(65));
    assert_eq!(run(1, 0), None);
    assert_eq!(delivered.len(), 65);
    assert_eq!(delivered[64], 0x0200_0001_0000_0040);
}
