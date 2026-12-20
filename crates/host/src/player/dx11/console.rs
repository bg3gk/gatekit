//! Copy the opaque GPUI region without binding any game pipeline state.
use super::{Surface, finished};
use gatekit_session::overlay::{self, Bitmap, Format};
use windows::{
    Win32::Graphics::{
        Direct3D11::*,
        Dxgi::{
            Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC},
            IDXGISwapChain,
        },
    },
    core::Result,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};

#[derive(Default)]
pub(super) struct Console {
    target: Option<Surface>,
    uploads: Uploads,
}

impl Console {
    pub(super) fn enabled(&mut self) -> bool {
        if overlay::enabled() {
            return true;
        }
        self.clear();
        false
    }

    pub(super) fn primary(&mut self, owner: usize, chain: &IDXGISwapChain) -> bool {
        if let Ok(desc) = unsafe { chain.GetDesc() } {
            let hwnd = desc.OutputWindow.0;
            if gatekit_session::window::matches_renderer(hwnd, std::process::id())
                && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
            {
                return true;
            }
        }
        self.lost(owner);
        false
    }

    pub(super) fn lost(&mut self, owner: usize) {
        if self.target.is_some_and(|s| s.renderer == owner) {
            self.clear();
        }
    }

    fn clear(&mut self) {
        if self.target.take().is_some() {
            overlay::unavailable();
            self.uploads = Uploads::default();
        }
    }

