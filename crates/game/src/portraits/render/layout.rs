use image::{Rgba, RgbaImage, imageops};
const W: u32 = 720;
const H: u32 = 204;
pub(super) const EYE_LINE: f32 = 99. / 261.;
pub(super) fn fade(f: f32) -> f32 {
    let t = f.clamp(0., 1.);
    t * t * (3. - 2. * t)
}
pub(in super::super) struct Portrait {
    pub image: RgbaImage,
    pub center: f32,
    pub eye_y: f32,
}
fn anchors(count: usize, avatar: usize) -> Vec<(usize, i32)> {
    assert!(avatar < count);
    let mut others = (0..count).filter(|i| *i != avatar);
    let mut result = Vec::new();
    if count == 2 {
        return vec![(others.next().unwrap(), 440), (avatar, 280)];
    }
    let mut offsets = if count == 4 {
        vec![-266, 177, -139]
    } else {
        let per = count / 2;
        let gap = if per == 0 {
            0
        } else {
            (280 / per as i32).min(159)
        };
        (1..count)
            .rev()
            .map(|k| (k as i32 + 1) / 2 * gap * if k % 2 == 1 { -1 } else { 1 })
            .collect()
    };
    for x in offsets.drain(..) {
        result.push((others.next().unwrap(), 360 + x))
    }
    result.push((avatar, 360));
    result
}
fn place(p: &Portrait, scale: f32, x: i32) -> (RgbaImage, i64, i64) {
    let mut pm = p.image.clone();
    for c in pm.pixels_mut() {
        for i in 0..3 {
            c[i] = ((c[i] as u32 * c[3] as u32 + 127) / 255) as u8
        }
    }
    let width = (pm.width() as f32 * scale).round() as u32;
    let height = (pm.height() as f32 * scale).round() as u32;
    let mut tile = imageops::resize(&pm, width, height, imageops::FilterType::Triangle);
    let left = x as i64 - (p.center * scale).round() as i64;
    let y = 99 - (p.eye_y * height as f32 / p.image.height() as f32).round() as i64;
    for (u, v, c) in tile.enumerate_pixels_mut() {
        if c[3] == 0 {
            continue;
        }
        for i in 0..3 {
            c[i] = ((c[i] as u32 * 255 / c[3] as u32).min(255)) as u8
        }
        let side = fade(u.min(width - 1 - u) as f32 / (width / 2).clamp(1, 34) as f32);
        let lower = fade((H as i64 - y - v as i64) as f32 / 26.);
        c[3] = (c[3] as f32
            * lower
            * side
            * fade((y + v as i64) as f32 / 21.)
            * fade((left + u as i64).min(W as i64 - 1 - left - u as i64) as f32 / 24.))
            as u8;
    }
    (tile, left, y)
}
fn shadow(composite: &RgbaImage) -> RgbaImage {
    let coverage =
        image::GrayImage::from_fn(W, H, |x, y| image::Luma([composite.get_pixel(x, y)[3]]));
    let mask = imageops::blur(&coverage, 7.);
    RgbaImage::from_fn(W, H, |x, y| {
        Rgba([
            0,
            0,
            0,
            (0.49 * mask.get_pixel(x.saturating_sub(2), y.saturating_sub(4))[0] as f32).round()
                as u8,
        ])
    })
}
/// The avatar index refers to this slice only. With no host evidence use
/// a symmetric layout, without promoting any participant.
pub(in super::super) fn compose(people: &[&Portrait], avatar: Option<usize>) -> RgbaImage {
    let mut composite = RgbaImage::new(W, H);
    if people.is_empty() {
        return composite;
    }
    let avatar = avatar.filter(|&i| i < people.len());
    let layout = if let Some(i) = avatar {
        anchors(people.len(), i)
    } else {
        let spacing = (W as f32 / people.len() as f32).min(160.);
        (0..people.len())
            .map(|i| {
                (
                    i,
                    (360. + (i as f32 - (people.len() - 1) as f32 * 0.5) * spacing).round() as i32,
                )
            })
            .collect()
    };

    let scale = (0.58f32).min(1.6 / people.len() as f32 + 0.18);
    for (i, x) in layout {
        let p = people[i];
        let frame = 450. / p.image.height() as f32;
        let (tile, left, y) = place(p, scale * frame, x);
        imageops::overlay(&mut composite, &tile, left, y);
    }
    let mut output = shadow(&composite);
    imageops::overlay(&mut output, &composite, 0, 0);
    output
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn anchor_independent_of_order() {
        for n in 1..=8 {
            for i in 0..n {
                let a = anchors(n, i);
                assert_eq!(a.len(), n);
                assert_eq!(a.last().unwrap().0, i);
                if n == 2 {
                    assert_eq!(a[0].1 + a[1].1, 720)
                } else {
                    assert_eq!(a.last().unwrap().1, 360)
                }
                let mut ids = a.iter().map(|p| p.0).collect::<Vec<_>>();
                ids.sort_unstable();
                assert_eq!(ids, (0..n).collect::<Vec<_>>());
            }
        }
    }
    #[test]
    fn eye_line_survives_resizing_and_group_changes() {
        for size in [256, 450] {
            let portrait = Portrait {
                image: RgbaImage::from_pixel(size, size, Rgba([240, 210, 160, 255])),
                center: size as f32 * 0.5,
                eye_y: size as f32 * EYE_LINE,
            };
            for n in 1..=8 {
                let scale = 0.58f32.min(1.6 / n as f32 + 0.18) * 450. / size as f32;
                let (tile, _, top) = place(&portrait, scale, 360);
                assert!((top as f32 + tile.height() as f32 * EYE_LINE - 99.).abs() <= 0.5);
            }
        }
    }
    #[test]
    fn tall_hair_fades_above_eyes() {
        let p = Portrait {
            image: RgbaImage::from_pixel(180, 480, Rgba([250, 210, 150, 255])),
            center: 90.,
            eye_y: 290.,
        };
        let out = compose(&[&p], Some(0));
        assert!(out.get_pixel(360, 0)[3] < 30);
        assert!(out.get_pixel(360, 10)[3] > 50 && out.get_pixel(360, 10)[3] < 225);
        assert_eq!(out.get_pixel(360, 99)[3], 255);
    }
    #[test]
    fn shadow_is_local() {
        let mut bg = RgbaImage::from_pixel(W, H, Rgba([180, 150, 130, 255]));
        let mut fg = RgbaImage::new(W, H);
        for y in 80..120 {
            for x in 320..400 {
                fg.put_pixel(x, y, Rgba([0; 4].map(|_| 255)))
            }
        }
        imageops::overlay(&mut bg, &shadow(&fg), 0, 0);
        assert!(bg.get_pixel(401, 99)[0] < 180);
        assert_eq!(bg.get_pixel(450, 99)[0], 180);
    }
}
