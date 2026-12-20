//! Last-resort eight-bit client painting. A private DIB avoids a second
//! GetDIBits readback. The worker retains the DC only on its owning thread.
use std::io;
use windows_sys::Win32::{Foundation::HWND, Graphics::Gdi::*};

pub(crate) struct Paint {
    dc: HDC,
    original: HGDIOBJ,
    bitmap: HBITMAP,
    data: *mut u8,
    bytes: usize,
}

impl Drop for Paint {
    fn drop(&mut self) {
        // Deselect the worker-owned bitmap before releasing its storage.
        unsafe {
            SelectObject(self.dc, self.original);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

impl Paint {
    pub(crate) fn new(w: i32, h: i32) -> io::Result<Self> {
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) {
            return Err(io::Error::other("Invalid paint extent"));
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        // No screen pixels are read. This memory DC contains only the
        // selected client bitmap. Its storage lives until DeleteObject.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut data = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &info,
                DIB_RGB_COLORS,
                &mut data,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() {
                let e = io::Error::last_os_error();
                DeleteDC(dc);
                return Err(e);
            }
            let original = SelectObject(dc, bitmap);
            if original.is_null() || original as isize == -1 {
                let e = io::Error::last_os_error();
                DeleteObject(bitmap);
                DeleteDC(dc);
                return Err(e);
            }
            let paint = Self {
                dc,
                original,
                bitmap,
                data: data.cast(),
                bytes: (w * h * 4) as usize,
            };
            if paint.data.is_null() {
                return Err(io::Error::other("Missing paint buffer"));
            }
            Ok(paint)
        }
    }

    pub(crate) fn read(&mut self, hwnd: HWND) -> io::Result<&[u8]> {
        // Discard stale contents before drawing. Black is a valid game
        // image. An unchanged sentinel indicates an untouched destination.
        unsafe {
            self.data.write_bytes(0xa5, self.bytes);
            self.data.write(0x5a);
            let drawn = crate::PrintWindow(hwnd, self.dc, 3);
            if GdiFlush() == 0 || drawn == 0 {
                return Err(io::Error::other("PrintWindow client readback unavailable"));
            }
            let pixels = std::slice::from_raw_parts(self.data, self.bytes);
            if !painted(pixels) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "PrintWindow did not paint the destination",
                ));
            }
            Ok(pixels)
        }
    }
}

fn painted(pixels: &[u8]) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .any(|(index, p)| p[..3] != [if index == 0 { 0x5a } else { 0xa5 }, 0xa5, 0xa5])
}

#[test]
fn black_can_be_painted_and_unused_alpha_is_not_evidence() {
    assert!(painted(&[0; 32]));
    assert!(painted(&[0xa5, 0xa5, 0xa5, 255]));
    assert!(!painted(&[0x5a, 0xa5, 0xa5, 255, 0xa5, 0xa5, 0xa5, 0]));
}
