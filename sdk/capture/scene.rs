//! BG3's scene LUT and final Combine pass share a renderer, but run on
//! different views. Qualify the single-scene layout used by native captures.
use windows_sys::Win32::System::{
    Diagnostics::Debug::ReadProcessMemory, Threading::GetCurrentProcess,
};

#[derive(Clone, Copy)]
pub struct Tables {
    settings: usize,
    post: usize,
    combine: usize,
    tone: usize,
    lut: usize,
}

pub const DX: Tables = Tables {
    settings: 0x604ba50,
    post: 0x58a21b8,
    combine: 0x58c80c8,
    tone: 0x58d6fd0,
    lut: 0x58d5c08,
};

pub const VK: Tables = Tables {
    settings: 0x62d51c0,
    post: 0x58b6d68,
    combine: 0x58dcb80,
    tone: 0x5b6bd78,
    lut: 0x5b6a910,
};

// Bound each read of the private layout. A successful probe does not
// extend any pointer's lifetime beyond this synchronous engine call.
pub fn bytes<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut out = [0; N];
    let mut copied = 0;
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as _,
            out.as_mut_ptr().cast(),
            N,
            &mut copied,
        )
    };
    (ok != 0 && copied == N).then_some(out)
}

pub fn dword(address: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes(address)?))
}
pub fn word(address: usize) -> Option<usize> {
    Some(usize::from_le_bytes(bytes(address)?))
}
pub fn ptr(address: usize) -> Option<usize> {
    word(address).filter(|p| (0x10000..0x800000000000).contains(p) && p % 8 == 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Signal {
    scene: usize,
    output: usize,
    tone: usize,
    lut: usize,
    combine: usize,
    binding: usize,
    mode: u32,
}

// BG3 pointer array, capacity, count. Reject missing or ambiguous passes.
fn unique(list: usize, table: usize) -> Option<usize> {
    let count = dword(list + 12)?;
    if count > dword(list + 8)? || count > 64 {
        return None;
    }
    let data = ptr(list)?;
    let mut found = None;
    for i in 0..count {
        let node = ptr(data + i as usize * 8)?;
        if ptr(node)? == table && found.replace(node).is_some() {
            return None;
        }
    }
    found
}

/// BG3 temporary packed targets store red in the low bits.
pub const RGB10A2: u8 = 13;

/// A native capture requires this precise channel order even though
/// presentation can independently decode the reverse order.
pub fn compatible_vulkan(format: u32, space: u32) -> bool {
    use crate::surface::Format;
    Format::vulkan(format.into(), space.into()) == Some(Format::Rgb10Pq)
}

/// Recheck the engine flags after native buffer acquisition.
pub fn active(renderer: usize) -> bool {
    bytes(renderer + crate::surface::HDR_FLAGS).is_some_and(crate::surface::hdr_active)
}

/// Only for the verified Steam 27290467 image during the synchronous
/// capture command. Recheck the request, device and surface independently.
pub fn current(renderer: usize, base: usize, tables: Tables) -> Option<Signal> {
    let mode = dword(ptr(base + tables.settings)? + 0x70)?;
    inspect(renderer, base, mode, tables)
}

fn inspect(renderer: usize, base: usize, mode: u32, tables: Tables) -> Option<Signal> {
    // The first flag selects the HDR
    // Combine pipeline. Also require a compatible surface configuration.
    if !active(renderer)
        || !matches!(mode, 10 | 20)
        || dword(renderer + 0x42ec)? != 2
        || dword(renderer + 0x42e8)? < 2
    {
        return None;
    }
    let views = ptr(renderer + 0x42e0)?;
    let scene = ptr(views)?;
    let output = ptr(views + 8)?;
    for view in [scene, output] {
        if bytes(view + 0x2158)? != [1] || ptr(view + 0x10)? != renderer {
            return None;
        }
    }
    let post = unique(scene + 0x28, base + tables.post)?;
    let combine = unique(output + 0x28, base + tables.combine)?;
    let tone = unique(post + 0x2150, base + tables.tone)?;
    let lut = ptr(tone + 0x78)?;
    // The cached display LUT carries cb0[6].z, the PQ/BT.2020 selector
    // for both ACESv1 and ZCAM. A pending refresh cannot certify pixels.
    if scene == output
        || ptr(post + 8)? != scene
        || ptr(combine + 8)? != output
        || ptr(tone + 8)? != scene
        || ptr(tone + 0x30)? != post
        || ptr(lut)? != base + tables.lut
        || ptr(lut + 8)? != scene
        || ptr(lut + 0x30)? != post
    {
        return None;
    }
    let binding = ptr(lut + 0x148)?;
    let signal = Signal {
        scene,
        output,
        tone,
        lut,
        combine,
        binding,
        mode,
    };
    signal.bound().then_some(signal)
}

impl Signal {
    pub fn bound(&self) -> bool {
        ptr(self.lut + 0x148) == Some(self.binding)
            && dword(self.lut + 0x150) == Some(self.mode)
            && dword(self.lut + 0x140) == Some(1)
            && bytes(self.lut + 0x154) == Some([0, 0])
    }
}

#[cfg(feature = "fixtures")]
pub fn fixture() -> Signal {
    static LUT: [usize; 0x158 / 8] = {
        let mut lut = [0; 0x158 / 8];
        lut[0x140 / 8] = 1;
        lut[0x148 / 8] = 0x123400;
        lut[0x150 / 8] = 20;
        lut
    };
    Signal {
        scene: 1,
        output: 2,
        tone: 3,
        lut: LUT.as_ptr() as usize,
        combine: 5,
        binding: 0x123400,
        mode: 20,
    }
}

#[test]
fn only_the_matching_clean_display_lut_and_compositor_qualify() {
    fn address(words: &[usize]) -> usize {
        words.as_ptr() as usize
    }
    fn list(object: &mut [usize], offset: usize, items: &[usize]) {
        object[offset / 8] = address(items);
        object[offset / 8 + 1] = items.len() * 0x100000001;
    }

    const BASE: usize = 0x140000000;
    for tables in [DX, VK] {
        let current = |r, base, mode| inspect(r, base, mode, tables);
        let mut renderer = vec![0; 0x4400 / 8];
        let r = address(&renderer);
        let mut scene = vec![0; 0x2160 / 8];
        let mut output = scene.clone();
        for view in [&mut scene, &mut output] {
            view[0x10 / 8] = r;
            view[0x2158 / 8] = 1;
        }
        let views = [address(&scene), address(&output)];
        list(&mut renderer, 0x42e0, &views);
        let mut post = vec![0; 0x2160 / 8];
        post[0] = BASE + tables.post;
        post[1] = views[0];
        let mut combine = [BASE + tables.combine, views[1]];
        let passes = [address(&post)];
        let last = [address(&combine)];
        list(&mut scene, 0x28, &passes);
        list(&mut output, 0x28, &last);
        let mut lut = [0; 0x158 / 8];
        lut[0] = BASE + tables.lut;
        lut[1] = views[0];
        lut[0x30 / 8] = passes[0];
        lut[0x148 / 8] = 0x123400;
        lut[0x150 / 8] = 20;
        let mut tone = [0; 0x80 / 8];
        tone[0] = BASE + tables.tone;
        tone[1] = views[0];
        tone[0x30 / 8] = passes[0];
        tone[0x78 / 8] = address(&lut);
        let stages = [address(&tone)];
        list(&mut post, 0x2150, &stages);

        // Ten-bit SDR, including a failed enable. The previous HDR10 metadata
        // can survive either transition, as can the previous LUT.
        renderer[0x43c0 / 8] = usize::MAX;
        renderer[0x40 / 8] = 1 << 48;
        assert!(current(r, BASE, 20).is_none());
        lut[0x140 / 8] = 1;
        assert!(current(r, BASE, 20).is_none());
        renderer[0x40 / 8] |= 1 << 40;
        let before = current(r, BASE, 20).unwrap();
        lut[0x148 / 8] = 0;
        assert!(current(r, BASE, 20).is_none());
        lut[0x148 / 8] = 0x123408;
        assert!(!before.bound());
        assert!(current(r, BASE, 20).unwrap() != before);
        lut[0x148 / 8] = 0x123400;
        assert!(current(r, BASE, 10).is_none());
        assert!(current(r, BASE, 21).is_none());
        lut[0x140 / 8] = 0;
        assert!(current(r, BASE, 20).is_none());
        lut[0x140 / 8] = 1;
        lut[0x150 / 8] |= 1 << 32;
        assert!(current(r, BASE, 20).is_none());
        lut[0x150 / 8] = 10;
        assert!(current(r, BASE, 10).unwrap() != before);
        lut[1] = views[1];
        assert!(current(r, BASE, 10).is_none());
        lut[1] = views[0];
        combine[0] += 8;
        assert!(current(r, BASE, 10).is_none());
        combine[0] -= 8;
        assert!(current(r, BASE, 10).is_some());
        output[0x10 / 8] = r + 8;
        assert!(current(r, BASE, 10).is_none());
        output[0x10 / 8] = r;
        let duplicates = [stages[0], stages[0]];
        list(&mut post, 0x2150, &duplicates);
        assert!(current(r, BASE, 10).is_none());
        std::hint::black_box((&combine, &lut));
    }
}
