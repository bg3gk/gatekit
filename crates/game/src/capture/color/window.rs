//! A compositor sample needs one physical crop and one output reference.
use super::*;
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext, GetDpiForWindow,
    GetThreadDpiAwarenessContext,
};

pub(super) fn contains(outer: &RECT, inner: &RECT) -> bool {
    inner.left < inner.right
        && inner.top < inner.bottom
        && outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) struct WindowKey {
    hwnd: HWND,
    pub(super) w: i32,
    pub(super) h: i32,
    pub(super) screen: Display,
    dpi: u32,
    // Relative to client origin. Moving the whole window within the same
    // display between samples does not require recreating the pool.
    frame: Option<RECT>,
    visible: bool,
    minimized: bool,
    cloaked: Option<u32>,
}

impl WindowKey {
    pub(super) fn check(self) -> io::Result<()> {
        if self.dpi == 0 {
            return Err(io::Error::other("Physical client coordinates unavailable"));
        }
        white(self.screen).map(|_| ())
    }

    pub(super) fn crop(self, width: i32, height: i32) -> io::Result<(i32, i32)> {
        let client = RECT {
            left: 0,
            top: 0,
            right: self.w,
            bottom: self.h,
        };
        if self.frame.is_some_and(|f| !contains(&f, &client)) {
            return Err(io::Error::other("Client outside the physical DWM frame"));
        }
        if (self.w, self.h) == (width, height) {
            return Ok((0, 0));
        }
        let frame = self
            .frame
            .filter(|f| {
                f.right.checked_sub(f.left) == Some(width)
                    && f.bottom.checked_sub(f.top) == Some(height)
            })
            .ok_or_else(|| io::Error::other("Unverified FP16 client crop"))?;
        Ok((-frame.left, -frame.top))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Snapshot {
    pub(super) key: WindowKey,
    origin: Option<POINT>,
}

impl Snapshot {
    pub(super) fn read(hwnd: HWND, w: i32, h: i32, buffers: &mut DisplayBuffers) -> Self {
        // The window worker has entered the same DPI context used to
        // obtain the client extent. DWM frame bounds are physical pixels.
        unsafe {
            let mut point = POINT::default();
            let origin = ClientToScreen(hwnd, &mut point).as_bool().then_some(point);
            let dpi = if GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
                == DPI_AWARENESS_PER_MONITOR_AWARE
            {
                GetDpiForWindow(hwnd.0)
            } else {
                0
            };
            let screen = origin
                .filter(|_| dpi != 0)
                .and_then(|p| {
                    let client = RECT {
                        left: p.x,
                        top: p.y,
                        right: p.x.checked_add(w)?,
                        bottom: p.y.checked_add(h)?,
                    };
                    display(&client, buffers)
                })
                .unwrap_or_default();
            let frame = origin.and_then(|p| {
                let mut f = RECT::default();
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&raw mut f).cast(),
                    size_of::<RECT>() as u32,
                )
                .ok()?;
                Some(RECT {
                    left: f.left.checked_sub(p.x)?,
                    top: f.top.checked_sub(p.y)?,
                    right: f.right.checked_sub(p.x)?,
                    bottom: f.bottom.checked_sub(p.y)?,
                })
            });
            let mut flags = 0u32;
            let cloaked = DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut flags).cast(),
                size_of::<u32>() as u32,
            )
            .is_ok()
            .then_some(flags);
            Self {
                key: WindowKey {
                    hwnd,
                    w,
                    h,
                    screen,
                    dpi,
                    frame,
                    cloaked,
                    visible: IsWindowVisible(hwnd).as_bool(),
                    minimized: IsIconic(hwnd).as_bool(),
                },
                origin,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    fn client() -> WindowKey {
        WindowKey {
            w: 1280,
            h: 720,
            screen: Display {
                mode: Some(Mode::Sdr),
                ..Default::default()
            },
            frame: Some(rect(-8, -30, 1288, 730)),
            dpi: 144,
            visible: true,
            cloaked: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn the_entire_client_needs_one_physical_reference() {
        let left = rect(-1920, -120, 0, 960);
        let right = rect(0, 0, 3840, 2160);
        assert!(contains(&left, &left));
        assert!(contains(&left, &rect(-1280, 100, 0, 820)));
        for client in [
            rect(-1279, 100, 1, 820),
            rect(-1920, -121, -640, 599),
            rect(0, 0, 3840, 2161),
            rect(0, 0, 0, 720),
        ] {
            assert!(!contains(&left, &client));
            assert!(!contains(&right, &client));
        }
        let mut key = client();
        assert!(key.check().is_ok());
        key.dpi = 0;
        assert!(key.check().is_err());
        key.dpi = 96;
        key.screen = Display::default();
        assert!(key.check().is_err());
    }

    #[test]
    fn content_size_and_physical_dwm_bounds_determine_the_crop() -> io::Result<()> {
        let mut key = client();
        assert_eq!(key.crop(1296, 760)?, (8, 30));
        assert!(key.crop(1295, 760).is_err());
        for frame in [
            None,
            Some(rect(1, -30, 1297, 730)),
            Some(rect(-8, -41, 1288, 719)),
            Some(rect(i32::MIN, 0, i32::MAX, 760)),
        ] {
            key.frame = frame;
            assert!(key.crop(1296, 760).is_err());
        }
        key.frame = None;
        assert_eq!(key.crop(1280, 720)?, (0, 0));
        key.frame = Some(rect(-1, 0, 1279, 720));
        assert!(key.crop(1280, 720).is_err());
        Ok(())
    }

    #[test]
    fn an_observed_restore_reopens_a_failed_pool_on_the_same_window() {
        let key = client();
        for changed in [
            WindowKey {
                visible: false,
                ..key
            },
            WindowKey {
                minimized: true,
                ..key
            },
            WindowKey {
                cloaked: Some(1),
                ..key
            },
            WindowKey { frame: None, ..key },
            WindowKey { dpi: 96, ..key },
        ] {
            let mut reader = Reader::default();
            reader.configure(changed, || Err(io::Error::other("unavailable")));
            assert_eq!(reader.fallback.as_deref(), Some("unavailable"));
            let first = reader.generation;
            reader.configure(changed, || panic!("unchanged failed descriptor"));
            assert_eq!(reader.generation, first);
            reader.configure(key, || Err(io::Error::other("renegotiated")));
            assert_eq!(reader.generation, first + 1);
            assert_eq!(reader.fallback.as_deref(), Some("renegotiated"));
        }
    }

    #[test]
    fn moving_during_a_read_discards_the_image_even_on_one_monitor() -> io::Result<()> {
        let mut reader = Reader::default();
        let before = Snapshot {
            key: client(),
            origin: Some(POINT { x: 250, y: 50 }),
        };
        let after = Snapshot {
            origin: Some(POINT { x: 251, y: 50 }),
            ..before
        };
        assert!(reader.change(Some(before.key)));
        reader.verify(before, before)?;
        assert!(!reader.change(Some(after.key)));
        assert!(reader.verify(before, after).is_err());
        assert!(reader.key.is_none());
        assert!(reader.change(Some(after.key)));
        Ok(())
    }
}
