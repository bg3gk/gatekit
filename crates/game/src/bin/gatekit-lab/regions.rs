//! A global error can hide short, local changes. Compare the same pixels
//! in the lossless frame and the composited GIF before advancing playback.
use super::*;
use std::{ops::Range, str::FromStr, sync::LazyLock};

#[derive(Debug, Clone, Copy)]
pub(crate) struct Region(pub(super) [u32; 4]);
impl Region {
    pub(super) fn check(self, (w, h): (u32, u32)) -> Result<()> {
        let [x, y, width, height] = self.0;
        if x >= w || y >= h || width > w - x || height > h - y {
            return Err("Region outside the recorded image".into());
        }
        Ok(())
    }
}
impl FromStr for Region {
    type Err = &'static str;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let mut it = s.split(',');
        let mut values = [0; 4];
        for n in &mut values {
            *n = it
                .next()
                .and_then(|v| v.parse().ok())
                .ok_or("Expected X,Y,WIDTH,HEIGHT in output pixels")?;
        }
        if it.next().is_some() || values[2] == 0 || values[3] == 0 {
            return Err("Expected one nonempty rectangle");
        }
        Ok(Self(values))
    }
}

static LINEAR: LazyLock<[f64; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let v = i as f64 / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
});

#[derive(Default)]
struct Light {
    sum: f64,
    max: f64,
    black: u64,
    white: u64,
}
impl Light {
    fn add(&mut self, rgb: [u8; 3]) {
        let [r, g, b] = rgb.map(|x| LINEAR[x as usize]);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        self.sum += y;
        self.max = self.max.max(y);
        self.black += u64::from(rgb == [0; 3]);
        self.white += u64::from(rgb == [255; 3]);
    }
}

#[derive(Default)]
struct Curve {
    peak: Option<(u64, u64, f64)>,
    area: f64,
}
impl Curve {
    fn add(&mut self, frame: u64, light: Light, area: f64, when: Range<u64>) -> Value {
        let mean = light.sum / area;
        if self.peak.is_none_or(|(_, _, v)| mean > v) {
            self.peak = Some((frame, when.start, mean));
        }
        self.area += mean * (when.end - when.start) as f64;
        json!({"start_ms":when.start,"hold_ms":when.end-when.start,"mean_y":mean,"max_y":light.max,
            "black_pixels":light.black,"white_pixels":light.white})
    }
    fn report(self) -> Value {
        json!({"peak_mean":self.peak.map(|(frame,ms,y)|json!({"frame":frame,"start_ms":ms,"mean_y":y})),
            "integral_y_ms":self.area})
    }
}

pub(super) struct Profile {
    region: Region,
    png: Curve,
    gif: Curve,
    points: Vec<Value>,
    stationary: u64,
    flicker: u64,
}
pub(super) fn profiles(regions: Vec<Region>, (w, h): (u32, u32)) -> Result<Vec<Profile>> {
    if regions.len() > 16 {
        return Err("At most 16 pixel regions".into());
    }
    regions
        .into_iter()
        .map(|region| {
            region.check((w, h))?;
            Ok(Profile {
                region,
                png: Curve::default(),
                gif: Curve::default(),
                points: Vec::new(),
                stationary: 0,
                flicker: 0,
            })
        })
        .collect()
}
impl Profile {
    pub(super) fn observe(
        &mut self,
        sample: &Sample,
        png: &RgbImage,
        gif: Option<&RgbImage>,
        prior: Option<&(RgbImage, RgbImage)>,
        png_time: Range<u64>,
        gif_time: Range<u64>,
    ) {
        let [left, top, w, h] = self.region.0;
        let (mut source, mut decoded) = (Light::default(), Light::default());
        let mut absolute = 0u64;
        let mut worst = 0u8;
        for y in top..top + h {
            for x in left..left + w {
                let a = png.get_pixel(x, y);
                source.add(a.0);
                if let Some(gif) = gif {
                    let b = gif.get_pixel(x, y);
                    decoded.add(b.0);
                    if let Some((src, displayed)) = prior
                        && src.get_pixel(x, y) == a
                    {
                        self.stationary += 1;
                        self.flicker += u64::from(displayed.get_pixel(x, y) != b);
                    }
                    for (c, d) in a.0.into_iter().zip(b.0) {
                        let error = c.abs_diff(d);
                        worst = worst.max(error);
                        absolute += u64::from(error);
                    }
                }
            }
        }
        let area = f64::from(w) * f64::from(h);
        let frame = sample.color.frame;
        self.points.push(json!({
            "frame":frame,"source_qpc_100ns":sample.color.source_qpc_100ns,
            "png":self.png.add(frame,source,area,png_time),
            "gif":gif.map(|_|self.gif.add(frame,decoded,area,gif_time)),
            "mean_absolute_channel_error":gif.map(|_|absolute as f64/(area*3.)),
            "max_channel_error":gif.map(|_|worst)
        }));
    }
    pub(super) fn report(self) -> Value {
        json!({"xywh":self.region.0,"png":self.png.report(),"gif":self.gif.report(),
            "stationary_pixel_pairs":self.stationary,"flickering_pixel_pairs":self.flicker,
            "samples":self.points})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_empty_or_wrapped_rectangles() {
        for invalid in ["0,1,0,3", "0,0,1", "0,0,-1,2", "0,0,1,2,3"] {
            assert!(invalid.parse::<Region>().is_err());
        }
        assert!(profiles(vec![Region([1, 1, u32::MAX, 2])], (4, 4)).is_err());
    }

    #[test]
    fn a_short_white_flash_and_quantized_fade_keep_separate_clocks() -> Result<()> {
        let mut profile = profiles(vec!["1,0,1,1".parse()?], (2, 1))?.pop().unwrap();
        let sample = |frame| Sample {
            file: String::new(),
            elapsed_ms: 0,
            width: 2,
            height: 1,
            color: Source {
                session: "sample".into(),
                profile: "test".into(),
                image_sha256: String::new(),
                process_creation_filetime: 1,
                source_qpc_100ns: frame * 100,
                surface_generation: 1,
                frame,
                meta: Value::Null,
            },
        };
        let black = RgbImage::new(2, 1);
        let mut white = black.clone();
        white.put_pixel(1, 0, image::Rgb([255; 3]));
        profile.observe(&sample(1), &black, Some(&black), None, 0..20, 0..20);
        profile.observe(&sample(2), &white, None, None, 20..23, 20..20);
        profile.observe(&sample(3), &black, Some(&black), None, 23..36, 20..40);
        profile.observe(&sample(4), &white, Some(&white), None, 36..55, 40..60);
        profile.observe(&sample(5), &black, Some(&black), None, 55..70, 60..70);
        let r = profile.report();
        assert_eq!(r["png"]["peak_mean"]["frame"], 2);
        assert_eq!(r["gif"]["peak_mean"]["frame"], 4);
        assert_eq!(r["png"]["integral_y_ms"], 22.0);
        assert_eq!(r["gif"]["integral_y_ms"], 20.0);
        assert_eq!(r["samples"][4]["gif"]["black_pixels"], 1);
        assert!(r["samples"][1]["gif"].is_null());
        Ok(())
    }
}