    pub(super) fn present(
        &mut self,
        target: Surface,
        device: &ID3D11Device,
        buffer: &ID3D11Texture2D,
    ) {
        if self.target != Some(target) {
            self.clear();
        }
        let Some(format) = format(target.format, target.space, target.samples) else {
            return;
        };
        self.target = Some(target);
        if unsafe { device.GetDeviceRemovedReason() }.is_err() {
            self.clear();
            return;
        }
        let Some(bitmap) = overlay::frame(target.width, target.height, format) else {
            self.uploads = Uploads::default();
            return;
        };
        if !fits(&bitmap, target.width, target.height)
            || self
                .uploads
                .copy(device, buffer, DXGI_FORMAT(target.format), &bitmap)
                .is_err()
        {
            self.clear();
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.clear();
    }
}

fn format(dxgi: i32, space: i32, samples: u32) -> Option<Format> {
    // Rectangular copies require a single sample.
    match (space, samples, dxgi) {
        (0, 1, 24) => Some(Format::Rgb10A2),
        (12, 1, 24) => Some(Format::Rgb10Pq),
        (0, 1, 28 | 29) => Some(Format::Rgba8),
        (0, 1, 87 | 88 | 91 | 93) => Some(Format::Bgra8),
        _ => None,
    }
}

fn fits(b: &Bitmap, width: u32, height: u32) -> bool {
    b.width > 0
        && b.height > 0
        && b.x.checked_add(b.width).is_some_and(|end| end <= width)
        && b.y.checked_add(b.height).is_some_and(|end| end <= height)
        && b.width
            .checked_mul(b.height)
            .and_then(|n| n.checked_mul(4))
            .is_some_and(|bytes| bytes as usize == size_of_val(b.pixels.as_ref()))
}

#[derive(Default)]
struct Uploads {
    current: Option<Upload>,
    retired: Option<Upload>,
}

struct Upload {
    texture: ID3D11Texture2D,
    done: ID3D11Query,
    size: [u32; 2],
    revision: u64,
}

impl Uploads {
    // On a revision change the event follows the last copy of the previous
    // texture. Never overwrite a pending texture or wait for a free slot.
    fn copy(
        &mut self,
        device: &ID3D11Device,
        buffer: &ID3D11Texture2D,
        format: DXGI_FORMAT,
        bitmap: &Bitmap,
    ) -> Result<()> {
        let ctx = unsafe { device.GetImmediateContext()? };
        let size = [bitmap.width, bitmap.height];
        if self
            .current
            .as_ref()
            .is_none_or(|c| c.revision != bitmap.revision || c.size != size)
        {
            if let Some(previous) = &self.retired
                && !finished(&ctx, &previous.done)?
            {
                return Ok(());
            }
            let mut upload = match self.retired.take() {
                Some(previous) if previous.size == size => previous,
                _ => Upload::new(device, format, size)?,
            };
            upload.revision = bitmap.revision;
            unsafe {
                if let Some(current) = self.current.take() {
                    ctx.End(&current.done);
                    self.retired = Some(current);
                }
                ctx.UpdateSubresource(
                    &upload.texture,
                    0,
                    None,
                    bitmap.pixels.as_ptr().cast(),
                    bitmap.width * 4,
                    bitmap.width * bitmap.height * 4,
                );
            }
            self.current = Some(upload);
        }
        if let Some(current) = &self.current {
            unsafe {
                ctx.CopySubresourceRegion(
                    buffer,
                    0,
                    bitmap.x,
                    bitmap.y,
                    0,
                    &current.texture,
                    0,
                    None,
                );
            }
        }
        Ok(())
    }
}

impl Upload {
    fn new(device: &ID3D11Device, format: DXGI_FORMAT, size: [u32; 2]) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0],
            Height: size[1],
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            ..Default::default()
        };
        let mut texture = None;
        let mut done = None;
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            device.CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                },
                Some(&mut done),
            )?;
        }
        Ok(Self {
            texture: texture.unwrap(),
            done: done.unwrap(),
            size,
            revision: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{
        Win32::{Foundation::HMODULE, Graphics::Direct3D::D3D_DRIVER_TYPE_WARP},
        core::Interface,
    };

    fn panel(revision: u64) -> Bitmap {
        Bitmap {
            revision,
            x: 3,
            y: 1,
            width: 3,
            height: 2,
            pixels: (1..=6)
                .map(|n| 0xff00_0000 | ((revision as u32) << 16) | n)
                .collect(),
        }
    }

    #[test]
    fn only_complete_rectangles_on_single_sample_targets_are_eligible() {
        for (dxgi, expected) in [
            (24, Format::Rgb10A2),
            (28, Format::Rgba8),
            (29, Format::Rgba8),
            (87, Format::Bgra8),
            (88, Format::Bgra8),
            (91, Format::Bgra8),
            (93, Format::Bgra8),
        ] {
            assert_eq!(format(dxgi, 0, 1), Some(expected));
            assert_eq!(format(dxgi, 12, 1), (dxgi == 24).then_some(Format::Rgb10Pq));
            assert_eq!(format(dxgi, 0, 2), None);
        }
        assert_eq!(format(10, 0, 1), None);
        let mut b = panel(1);
        assert!(fits(&b, 6, 3));
        assert!(fits(&b, 7680, 4320));
        assert!(!fits(&b, 5, 3));
        assert!(!fits(&b, 6, 2));
        b.x = u32::MAX;
        assert!(!fits(&b, 6, 3));
        b.x = 0;
        b.pixels = vec![0; 5].into();
        assert!(!fits(&b, 6, 3));
        b.pixels = Box::default();
        b.height = 0;
        assert!(!fits(&b, 6, 3));
    }

    #[test]
    fn warp_copies_only_the_panel_and_reuses_completed_textures() -> Result<()> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (device, ctx) = (device.unwrap(), context.unwrap());
            for format in [DXGI_FORMAT(24), DXGI_FORMAT(28), DXGI_FORMAT(87)] {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: 6,
                    Height: 3,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    ..Default::default()
                };
                let (mut back, mut read) = (None, None);
                device.CreateTexture2D(&desc, None, Some(&mut back))?;
                device.CreateTexture2D(
                    &D3D11_TEXTURE2D_DESC {
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        ..desc
                    },
                    None,
                    Some(&mut read),
                )?;
                let (back, read) = (back.unwrap(), read.unwrap());
                let mut uploads = Uploads::default();
                let mut textures = Vec::new();
                for revision in [1, 1, 2, 3] {
                    let background = [0xff71_239bu32; 18];
                    ctx.UpdateSubresource(&back, 0, None, background.as_ptr().cast(), 24, 72);
                    let bitmap = panel(revision);
                    uploads.copy(&device, &back, format, &bitmap)?;
                    textures.push(uploads.current.as_ref().unwrap().texture.as_raw());
                    // Only this isolated fixture waits for the readback.
                    ctx.CopyResource(&read, &back);
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(&read, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                    let mut actual = [0u32; 18];
                    for (y, row) in actual.as_chunks_mut::<6>().0.iter_mut().enumerate() {
                        let p = mapped.pData.byte_add(y * mapped.RowPitch as usize);
                        std::ptr::copy_nonoverlapping(p.cast::<u32>(), row.as_mut_ptr(), 6);
                    }
                    ctx.Unmap(&read, 0);
                    let mut expected = background;
                    expected[9..12].copy_from_slice(&bitmap.pixels[..3]);
                    expected[15..18].copy_from_slice(&bitmap.pixels[3..]);
                    assert_eq!(actual, expected);
                }
                assert_eq!(textures[0], textures[1]);
                assert_ne!(textures[0], textures[2]);
                assert_eq!(textures[0], textures[3]);
            }
        }
        Ok(())
    }
}
