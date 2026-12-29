//! Packed presentation formats. A declaration is specific to one surface
//! generation. It cannot by itself qualify a separate scene capture or a
//! linear window copy.

/// BG3 build 27290467, DX11 and Vulkan renderer objects.
pub const HDR_FLAGS: usize = 0x45;
pub const DXGI_RGB10A2: i32 = 24;
pub const DXGI_PQ: i32 = 12;

/// Both the active Combine pipeline and a compatible surface are required.
pub fn hdr_active(flags: [u8; 2]) -> bool {
    flags == [1, 1]
}

/// Channel order starts at the least significant bits. The overlay stores
/// these discriminants in its packed target description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Format {
    Rgba8 = 1,
    Bgra8,
    Rgb10A2,
    Bgr10A2,
    Rgb10Pq,
    Bgr10Pq,
}

impl Format {
    /// Use the declared DXGI color space after qualifying the swapchain.
    pub fn dxgi(format: i64, space: i64) -> Option<Self> {
        match (i32::try_from(format).ok()?, i32::try_from(space).ok()?) {
            (DXGI_RGB10A2, DXGI_PQ) => Some(Self::Rgb10Pq),
            (DXGI_RGB10A2, 0) => Some(Self::Rgb10A2),
            (28 | 29, 0) => Some(Self::Rgba8),
            (87 | 88 | 91 | 93, 0) => Some(Self::Bgra8),
            _ => None,
        }
    }

    /// Use the format and color space from the same Vulkan create info.
    pub fn vulkan(format: i64, space: i64) -> Option<Self> {
        match (format, space) {
            (64, 1_000_104_008) => Some(Self::Rgb10Pq),
            (58, 1_000_104_008) => Some(Self::Bgr10Pq),
            (64, 0) => Some(Self::Rgb10A2),
            (58, 0) => Some(Self::Bgr10A2),
            (37 | 43, 0) => Some(Self::Rgba8),
            (44 | 50, 0) => Some(Self::Bgra8),
            _ => None,
        }
    }

    pub fn hdr(self) -> bool {
        matches!(self, Self::Rgb10Pq | Self::Bgr10Pq)
    }

    pub fn ten(self) -> bool {
        !matches!(self, Self::Rgba8 | Self::Bgra8)
    }

    pub fn red_first(self) -> bool {
        matches!(self, Self::Rgba8 | Self::Rgb10A2 | Self::Rgb10Pq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_scoped_to_api_and_storage() {
        assert_eq!(Format::dxgi(24, 12), Some(Format::Rgb10Pq));
        assert_eq!(Format::dxgi(24, 0), Some(Format::Rgb10A2));
        assert_eq!(Format::vulkan(64, 1_000_104_008), Some(Format::Rgb10Pq));
        assert_eq!(Format::vulkan(58, 1_000_104_008), Some(Format::Bgr10Pq));
        assert_eq!(Format::vulkan(58, 0), Some(Format::Bgr10A2));
        assert_eq!(Format::vulkan(64, 12), None);
        assert_eq!(Format::vulkan(44, 1_000_104_008), None);
        assert_eq!(Format::dxgi(24, 1_000_104_008), None);
        assert_eq!(Format::dxgi(24 + (1 << 32), 12), None);
        assert_eq!(Format::dxgi(24, 1 << 32), None);
    }
}
