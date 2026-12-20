use crate::catalog::{Profile, atomic};
use image::{
    DynamicImage, ImageFormat, ImageReader, Rgba, RgbaImage,
    imageops::{self, FilterType},
};
use std::{
    io::{self, Cursor},
    path::Path,
};

pub fn change(root: &Path, p: &mut Profile, source: Option<&Path>) -> io::Result<()> {
    let avatar = if let Some(path) = source {
        let path = gatekit_game::profile::resolve(path)?;
        if gatekit_game::checked(&path)?.len() > 16 << 20 {
            return Err(io::Error::other("Choose an image below 16 MiB"));
        }
        let mut reader = ImageReader::open(path)?.with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(128 << 20);
        reader.limits(limits);
        p.custom_icon = true;
        reader
            .decode()
            .map_err(io::Error::other)?
            .resize_to_fill(256, 256, FilterType::Lanczos3)
            .into_rgba8()
    } else {
        p.custom_icon = false;
        let (_, _, old) = monogram(&p.name, &p.id, p.seed);
        loop {
            p.seed = crate::catalog::random()? >> 1;
            let (_, _, new) = monogram(&p.name, &p.id, p.seed);
            if [0, 8, 16]
                .into_iter()
                .any(|shift| ((old >> shift) & 255u32).abs_diff((new >> shift) & 255u32) >= 20)
            {
                break;
            }
        }
        return refresh(root, p);
    };
    write_avatar(root, &avatar)
}

pub(crate) fn refresh(root: &Path, p: &Profile) -> io::Result<()> {
    if !p.custom_icon {
        write_avatar(root, &avatar(&p.name, &p.id, p.seed)?)?;
    }
    Ok(())
}
fn write_avatar(root: &Path, avatar: &RgbaImage) -> io::Result<()> {
    let target = root.join("GateKit");
    let raster = png(avatar)?;
    let icon = ico(&frame(avatar)?)?;
    for (name, bytes) in [("avatar.png", raster), ("profile.ico", icon)] {
        let file = target.join(name);
        if file.try_exists()? {
            gatekit_game::validate_writable_file(&file)?;
            if std::fs::metadata(&file)?.len() == bytes.len() as u64
                && std::fs::read(&file)? == bytes
            {
                continue;
            }
        }
        atomic(&file, &bytes)?;
    }
    Ok(())
}

/// Shared artwork for the desktop, launch icons and Windows shortcuts.
pub fn monogram(name: &str, id: &str, seed: u64) -> (String, u32, u32) {
    let mut initials: String = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| word.chars().next())
        .take(2)
        .map(|letter| letter.to_uppercase().next().unwrap_or(letter))
        .collect();
    if initials.is_empty() {
        initials.push('·');
    }
    // Distribute neighboring IDs around the hue wheel using the high bits of
    // the golden-ratio product. The seed changes only on explicit regeneration.
    let hue = (design(id, seed) >> 32) as f32 * (360. / 4294967296.);
    let color = |v: f32| {
        let channel = |angle: f32| (v * (0.65 + 0.35 * (hue.to_radians() + angle).cos())) as u32;
        (channel(0.) << 16) | (channel(-2.094) << 8) | channel(2.094)
    };
    (initials, color(65.), color(154.))
}

fn design(id: &str, seed: u64) -> u64 {
    id.bytes()
        .fold(seed, |n, b| n.wrapping_mul(31).wrapping_add(u64::from(b)))
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

// Fold each repeating cell about its axes and diagonal. Drawing one octant
// gives exact reflection symmetry, including where neighboring cells join.
fn engraving(x: f32, y: f32, key: u64) -> f32 {
    let (x, y) = if key & 4 == 0 {
        (x, y)
    } else {
        (
            (x + y) * std::f32::consts::FRAC_1_SQRT_2,
            (x - y) * std::f32::consts::FRAC_1_SQRT_2,
        )
    };
    let pitch = [52., 64., 80., 96.][(key >> 3 & 3) as usize];
    let fold = |v: f32| (v - pitch * (v / pitch).round()).abs();
    let a = fold(x);
    let b = fold(y);
    let (u, v) = (a.max(b), a.min(b));
    let r = pitch * 0.5;
    let diamond = (u + v - r).abs() * std::f32::consts::FRAC_1_SQRT_2;
    let distance = match key & 3 {
        0 => diamond.min((u - r * 0.54).abs()),
        1 => (u - v).min((u + v * 0.4142 - r * 0.84).abs() * 0.924),
        2 => diamond.min((u - v * 0.4142 - r * 0.48).abs() * 0.924),
        _ => ((u - r).hypot(v) - r * 0.72).abs().min(diamond),
    };
    let width = [2., 2.5, 3., 3.5][(key >> 5 & 3) as usize];
    (width + 0.5 - distance).clamp(0., 1.)
}

pub fn avatar(name: &str, id: &str, seed: u64) -> io::Result<RgbaImage> {
    let (initials, dark, light) = monogram(name, id, seed);
    let mask = letter_mask(&initials)?;
    let key = design(id, seed);
    Ok(RgbaImage::from_fn(256, 256, |x, y| {
        let alpha = u32::from(mask[(256 * y + x) as usize]);
        let t = x + 255 - y;
        let shade = 1. - 0.22 * engraving(x as f32 - 127.5, y as f32 - 127.5, key);
        let channel = |shift: u32| {
            let tone = ((dark >> shift) & 255) * (510 - t) + ((light >> shift) & 255) * t;
            let bg = (tone as f32 * shade / 510.) as u32;
            ((bg * (255 - alpha) + 255 * alpha) / 255) as u8
        };
        Rgba([channel(16), channel(8), channel(0), 255])
    }))
}

fn letter_mask(initials: &str) -> io::Result<Vec<u8>> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};
    let text = initials.encode_utf16().collect::<Vec<_>>();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biHeight: -256,
            biWidth: 256,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    // A top-down 32-bit DIB gives one mask byte per pixel, independent of
    // desktop DPI or ClearType subpixel order. Release the DC before its objects.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut data = null_mut();
        let image = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut data, null_mut(), 0);
        let font = CreateFontW(
            if initials.chars().count() == 1 {
                -154
            } else {
                -104
            },
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            0,
            0,
            ANTIALIASED_QUALITY.into(),
            0,
            windows_sys::core::w!("Segoe UI"),
        );
        let result = (|| {
            if image.is_null()
                || font.is_null()
                || data.is_null()
                || SelectObject(dc, image).is_null()
                || SelectObject(dc, font).is_null()
            {
                return Err(io::Error::last_os_error());
            }
            std::ptr::write_bytes(data.cast::<u8>(), 0, 256 * 256 * 4);
            SetBkColor(dc, 0);
            SetTextColor(dc, 0xffffff);
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 256,
                bottom: 256,
            };
            if DrawTextW(
                dc,
                text.as_ptr(),
                text.len() as i32,
                &mut rect,
                DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
            ) == 0
                || GdiFlush() == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(std::slice::from_raw_parts(data.cast::<u8>(), 256 * 256 * 4)
                .iter()
                .step_by(4)
                .copied()
                .collect())
        })();
        DeleteDC(dc);
        if !font.is_null() {
            DeleteObject(font);
        }
        if !image.is_null() {
            DeleteObject(image);
        }
        result
    }
}

