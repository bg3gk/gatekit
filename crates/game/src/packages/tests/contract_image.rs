//! A metadata-only PE image. There is no executable plug-in implementation.
pub(crate) fn dll() -> Vec<u8> {
    let mut image = vec![0; 0x400];
    image[..2].copy_from_slice(b"MZ");
    image[0x80..0x84].copy_from_slice(b"PE\0\0");
    image[0x240..0x252].copy_from_slice(b"GateKitPluginInit\0");
    for (offset, value) in [
        (0x84, 0x8664u16),
        (0x86, 1),
        (0x94, 0xf0),
        (0x96, 0x2022),
        (0x98, 0x20b),
    ] {
        image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    for (offset, value) in [
        (0x3c, 0x80u32),
        (0xd0, 0x2000),
        (0xd4, 0x200),
        (0x104, 1),
        (0x108, 0x1000),
        (0x10c, 0x80),
        (0x190, 0x200),
        (0x194, 0x1000),
        (0x198, 0x200),
        (0x19c, 0x200),
        (0x1ac, 0x60000020),
        (0x210, 1),
        (0x214, 1),
        (0x218, 1),
        (0x21c, 0x1030),
        (0x220, 0x1034),
        (0x224, 0x1038),
        (0x230, 0x1100),
        (0x234, 0x1040),
    ] {
        image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    image
}

pub(crate) fn dll_with_contracts(data: &[u8]) -> Vec<u8> {
    let mut image = dll();
    image.resize(0x600, 0);
    image[0x86] = 2;
    image[0x1b0..0x1b6].copy_from_slice(b".gkops");
    for (offset, value) in [
        (0xd0, 0x3000u32),
        (0x1b8, data.len() as u32),
        (0x1bc, 0x2000),
        (0x1c0, 0x200),
        (0x1c4, 0x400),
        (0x1d4, 0x40000040),
    ] {
        image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    image[0x400..0x400 + data.len()].copy_from_slice(data);
    image
}
