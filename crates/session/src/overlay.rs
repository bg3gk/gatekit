//! The presentation adapter announces its image layout and consumes the last
//! completed region. Only the paint worker converts colors or waits for a lock.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering::*},
};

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

pub struct Bitmap {
    pub revision: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: Box<[u32]>,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static TARGET: AtomicU64 = AtomicU64::new(0);
static OWNER: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(1);
static READY: Mutex<Option<(Region, Arc<Bitmap>)>> = Mutex::new(None);

pub fn enable() {
    ENABLED.store(true, Release);
}
pub fn enabled() -> bool {
    ENABLED.load(Acquire)
}
pub fn unavailable() {
    announce(0);
}

// A recreated surface can have the same dimensions and format. Keep its
// paints distinct from work queued before a resize or device loss.
fn announce(layout: u64) -> u64 {
    const MASK: u64 = (1 << 40) - 1;
    let mut old = TARGET.load(Acquire);
    loop {
        if old & MASK == layout {
            return old;
        }
        let next = (old & !MASK).wrapping_add(1 << 40) | layout;
        match TARGET.compare_exchange_weak(old, next, AcqRel, Acquire) {
            Ok(_) => return next,
            Err(actual) => old = actual,
        }
    }
}

fn target(w: u32, h: u32, f: Format) -> u64 {
    if w == 0 || h == 0 || w > 0xffff || h > 0xffff {
        return 0;
    }
    (u64::from(w) << 24) | (u64::from(h) << 8) | f as u64
}

pub fn frame(w: u32, h: u32, f: Format) -> Option<Arc<Bitmap>> {
    if !enabled() {
        return None;
    }
    let id = announce(target(w, h, f));
    let owner = OWNER.load(Acquire);
    if id as u8 == 0 || owner == 0 {
        return None;
    }
    let ready = READY.try_lock().ok()?;
    let (region, image) = ready.as_ref()?;
    (region.target == id && region.owner == owner).then(|| image.clone())
}

/// Dropping a view immediately disqualifies any late work for that view.
pub struct View(u64);
impl View {
    pub fn open() -> Option<Self> {
        let id = NEXT.fetch_add(1, Relaxed);
        OWNER.compare_exchange(0, id, AcqRel, Acquire).ok()?;
        Some(Self(id))
    }
    pub fn region(&self, width: u32, height: u32) -> Option<Region> {
        Region::new(self.0, TARGET.load(Acquire), width, height)
    }
}
impl Drop for View {
    fn drop(&mut self) {
        OWNER.store(0, Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    owner: u64,
    target: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}
impl Region {
    fn new(owner: u64, target: u64, width: u32, height: u32) -> Option<Self> {
        if target as u8 == 0 || width == 0 || height == 0 {
            return None;
        }
        let [w, h] = Self::extent(target);
        let margin = 18.min(w / 32).min(h / 32);
        Some(Self {
            owner,
            target,
            x: margin,
            y: margin,
            width: width.min(w - 2 * margin),
            height: height.min(h - 2 * margin),
        })
    }
    fn extent(id: u64) -> [u32; 2] {
        [((id >> 24) & 0xffff) as u32, ((id >> 8) & 0xffff) as u32]
    }
    pub fn local(self, [w, h]: [i32; 2], [x, y]: [i32; 2]) -> Option<[i32; 2]> {
        if w <= 0 || h <= 0 || x < 0 || y < 0 {
            return None;
        }
        let [sw, sh] = Self::extent(self.target);
        let x = i64::from(x) * i64::from(sw) / i64::from(w) - i64::from(self.x);
        let y = i64::from(y) * i64::from(sh) / i64::from(h) - i64::from(self.y);
        ((0..self.width.into()).contains(&x) && (0..self.height.into()).contains(&y))
            .then_some([x as i32, y as i32])
    }
    pub fn publish(self, rgba: &[u8]) -> bool {
        if rgba.len() != self.width as usize * self.height as usize * 4 {
            return false;
        }
        // Text and flat fills produce long runs of identical colors.
        let mut last = None;
        let pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                if let Some((color, value)) = last
                    && color == *c
                {
                    return value;
                }
                let value = pack(self.target as u8, c);
                last = Some((*c, value));
                value
            })
            .collect();
        let Ok(mut ready) = READY.lock() else {
            return false;
        };
        if OWNER.load(Acquire) != self.owner || TARGET.load(Acquire) != self.target {
            return false;
        }
        *ready = Some((
            self,
            Arc::new(Bitmap {
                revision: NEXT.fetch_add(1, Relaxed),
                x: self.x,
                y: self.y,
                width: self.width,
                height: self.height,
                pixels,
            }),
        ));
        true
    }
}
fn pack(format: u8, c: &[u8]) -> u32 {
    if format == Format::Rgb10Pq as u8 || format == Format::Bgr10Pq as u8 {
        let [mut r, g, mut b] = hdr10(c);
        if format == Format::Bgr10Pq as u8 {
            std::mem::swap(&mut r, &mut b)
        }
        return r | (g << 10) | (b << 20) | 0xc0000000;
    }
    let [mut r, g, mut b] = [c[0] as u32, c[1] as u32, c[2] as u32];
    if format == Format::Bgra8 as u8 || format == Format::Bgr10A2 as u8 {
        std::mem::swap(&mut r, &mut b)
    }
    if format <= Format::Bgra8 as u8 {
        return r | (g << 8) | (b << 16) | 0xff000000;
    }
    let expand = |v: u32| (v * 1023 + 127) / 255;
    expand(r) | (expand(g) << 10) | (expand(b) << 20) | 0xc0000000
}

// Linear sRGB to BT.2020, then ST 2084 at 203 cd/m² diffuse white.
fn hdr10(c: &[u8]) -> [u32; 3] {
    let [r, g, b] = [c[0], c[1], c[2]].map(|v| {
        let s = f64::from(v) / 255.;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    });
    [
        0.627404 * r + 0.329283 * g + 0.043313 * b,
        0.069097 * r + 0.919540 * g + 0.011363 * b,
        0.016391 * r + 0.088013 * g + 0.895596 * b,
    ]
    .map(|v| {
        let y = (v * 203. / 10000.).powf(2610. / 16384.);
        let pq = ((3424. / 4096. + 2413. / 128. * y) / (1. + 2392. / 128. * y)).powf(2523. / 32.);
        (pq * 1023.).round() as u32
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pq_white_and_channel_order() {
        assert_eq!(hdr10(&[0; 3]), [0; 3]);
        assert_eq!(hdr10(&[255; 3]), [594; 3]);
        let red = [255, 0, 0, 255];
        let r = pack(Format::Rgb10Pq as u8, &red);
        let b = pack(Format::Bgr10Pq as u8, &red);
        assert_eq!(r & 1023, (b >> 20) & 1023);
        assert!(r & 1023 > b & 1023);
    }
    #[test]
    fn resize_and_close_retire_outstanding_paints() {
        enable();
        let view = View::open().unwrap();
        for (w, h) in [(1, 1), (320, 160), (1920, 1080), (7680, 4320)] {
            assert!(frame(w, h, Format::Rgba8).is_none());
            let region = view.region(1120, 720).unwrap();
            assert!(region.x + region.width <= w && region.y + region.height <= h);
            assert_eq!(
                region.local([w as i32, h as i32], [region.x as i32, region.y as i32]),
                Some([0, 0])
            );
            assert_eq!(region.local([1, 1], [1, 1]), None);
        }
        let region = view.region(1, 1).unwrap();
        let red = [255, 0, 0, 255];
        assert!(region.publish(&red));
        assert_eq!(
            frame(7680, 4320, Format::Rgba8).unwrap().pixels[0],
            0xff0000ff
        );
        assert!(frame(7680, 4320, Format::Bgr10A2).is_none());
        assert!(!region.publish(&red));
        let stale = view.region(1, 1).unwrap();
        unavailable();
        assert!(view.region(1, 1).is_none());
        assert!(frame(7680, 4320, Format::Bgr10A2).is_none());
        assert!(!stale.publish(&red));
        let new = view.region(1, 1).unwrap();
        assert!(new.publish(&red));
        assert_eq!(
            frame(7680, 4320, Format::Bgr10A2).unwrap().pixels[0],
            0xfff00000
        );
        drop(view);
        assert!(!new.publish(&red));
        assert!(frame(7680, 4320, Format::Bgr10A2).is_none());
    }
}