fn frame(avatar: &RgbaImage) -> io::Result<RgbaImage> {
    let frame = image::load_from_memory(include_bytes!("../assets/frame.png"))
        .map_err(io::Error::other)?
        .resize_exact(256, 256, FilterType::Lanczos3)
        .into_rgba8();
    let face = imageops::resize(avatar, 166, 166, FilterType::Lanczos3);
    let mut base = RgbaImage::new(256, 256);
    for (x, y, pixel) in face.enumerate_pixels() {
        let r = ((x as f32 - 83.).hypot(y as f32 - 83.)) / 83.;
        if r > 1.03 {
            continue;
        }
        let mut c = *pixel;
        for channel in &mut c.0[..3] {
            *channel = (*channel as f32 * (1. - 0.65 * r.powi(6)).max(0.15)) as u8;
        }
        base.put_pixel(x + 45, y + 80, c);
    }
    imageops::overlay(&mut base, &frame, 0, 0);
    Ok(base)
}

fn png(image: &RgbaImage) -> io::Result<Vec<u8>> {
    let mut b = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(image.clone())
        .write_to(&mut b, ImageFormat::Png)
        .map_err(io::Error::other)?;
    Ok(b.into_inner())
}
fn ico(image: &RgbaImage) -> io::Result<Vec<u8>> {
    let sizes = [16u32, 20, 24, 32, 40, 48, 64, 96, 128, 256];
    let mut header = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut images = Vec::new();
    for side in sizes {
        let bytes = png(&imageops::resize(image, side, side, FilterType::Lanczos3))?;
        let offset = 6 + 16 * sizes.len() + images.len();
        header.extend_from_slice(&[side as u8, side as u8, 0, 0, 1, 0, 32, 0]);
        header.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        header.extend_from_slice(&(offset as u32).to_le_bytes());
        images.extend(bytes);
    }
    header.extend(images);
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn generated_patterns_are_symmetric_and_brighten_up_right() -> io::Result<()> {
        for key in 0..128 {
            for x in [0.5, 7.5, 22.5, 71.5, 109.5] {
                assert_eq!(engraving(x, 21.5, key), engraving(-x, 21.5, key));
                assert_eq!(engraving(x, 21.5, key), engraving(21.5, x, key));
            }
        }
        let image = avatar("A", "test", 123)?;
        let brightness = |x, y| {
            image
                .get_pixel(x, y)
                .0
                .into_iter()
                .map(u32::from)
                .sum::<u32>()
        };
        assert!(brightness(255, 0) > brightness(0, 255));
        Ok(())
    }
    #[test]
    fn stable_and_distinct_portraits_are_visible_inside_the_frame() -> io::Result<()> {
        assert_eq!(monogram("Новая кампания", "id", 0).0, "НК");
        assert_eq!(monogram("   3--Dark_Urge", "id", 0).0, "3D");
        assert_eq!(monogram("Research", "id", 0).0, "R");
        let a = avatar("Новая кампания", "id", 413)?;
        assert_eq!(a, avatar("Новая кампания", "id", 413)?);
        assert!(a.pixels().any(|p| p[0] == 255));
        assert_ne!(a, avatar("Другой", "id", 413)?);
        let first = frame(&a)?;
        let second = frame(&avatar("Новая кампания", "id", 1011)?)?;
        assert_ne!(first.get_pixel(128, 160), second.get_pixel(128, 160));
        assert_eq!(first.get_pixel(128, 52), second.get_pixel(128, 52));
        assert_eq!(&ico(&first)?[..6], &[0, 0, 1, 0, 10, 0]);
        Ok(())
    }
}
